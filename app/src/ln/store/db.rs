//! Light novel library in SQLite. Add new fields here too.

use super::{Chapter, Data, Novel, Progress, Update};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, Transaction, params};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

type Res<T> = Result<T, Box<dyn std::error::Error>>;
type Chapters = Arc<Vec<Chapter>>;

/// The layout `SCHEMA` creates.
const FIRST: i64 = 1;

const MIGRATIONS: &[&str] = &[];

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value);
CREATE TABLE IF NOT EXISTS setting_items (key TEXT NOT NULL, sub TEXT NOT NULL, pos INTEGER NOT NULL, value, PRIMARY KEY (key, sub, pos)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS novels (
    key TEXT PRIMARY KEY, pos INTEGER NOT NULL, source TEXT NOT NULL, source_name TEXT NOT NULL, path TEXT NOT NULL,
    name TEXT NOT NULL, cover TEXT NOT NULL, summary TEXT NOT NULL, author TEXT NOT NULL, status TEXT NOT NULL, genres TEXT NOT NULL,
    in_library INTEGER NOT NULL, added_at INTEGER NOT NULL, history_cleared_at INTEGER NOT NULL,
    read_chapter TEXT, read_name TEXT, read_scroll REAL, read_at INTEGER);
CREATE INDEX IF NOT EXISTS novels_pos ON novels(pos);
CREATE TABLE IF NOT EXISTS chapters (key TEXT PRIMARY KEY REFERENCES novels(key) ON DELETE CASCADE, list TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS marks (key TEXT NOT NULL REFERENCES novels(key) ON DELETE CASCADE, chapter TEXT NOT NULL, read INTEGER NOT NULL, PRIMARY KEY (key, chapter)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS bookmarks (key TEXT NOT NULL REFERENCES novels(key) ON DELETE CASCADE, chapter TEXT NOT NULL, PRIMARY KEY (key, chapter)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS chapter_progress (key TEXT NOT NULL REFERENCES novels(key) ON DELETE CASCADE, chapter TEXT NOT NULL, scroll REAL NOT NULL, PRIMARY KEY (key, chapter)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS updates (pos INTEGER PRIMARY KEY, source TEXT NOT NULL, path TEXT NOT NULL, novel TEXT NOT NULL, chapter TEXT NOT NULL, chapter_path TEXT NOT NULL, at INTEGER NOT NULL);
";

/// Lets a save skip unchanged rows.
struct Saved {
    pos: usize,
    body: u64,
    chapters: Chapters,
}

pub struct Db {
    path: PathBuf,
    conn: Option<Connection>,
    novels: HashMap<String, Saved>,
    groups: HashMap<&'static str, u64>,
}

fn hash(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// One key per row, even for duplicates.
fn keys(novels: &[Novel]) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    novels
        .iter()
        .map(|n| {
            let base = format!("{}\u{1}{}", n.source, n.path);
            let count = seen.entry(base.clone()).or_insert(0);
            *count += 1;
            if *count == 1 { base } else { format!("{base}\u{1}{count}") }
        })
        .collect()
}

/// Replaces the backup once the copy checks out.
pub fn backup(from: &Path, to: &Path) -> Res<()> {
    let tmp = to.with_extension("bak.new");
    let _ = std::fs::remove_file(&tmp);
    Connection::open(from)?.execute("VACUUM INTO ?1", params![tmp.to_string_lossy()])?;
    let verdict: String = Connection::open(&tmp)?.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if verdict != "ok" {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("the copy failed its check: {verdict}").into());
    }
    let _ = std::fs::remove_file(to);
    std::fs::rename(&tmp, to)?;
    Ok(())
}

fn flag(v: bool) -> Sql {
    Sql::Integer(v as i64)
}

fn real(v: f32) -> Sql {
    Sql::Real(v as f64)
}

fn text(v: &str) -> Sql {
    Sql::Text(v.into())
}

#[derive(Debug, Default)]
struct Settings {
    scalars: Vec<(&'static str, Sql)>,
    items: Vec<(&'static str, String, i64, Sql)>,
}

fn settings(d: &Data) -> Settings {
    let p = &d.prefs;
    let mut out = Settings {
        scalars: vec![
            ("font_size", real(p.font_size)),
            ("line_height", real(p.line_height)),
            ("width", real(p.width)),
            ("oldest_first", flag(p.oldest_first)),
        ],
        items: vec![],
    };
    let strings = |v: &[String]| v.iter().map(|s| text(s)).collect::<Vec<_>>();
    for (key, values) in [("repos", strings(&p.repos)), ("source_order", strings(&p.source_order)), ("pinned", strings(&p.pinned))] {
        for (i, v) in values.into_iter().enumerate() {
            out.items.push((key, String::new(), i as i64, v));
        }
    }
    out.items.sort_by(|a, b| (a.0, &a.1, a.2).cmp(&(b.0, &b.1, b.2)));
    out
}

fn apply_settings(d: &mut Data, scalars: HashMap<String, Sql>, items: Vec<(String, String, Sql)>) {
    let on = |k: &str, default: bool| match scalars.get(k) {
        Some(Sql::Integer(v)) => *v != 0,
        _ => default,
    };
    let num = |k: &str, default: f32| match scalars.get(k) {
        Some(Sql::Real(v)) => *v as f32,
        Some(Sql::Integer(v)) => *v as f32,
        _ => default,
    };
    let p = &mut d.prefs;
    p.font_size = num("font_size", p.font_size);
    p.line_height = num("line_height", p.line_height);
    p.width = num("width", p.width);
    p.oldest_first = on("oldest_first", p.oldest_first);
    p.repos.clear();
    p.source_order.clear();
    p.pinned.clear();
    for (key, _sub, value) in items {
        let word = || if let Sql::Text(t) = &value { Some(t.clone()) } else { None };
        match key.as_str() {
            "repos" => p.repos.extend(word()),
            "source_order" => p.source_order.extend(word()),
            "pinned" => p.pinned.extend(word()),
            _ => {}
        }
    }
}

/// For spotting changes, without chapters.
fn body(n: &mut Novel) -> Res<String> {
    let chapters = std::mem::take(&mut n.chapters);
    let body = serde_json::to_string(&*n);
    n.chapters = chapters;
    Ok(body?)
}

fn write_novel(tx: &Transaction, key: &str, pos: usize, n: &Novel) -> Res<()> {
    let read = n.progress.as_ref();
    tx.prepare_cached(
        "INSERT INTO novels(key, pos, source, source_name, path, name, cover, summary, author, status, genres, in_library, added_at, history_cleared_at, read_chapter, read_name, read_scroll, read_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
         ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, source = excluded.source, source_name = excluded.source_name, path = excluded.path,
            name = excluded.name, cover = excluded.cover, summary = excluded.summary, author = excluded.author, status = excluded.status, genres = excluded.genres,
            in_library = excluded.in_library, added_at = excluded.added_at, history_cleared_at = excluded.history_cleared_at,
            read_chapter = excluded.read_chapter, read_name = excluded.read_name, read_scroll = excluded.read_scroll, read_at = excluded.read_at",
    )?
    .execute(params![
        key,
        pos as i64,
        n.source,
        n.source_name,
        n.path,
        n.name,
        n.cover,
        n.summary,
        n.author,
        n.status,
        n.genres,
        n.in_library,
        n.added_at,
        n.history_cleared_at,
        read.map(|p| p.chapter.as_str()),
        read.map(|p| p.name.as_str()),
        read.map(|p| p.scroll as f64),
        read.map(|p| p.at),
    ])?;
    for table in ["marks", "bookmarks", "chapter_progress"] {
        tx.prepare_cached(&format!("DELETE FROM {table} WHERE key = ?1"))?.execute([key])?;
    }
    let mut mark = tx.prepare_cached("INSERT INTO marks(key, chapter, read) VALUES(?1, ?2, ?3)")?;
    for (chapter, read) in &n.marks {
        mark.execute(params![key, chapter, read])?;
    }
    let mut bookmark = tx.prepare_cached("INSERT INTO bookmarks(key, chapter) VALUES(?1, ?2)")?;
    for chapter in &n.bookmarks {
        bookmark.execute(params![key, chapter])?;
    }
    let mut cp = tx.prepare_cached("INSERT INTO chapter_progress(key, chapter, scroll) VALUES(?1, ?2, ?3)")?;
    for (chapter, scroll) in &n.chapter_progress {
        cp.execute(params![key, chapter, *scroll as f64])?;
    }
    Ok(())
}

fn write_group(tx: &Transaction, group: &str, d: &Data) -> Res<()> {
    match group {
        "settings" => {
            let s = settings(d);
            for t in ["settings", "setting_items"] {
                tx.execute(&format!("DELETE FROM {t}"), [])?;
            }
            let mut put = tx.prepare_cached("INSERT INTO settings(key, value) VALUES(?1, ?2)")?;
            for (k, v) in &s.scalars {
                put.execute(params![k, v])?;
            }
            let mut put = tx.prepare_cached("INSERT INTO setting_items(key, sub, pos, value) VALUES(?1, ?2, ?3, ?4)")?;
            for (k, sub, pos, v) in &s.items {
                put.execute(params![k, sub, pos, v])?;
            }
        }
        _ => {
            tx.execute("DELETE FROM updates", [])?;
            let mut put = tx.prepare_cached("INSERT INTO updates(pos, source, path, novel, chapter, chapter_path, at) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
            for (i, u) in d.updates.iter().enumerate() {
                put.execute(params![i as i64, u.source, u.path, u.novel, u.chapter, u.chapter_path, u.at])?;
            }
        }
    }
    Ok(())
}

fn group_hashes(d: &Data) -> [(&'static str, u64); 2] {
    [
        ("settings", hash(&format!("{:?}", settings(d)))),
        ("updates", hash(&serde_json::to_string(&d.updates).unwrap_or_default())),
    ]
}

fn prepare(conn: &mut Connection, steps: &[&str]) -> Res<()> {
    let latest = FIRST + steps.len() as i64;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let tables: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table'", [], |r| r.get(0))?;
    if tables > 0 {
        if !(FIRST..=latest).contains(&version) {
            return Err(format!("this light novel library is laid out for another version of Nano (layout {version}, this one reads {FIRST} to {latest})").into());
        }
        for (i, sql) in steps.iter().enumerate() {
            let to = FIRST + 1 + i as i64;
            if version < to {
                let tx = conn.transaction()?;
                tx.execute_batch(sql)?;
                tx.pragma_update(None, "user_version", to)?;
                tx.commit()?;
            }
        }
    }
    conn.execute_batch(SCHEMA)?;
    conn.pragma_update(None, "user_version", latest)?;
    Ok(())
}

impl Db {
    pub fn new(path: PathBuf) -> Self {
        Db { path, conn: None, novels: HashMap::new(), groups: HashMap::new() }
    }

    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    fn open(&mut self) -> Res<&mut Connection> {
        if self.conn.is_none() {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let mut conn = Connection::open(&self.path)?;
            let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
            conn.pragma_update(None, "synchronous", "NORMAL")?;
            conn.pragma_update(None, "foreign_keys", "ON")?;
            prepare(&mut conn, MIGRATIONS)?;
            self.conn = Some(conn);
        }
        Ok(self.conn.as_mut().unwrap())
    }

    pub fn load(&mut self) -> Res<Option<Data>> {
        if !self.exists() {
            return Ok(None);
        }
        let conn = self.open()?;
        let mut data = Data::default();
        let mut hashes = HashMap::new();
        {
            let scalars: HashMap<String, Sql> = conn.prepare("SELECT key, value FROM settings")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
            let items: Vec<(String, String, Sql)> = conn.prepare("SELECT key, sub, value FROM setting_items ORDER BY key, sub, pos")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
            apply_settings(&mut data, scalars, items);
            data.updates = conn
                .prepare("SELECT source, path, novel, chapter, chapter_path, at FROM updates ORDER BY pos")?
                .query_map([], |r| {
                    Ok(Update { source: r.get(0)?, path: r.get(1)?, novel: r.get(2)?, chapter: r.get(3)?, chapter_path: r.get(4)?, at: r.get(5)? })
                })?
                .collect::<Result<_, _>>()?;
            for (group, h) in group_hashes(&data) {
                hashes.insert(group, h);
            }
        }
        let mut keys: Vec<String> = vec![];
        {
            let mut stmt = conn.prepare(
                "SELECT n.key, n.source, n.source_name, n.path, n.name, n.cover, n.summary, n.author, n.status, n.genres,
                        n.in_library, n.added_at, n.history_cleared_at, n.read_chapter, n.read_name, n.read_scroll, n.read_at, c.list
                 FROM novels n LEFT JOIN chapters c ON c.key = n.key ORDER BY n.pos",
            )?;
            let rows = stmt.query_map([], |r| {
                let mut n = Novel {
                    source: r.get(1)?,
                    source_name: r.get(2)?,
                    path: r.get(3)?,
                    name: r.get(4)?,
                    cover: r.get(5)?,
                    summary: r.get(6)?,
                    author: r.get(7)?,
                    status: r.get(8)?,
                    genres: r.get(9)?,
                    in_library: r.get(10)?,
                    added_at: r.get(11)?,
                    history_cleared_at: r.get(12)?,
                    ..Default::default()
                };
                if let Some(chapter) = r.get::<_, Option<String>>(13)? {
                    n.progress = Some(Progress {
                        chapter,
                        name: r.get(14)?,
                        scroll: r.get::<_, f64>(15)? as f32,
                        at: r.get(16)?,
                    });
                }
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(17)?, n))
            })?;
            for row in rows {
                let (key, list, mut n) = row?;
                if let Some(list) = list {
                    n.chapters = Arc::new(serde_json::from_str(&list)?);
                }
                keys.push(key);
                data.novels.push(n);
            }
        }
        let index: HashMap<&str, usize> = keys.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
        for row in conn.prepare("SELECT key, chapter, read FROM marks")?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)))? {
            let (key, chapter, read) = row?;
            if let Some(&i) = index.get(key.as_str()) {
                data.novels[i].marks.insert(chapter, read);
            }
        }
        for row in conn.prepare("SELECT key, chapter FROM bookmarks")?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (key, chapter) = row?;
            if let Some(&i) = index.get(key.as_str()) {
                data.novels[i].bookmarks.insert(chapter);
            }
        }
        for row in conn.prepare("SELECT key, chapter, scroll FROM chapter_progress")?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)? as f32)))? {
            let (key, chapter, scroll) = row?;
            if let Some(&i) = index.get(key.as_str()) {
                data.novels[i].chapter_progress.insert(chapter, scroll.clamp(0., 1.));
            }
        }
        let mut saved = HashMap::new();
        for (pos, (key, n)) in keys.iter().zip(data.novels.iter_mut()).enumerate() {
            saved.insert(key.clone(), Saved { pos, body: hash(&body(n)?), chapters: n.chapters.clone() });
        }
        self.groups = hashes;
        self.novels = saved;
        Ok(Some(data))
    }

    /// Writes changes and returns the row count.
    pub fn save(&mut self, mut data: Data) -> Res<usize> {
        let mut novels = std::mem::take(&mut data.novels);
        let keys = keys(&novels);
        let bodies: Vec<String> = novels.iter_mut().map(body).collect::<Result<_, _>>()?;
        let groups = group_hashes(&data);
        let (old_novels, old_groups) = (std::mem::take(&mut self.novels), std::mem::take(&mut self.groups));
        match self.write(&data, &groups, &novels, &keys, &bodies, &old_novels, &old_groups) {
            Ok((writes, next_novels)) => {
                self.novels = next_novels;
                self.groups = groups.into_iter().collect();
                Ok(writes)
            }
            Err(e) => {
                self.novels = old_novels;
                self.groups = old_groups;
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        data: &Data,
        groups: &[(&'static str, u64); 2],
        novels: &[Novel],
        keys: &[String],
        bodies: &[String],
        old_novels: &HashMap<String, Saved>,
        old_groups: &HashMap<&'static str, u64>,
    ) -> Res<(usize, HashMap<String, Saved>)> {
        let conn = self.open()?;
        let tx = conn.transaction()?;
        let mut writes = 0;
        for (group, h) in groups {
            if old_groups.get(group) != Some(h) {
                write_group(&tx, group, data)?;
                writes += 1;
            }
        }
        let mut next_novels = HashMap::with_capacity(novels.len());
        {
            let mut mv = tx.prepare_cached("UPDATE novels SET pos = ?2 WHERE key = ?1")?;
            let mut chapters = tx.prepare_cached("INSERT INTO chapters(key, list) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET list = excluded.list")?;
            for (pos, ((n, key), body)) in novels.iter().zip(keys).zip(bodies).enumerate() {
                let h = hash(body);
                let old = old_novels.get(key);
                match old {
                    Some(o) if o.body == h => {
                        if o.pos != pos {
                            mv.execute(params![key, pos as i64])?;
                            writes += 1;
                        }
                    }
                    _ => {
                        write_novel(&tx, key, pos, n)?;
                        writes += 1;
                    }
                }
                let changed = match old {
                    Some(o) => !Arc::ptr_eq(&o.chapters, &n.chapters),
                    None => !n.chapters.is_empty(),
                };
                if changed {
                    chapters.execute(params![key, serde_json::to_string(&*n.chapters)?])?;
                    writes += 1;
                }
                next_novels.insert(key.clone(), Saved { pos, body: h, chapters: n.chapters.clone() });
            }
        }
        let gone: HashSet<&String> = old_novels.keys().filter(|k| !next_novels.contains_key(*k)).collect();
        for k in gone {
            tx.execute("DELETE FROM novels WHERE key = ?1", params![k])?;
            writes += 1;
        }
        tx.commit()?;
        Ok((writes, next_novels))
    }
}

#[cfg(test)]
mod tests {
    use super::super::Prefs;
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nano-ln-db-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn json_of(d: &Data) -> serde_json::Value {
        serde_json::to_value(d).unwrap()
    }

    /// Every field set, none by default.
    fn full() -> Data {
        let novel = Novel {
            source: "royalroad".into(),
            source_name: "Royal Road".into(),
            path: "/fiction/42".into(),
            name: "Full Novel".into(),
            cover: "https://example.com/cover.jpg".into(),
            summary: "A long story.".into(),
            author: "Jane Doe".into(),
            status: "Ongoing".into(),
            genres: "Fantasy, Adventure".into(),
            in_library: true,
            added_at: 11,
            chapters: Arc::new(vec![
                Chapter { name: "Ch 1".into(), path: "/c1".into(), release: "2026-01-01".into(), number: Some(1.0), page: Some("1".into()) },
                Chapter { name: "Ch 2".into(), path: "/c2".into(), release: "2026-01-02".into(), number: Some(2.0), page: None },
            ]),
            marks: [("/c1".to_string(), true), ("/c2".to_string(), false)].into(),
            read: Default::default(),
            bookmarks: ["/c1".to_string(), "/c2".to_string()].into(),
            chapter_progress: [("/c2".to_string(), 0.45)].into(),
            progress: Some(Progress { chapter: "/c2".into(), name: "Ch 2".into(), scroll: 0.45, at: 12 }),
            history_cleared_at: 13,
        };
        Data {
            novels: vec![novel],
            updates: vec![Update {
                source: "royalroad".into(),
                path: "/fiction/42".into(),
                novel: "Full Novel".into(),
                chapter: "Ch 2".into(),
                chapter_path: "/c2".into(),
                at: 14,
            }],
            prefs: Prefs {
                font_size: 21.,
                line_height: 1.8,
                width: 800.,
                oldest_first: true,
                repos: vec!["https://example.com/plugins.min.json".into()],
                source_order: vec!["royalroad".into(), "scribblehub".into()],
                pinned: vec!["royalroad".into()],
            },
        }
    }

    #[test]
    fn every_field_survives_a_round_trip() {
        let path = dir("full").join("library.db");
        let original = full();
        let mut db = Db::new(path.clone());
        db.save(original.clone()).unwrap();
        let back = Db::new(path).load().unwrap().unwrap();
        assert_eq!(json_of(&back), json_of(&original));
    }

    #[test]
    fn a_save_writes_only_what_changed() {
        let path = dir("dirty").join("library.db");
        let mut data = full();
        let mut second = data.novels[0].clone();
        second.path = "/fiction/99".into();
        second.name = "Second".into();
        data.novels.push(second);
        let mut db = Db::new(path.clone());
        assert!(db.save(data.clone()).unwrap() > 0);
        assert_eq!(db.save(data.clone()).unwrap(), 0);

        data.novels[0].in_library = false;
        assert_eq!(db.save(data.clone()).unwrap(), 1);

        data.prefs.font_size = 24.;
        assert_eq!(db.save(data.clone()).unwrap(), 1);

        data.novels.pop();
        assert_eq!(db.save(data.clone()).unwrap(), 1);

        let back = Db::new(path).load().unwrap().unwrap();
        assert_eq!(json_of(&back), json_of(&data));
    }

    #[test]
    fn moving_a_novel_only_updates_its_position() {
        let path = dir("order").join("library.db");
        let mut data = full();
        let mut second = data.novels[0].clone();
        second.path = "/fiction/99".into();
        data.novels.push(second);
        let mut db = Db::new(path.clone());
        db.save(data.clone()).unwrap();
        data.novels.swap(0, 1);
        assert_eq!(db.save(data).unwrap(), 2);
        let back = Db::new(path).load().unwrap().unwrap();
        assert_eq!(back.novels[0].path, "/fiction/99");
        assert_eq!(back.novels[1].path, "/fiction/42");
    }

    #[test]
    fn a_backup_reads_back_the_same_and_replaces_the_last_one() {
        let d = dir("backup");
        let (path, copy) = (d.join("library.db"), d.join("library.db.bak"));
        let mut db = Db::new(path.clone());
        let mut data = full();
        db.save(data.clone()).unwrap();
        backup(&path, &copy).unwrap();
        data.prefs.width = 960.;
        db.save(data.clone()).unwrap();
        backup(&path, &copy).unwrap();
        let back = Db::new(copy).load().unwrap().unwrap();
        assert_eq!(json_of(&back), json_of(&data));
        assert!(!d.join("library.db.bak.new").exists());
    }

    #[test]
    fn no_database_means_nothing_to_load() {
        assert!(Db::new(dir("empty").join("library.db")).load().unwrap().is_none());
    }

    #[test]
    fn a_file_from_another_nano_is_refused() {
        let path = dir("future").join("library.db");
        let mut db = Db::new(path.clone());
        db.save(full()).unwrap();
        Connection::open(&path).unwrap().pragma_update(None, "user_version", FIRST + MIGRATIONS.len() as i64 + 1).unwrap();
        assert!(Db::new(path).load().is_err());
    }

    #[test]
    fn an_older_layout_is_upgraded_in_place_without_losing_anything() {
        let path = dir("upgrade").join("library.db");
        let mut db = Db::new(path.clone());
        db.save(full()).unwrap();
        let mut conn = Connection::open(&path).unwrap();
        let steps = ["ALTER TABLE novels ADD COLUMN note TEXT NOT NULL DEFAULT ''"];
        prepare(&mut conn, &steps).unwrap();
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, FIRST + 1);
        let note: String = conn.query_row("SELECT note FROM novels LIMIT 1", [], |r| r.get(0)).unwrap();
        assert_eq!(note, "");
    }

    #[test]
    fn a_step_that_fails_changes_nothing() {
        let path = dir("rollback").join("library.db");
        let mut db = Db::new(path.clone());
        db.save(full()).unwrap();
        let mut conn = Connection::open(&path).unwrap();
        let steps = ["ALTER TABLE novels ADD COLUMN extra INTEGER; NOT VALID SQL"];
        assert!(prepare(&mut conn, &steps).is_err());
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, FIRST);
        assert!(conn.query_row("SELECT extra FROM novels LIMIT 1", [], |r| r.get::<_, Option<i64>>(0)).is_err());
    }
}
