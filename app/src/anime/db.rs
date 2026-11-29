//! The anime library on disk as SQLite, in typed tables. Only what extensions hand us stays text: a show's details and its episode list.
//!
//! A field added to `Show`, `Prefs` or anything inside them has to be added here as well, or it is lost on restart.
//! The round trip test builds every struct without `..Default::default()`, so a new field stops it compiling until it is filled in, and then it fails until it is saved.

use super::store::{Batch, Data, Episode, Prefs, Progress, Show, Update};
use crate::extensions::Repo;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value);
CREATE TABLE IF NOT EXISTS repos (pos INTEGER PRIMARY KEY, url TEXT NOT NULL, name TEXT NOT NULL, key TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS languages (pkg TEXT NOT NULL, pos INTEGER NOT NULL, lang TEXT NOT NULL, PRIMARY KEY (pkg, pos)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS source_order (pos INTEGER PRIMARY KEY, id TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS shows (
    key TEXT PRIMARY KEY, pos INTEGER NOT NULL, source TEXT NOT NULL, source_name TEXT NOT NULL, url TEXT NOT NULL, title TEXT NOT NULL,
    cover TEXT NOT NULL, description TEXT NOT NULL, author TEXT NOT NULL, genres TEXT NOT NULL, status INTEGER NOT NULL, details TEXT NOT NULL,
    in_library INTEGER NOT NULL, added_at INTEGER NOT NULL,
    watch_episode TEXT, watch_name TEXT, watch_position REAL, watch_duration REAL, watch_at INTEGER);
CREATE INDEX IF NOT EXISTS shows_pos ON shows(pos);
CREATE TABLE IF NOT EXISTS episodes (key TEXT PRIMARY KEY REFERENCES shows(key) ON DELETE CASCADE, list TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS watched (key TEXT NOT NULL REFERENCES shows(key) ON DELETE CASCADE, episode TEXT NOT NULL, PRIMARY KEY (key, episode)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS updates (pos INTEGER PRIMARY KEY, source TEXT NOT NULL, url TEXT NOT NULL, show TEXT NOT NULL, episode TEXT NOT NULL, episode_url TEXT NOT NULL, at INTEGER NOT NULL);
";

fn connect(path: &Path) -> Res<Connection> {
    let conn = Connection::open(path)?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != 0 && version != VERSION {
        return Err(format!("library.db is version {version}, this build reads {VERSION}").into());
    }
    let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.execute_batch(SCHEMA)?;
    conn.pragma_update(None, "user_version", VERSION)?;
    Ok(conn)
}

/// Opens the library, or moves an unreadable one aside and starts a new one, so a bad file never keeps Nano from starting.
pub fn open(path: &Path) -> (Option<Connection>, Data) {
    let loaded = connect(path).and_then(|c| load(&c).map(|d| (c, d)));
    match loaded {
        Ok((conn, data)) => (Some(conn), data),
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            if path.exists() {
                let _ = std::fs::rename(path, path.with_extension("db.broken"));
                for suffix in ["-wal", "-shm"] {
                    let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
                }
            }
            match connect(path) {
                Ok(conn) => (Some(conn), Data::default()),
                Err(e) => {
                    eprintln!("{}: {e}", path.display());
                    (None, Data::default())
                }
            }
        }
    }
}

/// The host's heap size, read before the library is loaded, since the host starts first.
pub fn peek_heap(path: &Path) -> Option<u32> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    setting::<i64>(&conn, "host_heap_mb").ok()?.map(|m| m as u32)
}

fn setting<T: rusqlite::types::FromSql>(conn: &Connection, key: &str) -> Res<Option<T>> {
    Ok(conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?)
}

fn load_prefs(conn: &Connection) -> Res<Prefs> {
    let d = Prefs::default();
    let repos = conn
        .prepare("SELECT url, name, key FROM repos ORDER BY pos")?
        .query_map([], |r| Ok(Repo { url: r.get(0)?, name: r.get(1)?, key: r.get(2)? }))?
        .collect::<Result<Vec<_>, _>>()?;
    let source_order = conn.prepare("SELECT id FROM source_order ORDER BY pos")?.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
    let mut languages = std::collections::BTreeMap::<String, Vec<String>>::new();
    for row in conn.prepare("SELECT pkg, lang FROM languages ORDER BY pkg, pos")?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (pkg, lang) = row?;
        languages.entry(pkg).or_default().push(lang);
    }
    Ok(Prefs {
        player: setting(conn, "player")?.unwrap_or(d.player),
        custom_player: setting(conn, "custom_player")?.unwrap_or(d.custom_player),
        oldest_first: setting::<bool>(conn, "oldest_first")?.unwrap_or(d.oldest_first),
        repos,
        source_order,
        host_heap_mb: setting::<i64>(conn, "host_heap_mb")?.map(|m| m as u32),
        languages,
        seeded: setting::<bool>(conn, "seeded")?.unwrap_or(d.seeded),
    })
}

fn load(conn: &Connection) -> Res<Data> {
    let mut watched = std::collections::HashMap::<String, BTreeSet<String>>::new();
    for row in conn.prepare("SELECT key, episode FROM watched")?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (key, episode) = row?;
        watched.entry(key).or_default().insert(episode);
    }
    let mut episodes = std::collections::HashMap::<String, String>::new();
    for row in conn.prepare("SELECT key, list FROM episodes")?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (key, list) = row?;
        episodes.insert(key, list);
    }
    let shows = conn
        .prepare(
            "SELECT key, source, source_name, url, title, cover, description, author, genres, status, details, in_library, added_at,
                    watch_episode, watch_name, watch_position, watch_duration, watch_at FROM shows ORDER BY pos",
        )?
        .query_map([], |r| {
            let key: String = r.get(0)?;
            let progress = match r.get::<_, Option<String>>(13)? {
                Some(episode) => Some(Progress { episode, name: r.get::<_, Option<String>>(14)?.unwrap_or_default(), position: r.get::<_, Option<f64>>(15)?.unwrap_or(0.), duration: r.get::<_, Option<f64>>(16)?.unwrap_or(0.), at: r.get::<_, Option<i64>>(17)?.unwrap_or(0) }),
                None => None,
            };
            let details: String = r.get(10)?;
            Ok(Show {
                source: r.get(1)?,
                source_name: r.get(2)?,
                url: r.get(3)?,
                title: r.get(4)?,
                cover: r.get(5)?,
                description: r.get(6)?,
                author: r.get(7)?,
                genres: r.get(8)?,
                status: r.get(9)?,
                raw: serde_json::from_str(&details).unwrap_or(Value::Null),
                in_library: r.get(11)?,
                added_at: r.get(12)?,
                episodes: episodes.get(&key).and_then(|l| serde_json::from_str::<Vec<Episode>>(l).ok()).unwrap_or_default(),
                watched: watched.remove(&key).unwrap_or_default(),
                progress,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let updates = conn
        .prepare("SELECT source, url, show, episode, episode_url, at FROM updates ORDER BY pos")?
        .query_map([], |r| Ok(Update { source: r.get(0)?, url: r.get(1)?, show: r.get(2)?, episode: r.get(3)?, episode_url: r.get(4)?, at: r.get(5)? }))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Data { shows, updates, prefs: load_prefs(conn)? })
}

fn write_show(tx: &Transaction, pos: usize, s: &Show) -> Res<()> {
    let key = s.key();
    let (we, wn, wp, wd, wa) = match &s.progress {
        Some(p) => (Some(p.episode.as_str()), Some(p.name.as_str()), Some(p.position), Some(p.duration), Some(p.at)),
        None => (None, None, None, None, None),
    };
    tx.execute(
        "INSERT INTO shows(key, pos, source, source_name, url, title, cover, description, author, genres, status, details, in_library, added_at,
                           watch_episode, watch_name, watch_position, watch_duration, watch_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
         ON CONFLICT(key) DO UPDATE SET pos=?2, source=?3, source_name=?4, url=?5, title=?6, cover=?7, description=?8, author=?9, genres=?10, status=?11, details=?12,
                           in_library=?13, added_at=?14, watch_episode=?15, watch_name=?16, watch_position=?17, watch_duration=?18, watch_at=?19",
        params![key, pos as i64, s.source, s.source_name, s.url, s.title, s.cover, s.description, s.author, s.genres, s.status, s.raw.to_string(), s.in_library, s.added_at, we, wn, wp, wd, wa],
    )?;
    tx.execute("INSERT INTO episodes(key, list) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET list=?2", params![key, serde_json::to_string(&s.episodes)?])?;
    tx.execute("DELETE FROM watched WHERE key = ?1", [&key])?;
    let mut put = tx.prepare("INSERT INTO watched(key, episode) VALUES(?1, ?2)")?;
    for e in &s.watched {
        put.execute(params![key, e])?;
    }
    Ok(())
}

fn write_prefs(tx: &Transaction, p: &Prefs) -> Res<()> {
    let put = |k: &str, v: rusqlite::types::Value| tx.execute("INSERT INTO settings(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=?2", params![k, v]);
    use rusqlite::types::Value as Sql;
    put("player", Sql::Text(p.player.clone()))?;
    put("custom_player", Sql::Text(p.custom_player.clone()))?;
    put("oldest_first", Sql::Integer(p.oldest_first as i64))?;
    put("seeded", Sql::Integer(p.seeded as i64))?;
    match p.host_heap_mb {
        Some(m) => put("host_heap_mb", Sql::Integer(m as i64))?,
        None => tx.execute("DELETE FROM settings WHERE key = 'host_heap_mb'", [])?,
    };
    tx.execute("DELETE FROM repos", [])?;
    for (i, r) in p.repos.iter().enumerate() {
        tx.execute("INSERT INTO repos(pos, url, name, key) VALUES(?1, ?2, ?3, ?4)", params![i as i64, r.url, r.name, r.key])?;
    }
    tx.execute("DELETE FROM languages", [])?;
    for (pkg, langs) in &p.languages {
        for (i, l) in langs.iter().enumerate() {
            tx.execute("INSERT INTO languages(pkg, pos, lang) VALUES(?1, ?2, ?3)", params![pkg, i as i64, l])?;
        }
    }
    tx.execute("DELETE FROM source_order", [])?;
    for (i, id) in p.source_order.iter().enumerate() {
        tx.execute("INSERT INTO source_order(pos, id) VALUES(?1, ?2)", params![i as i64, id])?;
    }
    Ok(())
}

pub fn save(conn: &mut Connection, batch: Batch) -> Res<()> {
    let tx = conn.transaction()?;
    for key in &batch.removed {
        tx.execute("DELETE FROM shows WHERE key = ?1", [key])?;
    }
    for (pos, show) in &batch.shows {
        write_show(&tx, *pos, show)?;
    }
    if let Some(p) = &batch.prefs {
        write_prefs(&tx, p)?;
    }
    if let Some(list) = &batch.updates {
        tx.execute("DELETE FROM updates", [])?;
        let mut put = tx.prepare("INSERT INTO updates(pos, source, url, show, episode, episode_url, at) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
        for (i, u) in list.iter().enumerate() {
            put.execute(params![i as i64, u.source, u.url, u.show, u.episode, u.episode_url, u.at])?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spelled out with no `..` so a new field stops this compiling until it's saved in `write_show` and read in `load`.
    fn show() -> Show {
        Show {
            source: "77".into(),
            source_name: "Some Site".into(),
            url: "/anime/one".into(),
            title: "One".into(),
            cover: "https://c.example/one.jpg".into(),
            description: "About one".into(),
            author: "Someone".into(),
            genres: "Action, Drama".into(),
            status: 2,
            raw: serde_json::json!({ "url": "/anime/one", "title": "One", "memo": { "id": 5 } }),
            in_library: true,
            added_at: 1234,
            episodes: vec![Episode {
                url: "/ep/1".into(),
                name: "Episode 1".into(),
                number: 1.5,
                scanlator: Some("Group".into()),
                date: 99,
                filler: true,
                summary: Some("It begins".into()),
                preview: Some("https://c.example/p.jpg".into()),
                memo: Some(serde_json::json!({ "k": "v" })),
            }],
            watched: ["/ep/1".to_string()].into(),
            progress: Some(Progress { episode: "/ep/1".into(), name: "Episode 1".into(), position: 61.5, duration: 1400., at: 5678 }),
        }
    }

    fn prefs() -> Prefs {
        Prefs {
            player: "mpv".into(),
            custom_player: "mpv --fs {url}".into(),
            oldest_first: true,
            repos: vec![Repo { url: "https://r.example/index.json".into(), name: "R".into(), key: "ab".repeat(32) }],
            source_order: vec!["9".into(), "3".into()],
            host_heap_mb: Some(768),
            languages: [("a.pkg".to_string(), vec!["en".to_string(), "es".to_string()])].into(),
            seeded: true,
        }
    }

    fn update() -> Update {
        Update { source: "77".into(), url: "/anime/one".into(), show: "One".into(), episode: "Episode 2".into(), episode_url: "/ep/2".into(), at: 42 }
    }

    #[test]
    fn every_field_survives_a_round_trip() {
        let path = std::env::temp_dir().join(format!("nano-anime-{}-roundtrip.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (conn, _) = open(&path);
        let mut conn = conn.unwrap();
        save(&mut conn, Batch { shows: vec![(0, show())], removed: vec![], prefs: Some(prefs()), updates: Some(vec![update()]) }).unwrap();
        drop(conn);
        let (_, back) = open(&path);
        assert_eq!(back.shows, vec![show()], "a Show field was not saved, add it to write_show and load");
        assert_eq!(back.prefs, prefs(), "a Prefs field was not saved, add it to write_prefs and load_prefs");
        assert_eq!(back.updates, vec![update()]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_removed_show_takes_its_episodes_with_it() {
        let path = std::env::temp_dir().join(format!("nano-anime-{}-removed.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (conn, _) = open(&path);
        let mut conn = conn.unwrap();
        save(&mut conn, Batch { shows: vec![(0, show())], ..Default::default() }).unwrap();
        save(&mut conn, Batch { removed: vec![show().key()], ..Default::default() }).unwrap();
        let rows: i64 = conn.query_row("SELECT (SELECT count(*) FROM shows) + (SELECT count(*) FROM episodes) + (SELECT count(*) FROM watched)", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_unreadable_file_is_set_aside_and_a_new_library_starts() {
        let path = std::env::temp_dir().join(format!("nano-anime-{}-broken.db", std::process::id()));
        std::fs::write(&path, b"this is not a database").unwrap();
        let (conn, data) = open(&path);
        assert!(conn.is_some() && data.shows.is_empty());
        assert!(path.with_extension("db.broken").exists());
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db.broken"));
    }
}
