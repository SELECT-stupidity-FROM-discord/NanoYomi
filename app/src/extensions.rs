//! Extensions from the repos you add. A repo's signing key is pinned when you add it, and every jar is checked against it.
//! Everything here blocks, so run it off the main thread.

use crate::icons;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Extensions installed before repos could be added came from keiyoushi, signed with this.
const OLD_KEY: &str = "9add655a78e96c4ec7a53ef89dccb557cb5d767489fac5e785d671a5a75d4da2";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Repo {
    /// The repo's index.json.
    pub url: String,
    pub name: String,
    /// SHA-256 of the signing certificate, as listed when the repo was added.
    pub key: String,
}

#[derive(Clone, Debug)]
pub struct Ext {
    pub pkg: String,
    pub name: String,
    pub version: String,
    /// "all" for multi-language extensions.
    pub langs: Vec<String>,
    pub nsfw: bool,
    /// Some of its sources are 18+, some aren't.
    pub mixed: bool,
    /// Ids of its sources, which is how a series saved from one finds it after the extension is removed.
    pub source_ids: Vec<String>,
    pub sites: Vec<String>,
    pub site: Option<String>,
    pub icon_url: String,
    jar_url: String,
    /// The signing key of the repo it came from.
    pub key: String,
}

impl Ext {
    /// An installed extension that none of your repos lists any more.
    pub fn orphan(
        pkg: &str,
        name: &str,
        version: &str,
        langs: Vec<String>,
        icon_url: String,
    ) -> Ext {
        Ext {
            pkg: pkg.into(),
            name: name.into(),
            version: version.into(),
            langs,
            nsfw: false,
            mixed: false,
            source_ids: vec![],
            sites: vec![],
            site: None,
            icon_url,
            jar_url: String::new(),
            key: String::new(),
        }
    }

    pub fn is_update_over(&self, have: &str) -> bool {
        !self.key.is_empty() && is_newer(&self.version, have)
    }
}

fn parse_version(v: &str) -> Vec<u64> {
    v.split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse().ok())
        .collect()
}

fn is_newer(candidate: &str, current: &str) -> bool {
    let (a, b) = (parse_version(candidate), parse_version(current));
    if a.is_empty() && b.is_empty() {
        return false;
    }
    let len = a.len().max(b.len());
    for i in 0..len {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    false
}

impl Ext {
    pub fn rows(&self) -> Vec<Ext> {
        if self.sites.is_empty() {
            return vec![self.clone()];
        }
        self.sites
            .iter()
            .map(|s| Ext {
                name: s.clone(),
                site: Some(s.clone()),
                ..self.clone()
            })
            .collect()
    }
}

pub fn site_of(name: &str) -> String {
    match name.rsplit_once(" (") {
        Some((base, n))
            if n.strip_suffix(')')
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) =>
        {
            base.to_string()
        }
        _ => name.to_string(),
    }
}

pub fn split_sites(sources: &[(String, String)]) -> Vec<String> {
    let mut sites: Vec<String> = vec![];
    let mut split = false;
    for (lang, name) in sources {
        let site = site_of(name);
        split |= sources.iter().any(|(l, n)| l == lang && site_of(n) != site);
        if !sites.contains(&site) {
            sites.push(site);
        }
    }
    if split { sites } else { vec![] }
}

/// Accepts index.min.json, repo.json or just the repo folder, since people paste any of them.
fn index_url(input: &str) -> String {
    let url = input.trim().trim_end_matches('/');
    let base = match url.rsplit_once('/') {
        Some((base, file)) if file.ends_with(".json") || file.ends_with(".pb") => base,
        _ => url,
    };
    format!("{base}/index.json")
}

/// Reads a repo for the first time and remembers the key it's signed with.
pub fn add_repo(input: &str) -> Result<Repo, String> {
    let url = index_url(input);
    if !url.starts_with("https://") {
        return Err("Repo addresses start with https://".into());
    }
    let text = get(&url)?.into_string()?;
    let index: Value =
        serde_json::from_str(&text).map_err(|_| format!("{url} isn't a repo index"))?;
    let key = index["signingKey"]
        .as_str()
        .filter(|k| k.len() == 64)
        .ok_or("This repo doesn't list a signing key")?
        .to_lowercase();
    let name = index["name"].as_str().unwrap_or("Repo").to_string();
    let list = parse_index(&text, &key)?;
    if list.is_empty() {
        return Err(
            "This repo has no desktop (.jar) builds, so Nano can't use its extensions".into(),
        );
    }
    Ok(Repo { url, name, key })
}

/// Every repo's extensions, plus a line for each repo that failed.
pub fn fetch_index(repos: &[Repo], data_dir: &Path) -> (Vec<Ext>, Vec<String>) {
    let mut list = vec![];
    let mut errors = vec![];
    for repo in repos {
        let fetched = get(&repo.url).and_then(Body::into_string).and_then(|text| {
            let exts = parse_index(&text, &repo.key)?;
            save_index(&repo.url, &exts);
            Ok(exts)
        });
        match fetched {
            Ok(exts) => list.extend(exts),
            Err(e) => {
                errors.push(format!("{}: {e}", repo.name));
                list.extend(cached(repo, data_dir));
            }
        }
    }
    list.sort_by_key(|e| e.name.to_lowercase());
    (list, errors)
}

/// Lists in the cache database are one string with a line each.
fn lines(v: &[String]) -> String {
    v.join("\n")
}

fn unlines(s: String) -> Vec<String> {
    if s.is_empty() {
        vec![]
    } else {
        s.split('\n').map(str::to_string).collect()
    }
}

/// Remembers what a repo listed, in place of the last list.
fn save_index(url: &str, exts: &[Ext]) {
    crate::cache_db::with(|c| {
        let tx = c.unchecked_transaction()?;
        tx.execute("DELETE FROM repo_exts WHERE repo = ?1", [url])?;
        let mut put = tx.prepare(
            "INSERT INTO repo_exts(repo, pos, pkg, name, version, langs, nsfw, mixed, source_ids, sites, site, icon_url, jar_url, key) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        )?;
        for (i, e) in exts.iter().enumerate() {
            put.execute(rusqlite::params![
                url,
                i as i64,
                e.pkg,
                e.name,
                e.version,
                lines(&e.langs),
                e.nsfw,
                e.mixed,
                lines(&e.source_ids),
                lines(&e.sites),
                e.site,
                e.icon_url,
                e.jar_url,
                e.key
            ])?;
        }
        drop(put);
        tx.commit()
    });
}

/// What a repo listed last time, only if it was listed under the key the repo has now.
fn load_index(url: &str, key: &str) -> Vec<Ext> {
    crate::cache_db::with(|c| {
        let mut q = c.prepare("SELECT pkg, name, version, langs, nsfw, mixed, source_ids, sites, site, icon_url, jar_url, key FROM repo_exts WHERE repo = ?1 AND key = ?2 ORDER BY pos")?;
        q.query_map([url, key], |r| {
            Ok(Ext {
                pkg: r.get(0)?,
                name: r.get(1)?,
                version: r.get(2)?,
                langs: unlines(r.get(3)?),
                nsfw: r.get(4)?,
                mixed: r.get(5)?,
                source_ids: unlines(r.get(6)?),
                sites: unlines(r.get(7)?),
                site: r.get(8)?,
                icon_url: r.get(9)?,
                jar_url: r.get(10)?,
                key: r.get(11)?,
            })
        })?
        .collect()
    })
    .unwrap_or_default()
}

/// The saved list, or the file older versions kept in its place, which is moved into the database the first time it's read.
fn cached(repo: &Repo, data_dir: &Path) -> Vec<Ext> {
    let saved = load_index(&repo.url, &repo.key);
    if !saved.is_empty() {
        return saved;
    }
    let file = legacy_file(data_dir, repo);
    let Some(exts) = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| parse_index(&t, &repo.key).ok())
    else {
        return vec![];
    };
    save_index(&repo.url, &exts);
    let _ = std::fs::remove_file(file);
    exts
}

fn legacy_file(data_dir: &Path, repo: &Repo) -> PathBuf {
    let hash = crate::fnv(&repo.url);
    data_dir.join("repos").join(format!("{hash:016x}.json"))
}

pub fn cached_index(repos: &[Repo], data_dir: &Path) -> Vec<Ext> {
    let mut list: Vec<Ext> = repos.iter().flat_map(|r| cached(r, data_dir)).collect();
    list.sort_by_key(|e| e.name.to_lowercase());
    list
}

/// Extensions without a desktop build are left out, since the host only loads jars.
fn parse_index(text: &str, key: &str) -> Result<Vec<Ext>, String> {
    let index: Value = serde_json::from_str(text).map_err(|e| format!("repo index: {e}"))?;
    check_key(index["signingKey"].as_str(), key)?;
    let list: Vec<Ext> = index["extensionList"]["extensions"]
        .as_array()
        .ok_or("repo index has no extensions")?
        .iter()
        .filter_map(|e| {
            let mut langs: Vec<String> = e["sources"]
                .as_array()?
                .iter()
                .filter_map(|s| s["language"].as_str().map(str::to_string))
                .collect();
            let pairs: Vec<(String, String)> = e["sources"]
                .as_array()?
                .iter()
                .filter_map(|s| {
                    Some((
                        s["language"].as_str()?.to_string(),
                        s["name"].as_str()?.to_string(),
                    ))
                })
                .collect();
            langs.sort();
            langs.dedup();
            if langs.len() > 3 {
                langs = vec!["all".into()];
            }
            Some(Ext {
                pkg: e["packageName"].as_str()?.to_string(),
                name: e["name"]
                    .as_str()?
                    .trim_start_matches("Tachiyomi: ")
                    .to_string(),
                version: e["versionName"].as_str().unwrap_or("0").to_string(),
                langs,
                nsfw: e["contentWarning"] == "CONTENT_WARNING_NSFW",
                mixed: e["contentWarning"] == "CONTENT_WARNING_MIXED",
                source_ids: e["sources"]
                    .as_array()?
                    .iter()
                    .filter_map(|s| s["id"].as_str().map(str::to_string))
                    .collect(),
                sites: split_sites(&pairs),
                site: None,
                icon_url: e["resources"]["iconUrl"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                jar_url: e["resources"]["jarUrl"].as_str()?.to_string(),
                key: key.to_string(),
            })
        })
        .collect();
    Ok(list)
}

/// Downloads the jar unless this version is already here, and removes older versions.
pub fn install(ext: &Ext, data_dir: &Path) -> Result<PathBuf, String> {
    let jar = jar_path(data_dir, &ext.pkg, &ext.version)?;
    if !jar.exists() {
        let bytes = get(&ext.jar_url)?.into_bytes()?;
        write_jar(&jar, &bytes)?;
    }
    save_key(&jar, &ext.key)?;
    let previous = previous_versions(&ext.pkg, &jar, data_dir);
    icons::persist_icon(&jar, &previous, None, data_dir);
    finish(&ext.pkg, &jar, data_dir)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    pub path: PathBuf,
    pub pkg: String,
    pub name: String,
    pub version: String,
    pub key: String,
}

pub fn local_from(path: PathBuf, info: &Value) -> Result<Local, String> {
    let text = |k: &str| info[k].as_str().unwrap_or_default().to_string();
    let (pkg, key) = (text("pkg"), text("key"));
    let name = Some(text("name"))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| pkg.rsplit('.').next().unwrap_or(&pkg).to_string());
    // The file name is `<package>-<version>.jar`, so neither may hold a dash.
    let version = text("version").replace(['-', '/', '\\'], "_");
    if pkg.is_empty()
        || key.len() != 64
        || !pkg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
    {
        return Err("This jar doesn't look like an extension".into());
    }
    Ok(Local {
        path,
        pkg,
        name,
        version,
        key,
    })
}

/// The picked icon is optional; a bad file falls back to the JAR or previous icon.
pub fn install_local(
    local: &Local,
    picked: Option<&Path>,
    data_dir: &Path,
) -> Result<PathBuf, String> {
    let jar = jar_path(data_dir, &local.pkg, &local.version)?;
    if jar != local.path {
        write_jar(
            &jar,
            &std::fs::read(&local.path).map_err(|e| e.to_string())?,
        )?;
    }
    save_key(&jar, &local.key)?;
    let previous = previous_versions(&local.pkg, &jar, data_dir);
    icons::persist_icon(&jar, &previous, picked, data_dir);
    finish(&local.pkg, &jar, data_dir)
}

fn previous_versions(pkg: &str, jar: &Path, data_dir: &Path) -> Vec<PathBuf> {
    installed(data_dir)
        .into_iter()
        .filter(|(other_pkg, other)| other_pkg == pkg && other != jar)
        .map(|(_, other)| other)
        .collect()
}

fn jar_path(data_dir: &Path, pkg: &str, version: &str) -> Result<PathBuf, String> {
    let dir = crate::extensions_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.join(format!("{pkg}-{version}.jar")))
}

fn write_jar(jar: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = jar.with_extension("part");
    std::fs::write(&tmp, bytes)
        .and_then(|_| std::fs::rename(&tmp, jar))
        .map_err(|e| e.to_string())
}

fn save_key(jar: &Path, key: &str) -> Result<(), String> {
    crate::atomic_write(&jar.with_extension("key"), key.as_bytes())
}

fn finish(pkg: &str, jar: &Path, data_dir: &Path) -> Result<PathBuf, String> {
    let _ = std::fs::remove_file(jar.with_extension("removed"));
    for (p, other) in installed(data_dir) {
        if p == pkg && other != jar {
            remove(&other, data_dir);
        }
    }
    Ok(jar.to_path_buf())
}

fn remove(jar: &Path, data_dir: &Path) {
    // Windows can't delete a jar the host has open, so it's marked here and swept at the next start
    if std::fs::remove_file(jar).is_err() && jar.exists() {
        let _ = std::fs::write(jar.with_extension("removed"), "");
    } else {
        let _ = std::fs::remove_file(jar.with_extension("removed"));
    }
    let _ = std::fs::remove_file(jar.with_extension("key"));
    icons::remove_icon(jar, data_dir);
}

/// The key a jar must be signed with: the one its repo had when it was installed.
pub fn key_for(jar: &Path) -> String {
    std::fs::read_to_string(jar.with_extension("key"))
        .map(|k| k.trim().to_lowercase())
        .unwrap_or_else(|_| OLD_KEY.into())
}

/// The version in `<package>-<version>.jar`.
pub fn version_of(jar: &Path) -> String {
    jar.file_stem()
        .and_then(|f| f.to_str())
        .and_then(|f| f.rsplit_once('-'))
        .map_or(String::new(), |(_, v)| v.to_string())
}

pub fn uninstall(pkg: &str, data_dir: &Path) {
    for (p, jar) in installed(data_dir) {
        if p == pkg {
            remove(&jar, data_dir);
        }
    }
}

/// Installed jars, leaving out the ones waiting to be deleted.
pub fn installed(data_dir: &Path) -> Vec<(String, PathBuf)> {
    jars(data_dir)
        .into_iter()
        .filter(|(_, jar)| !jar.with_extension("removed").exists())
        .collect()
}

/// Deletes what couldn't be while the host had it open, so only call this before anything is loaded.
pub fn sweep(data_dir: &Path) {
    let all = jars(data_dir);
    let keyed = |jar: &Path| jar.with_extension("key").exists();
    for (pkg, jar) in &all {
        // Older builds lost the key but not the jar, which is only certain when another version has one
        let left_behind = !keyed(jar) && all.iter().any(|(p, other)| p == pkg && keyed(other));
        if left_behind || jar.with_extension("removed").exists() {
            remove(jar, data_dir);
        }
    }
    if let Ok(entries) = std::fs::read_dir(crate::extensions_dir(data_dir)) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.starts_with("tmp"))
            {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Every jar on disk, named `<package>-<version>.jar`.
fn jars(data_dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(crate::extensions_dir(data_dir)) else {
        return vec![];
    };
    let mut list: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter_map(|p| Some((package_of(p.file_name()?.to_str()?)?, p)))
        .collect();
    list.sort();
    list
}

fn package_of(file: &str) -> Option<String> {
    Some(file.strip_suffix(".jar")?.rsplit_once('-')?.0.to_string())
}

/// A key other than the pinned one means the repo changed hands or was tampered with.
fn check_key(listed: Option<&str>, pinned: &str) -> Result<(), String> {
    match listed {
        Some(k) if k.eq_ignore_ascii_case(pinned) => Ok(()),
        Some(k) => Err(format!(
            "this repo now lists a different signing key ({k}), so nothing from it will be installed. \
             It may have changed hands or been tampered with. Remove and re-add it only if you trust the new key."
        )),
        None => Err("repo index has no signingKey".into()),
    }
}

fn get(url: &str) -> Result<Body, String> {
    ureq::get(url)
        .call()
        .map(Body)
        .map_err(|e| format!("{url}: {e}"))
}

struct Body(ureq::http::Response<ureq::Body>);

impl Body {
    fn into_bytes(mut self) -> Result<Vec<u8>, String> {
        self.0
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| e.to_string())
    }
    fn into_string(mut self) -> Result<String, String> {
        self.0
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icons::tests::{hash, jar_with, jxl_16, png, png_with, register_jxl, temp};
    use crate::icons::{fetch_icon, icon_for, icons_dir, store_icon, sweep_icons};
    use crate::images::ICON_LIMIT;
    use sha2::Digest;

    fn repo() -> Repo {
        Repo {
            url: "https://r.example/index.json".into(),
            name: "R".into(),
            key: "ab".repeat(32),
        }
    }

    fn local(dir: &Path, pkg: &str, version: &str) -> Local {
        let picked = dir.join("picked.jar");
        std::fs::write(&picked, b"jar").unwrap();
        local_from(picked, &serde_json::json!({ "pkg": pkg, "version": version, "name": "Mine", "key": "ab".repeat(32) })).unwrap()
    }

    fn serve_many(bodies: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            for bytes in bodies {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0; 4096];
                let _ = stream.read(&mut buf);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&bytes);
            }
        });
        (format!("http://{addr}/icon.png"), handle)
    }

    fn set_old_mtime(path: &Path) -> std::time::SystemTime {
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        old
    }

    fn unreachable_icon_url() -> String {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/icon.png",
            closed.local_addr().unwrap().port()
        );
        drop(closed);
        url
    }

    fn repo_jar(dir: &Path, pkg: &str, version: &str, entries: &[(&str, &[u8])]) -> PathBuf {
        let jar = jar_path(dir, pkg, version).unwrap();
        std::fs::write(&jar, jar_with(entries)).unwrap();
        jar
    }

    fn local_jar(dir: &Path, pkg: &str, version: &str, entries: &[(&str, &[u8])]) -> Local {
        let path = dir.join(format!("src-{pkg}-{version}.jar"));
        std::fs::write(&path, jar_with(entries)).unwrap();
        local_from(
            path,
            &serde_json::json!({ "pkg": pkg, "version": version, "name": "Mine", "key": "ab".repeat(32) }),
        )
        .unwrap()
    }

    /// Spelled out with no `..` so a new field stops this compiling until it's saved in `save_index` and read in `load_index`.
    fn ext(n: usize) -> Ext {
        Ext {
            pkg: format!("pkg.{n}"),
            name: format!("Ext {n}"),
            version: "1.4.2".into(),
            langs: vec!["en".into(), "ja".into()],
            nsfw: true,
            mixed: true,
            source_ids: vec!["11".into(), "22".into()],
            sites: vec!["a.example".into(), "b.example".into()],
            site: Some("a.example".into()),
            icon_url: "https://i.example/icon.png".into(),
            jar_url: "https://j.example/ext.jar".into(),
            key: repo().key,
        }
    }

    /// Opened once, since opening it again while another test is using it loses what that test saved
    fn open_test_cache() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            crate::cache_db::open(
                &std::env::temp_dir().join(format!("nano-cache-{}-exts.db", std::process::id())),
            )
        });
    }

    #[test]
    fn a_saved_list_reads_back_whole_and_in_order() {
        open_test_cache();
        let list = vec![
            ext(2),
            ext(1),
            Ext {
                langs: vec![],
                source_ids: vec![],
                sites: vec![],
                site: None,
                nsfw: false,
                mixed: false,
                ..ext(3)
            },
        ];
        save_index(&repo().url, &list);
        let back = load_index(&repo().url, &repo().key);
        assert_eq!(
            format!("{back:?}"),
            format!("{list:?}"),
            "a field was not saved, add it to save_index and load_index"
        );
        save_index(&repo().url, &list[..1]);
        assert_eq!(
            load_index(&repo().url, &repo().key).len(),
            1,
            "a new list replaces the old one"
        );
        assert!(
            load_index(&repo().url, &"cd".repeat(32)).is_empty(),
            "a list saved under another key isn't trusted"
        );
    }

    #[test]
    fn only_a_listed_extension_with_a_newer_version_is_an_update() {
        assert!(ext(1).is_update_over("1.4.1"));
        assert!(!ext(1).is_update_over("1.4.2"));
        assert!(!ext(1).is_update_over("1.4.3"));
        assert!(!ext(1).is_update_over("1.10.0"));
        assert!(is_newer("1.4.10", "1.4.9"));
        assert!(!Ext::orphan("p", "n", "1", vec![], String::new()).is_update_over("0.9"));
    }

    #[test]
    fn the_file_older_versions_kept_is_moved_into_the_database() {
        let dir = std::env::temp_dir().join(format!("nano-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = Repo {
            url: "https://legacy.example/index.json".into(),
            ..repo()
        };
        std::fs::create_dir_all(dir.join("repos")).unwrap();
        let index = serde_json::json!({ "signingKey": repo.key, "extensionList": { "extensions": [{
            "packageName": "pkg.old", "name": "Tachiyomi: Old", "versionName": "1.0",
            "sources": [{ "id": "5", "language": "en", "name": "Old" }], "resources": { "jarUrl": "https://j.example/old.jar" } }] } });
        let file = legacy_file(&dir, &repo);
        std::fs::write(&file, index.to_string()).unwrap();
        open_test_cache();
        assert_eq!(
            cached(&repo, &dir)
                .iter()
                .map(|e| e.pkg.as_str())
                .collect::<Vec<_>>(),
            ["pkg.old"]
        );
        assert!(!file.exists(), "the old file is gone once it's imported");
        assert_eq!(
            cached(&repo, &dir).len(),
            1,
            "and the list now comes from the database"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_picked_jar_installs_under_its_own_key_and_replaces_older_versions() {
        let dir = std::env::temp_dir().join(format!("nano-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let picked = dir.join("mine.jar");
        std::fs::write(&picked, b"jar").unwrap();
        let info = |v: &str| serde_json::json!({ "pkg": "my.ext", "version": v, "name": "Mine", "key": "ab".repeat(32) });
        let old = local_from(picked.clone(), &info("1.0-beta")).unwrap();
        assert_eq!(old.version, "1.0_beta", "a dash would break the file name");
        install_local(&old, None, &dir).unwrap();
        let new = local_from(picked, &info("1.1")).unwrap();
        let source = dir.join("icon.png");
        std::fs::write(&source, png()).unwrap();
        let jar = install_local(&new, Some(&source), &dir).unwrap();
        assert_eq!(
            installed(&dir),
            vec![("my.ext".to_string(), jar.clone())],
            "the older version is gone"
        );
        assert_eq!(key_for(&jar), "ab".repeat(32));
        assert_eq!(
            icon_for(&jar, &dir).as_deref(),
            Some(format!("icons/{}", hash(&png())).as_str())
        );
        assert_eq!(
            std::fs::read(dir.join("icons").join(hash(&png()))).unwrap(),
            png()
        );
        std::fs::remove_file(&source).unwrap();
        assert_eq!(
            icon_for(&jar, &dir).as_deref(),
            Some(format!("icons/{}", hash(&png())).as_str()),
            "the original file can disappear"
        );
        assert!(
            local_from(
                dir.join("x.jar"),
                &serde_json::json!({ "pkg": "../x", "key": "ab".repeat(32) })
            )
            .is_err()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_the_pinned_key_is_accepted() {
        assert!(check_key(Some(OLD_KEY), OLD_KEY).is_ok());
        assert!(check_key(Some(&OLD_KEY.to_uppercase()), OLD_KEY).is_ok());
        assert!(
            check_key(Some("00".repeat(32).as_str()), OLD_KEY)
                .unwrap_err()
                .contains("different signing key")
        );
        assert!(check_key(None, OLD_KEY).is_err());
    }

    #[test]
    fn any_file_in_a_repo_folder_points_at_its_index() {
        let want = "https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.json";
        for input in [
            "https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.min.json",
            "https://raw.githubusercontent.com/keiyoushi/extensions/repo/repo.json",
            "https://raw.githubusercontent.com/keiyoushi/extensions/repo/",
            " https://raw.githubusercontent.com/keiyoushi/extensions/repo ",
        ] {
            assert_eq!(index_url(input), want);
        }
    }

    #[test]
    fn parses_the_index_and_jar_names() {
        let index = serde_json::json!({
            "signingKey": OLD_KEY,
            "extensionList": { "extensions": [
                { "name": "Tachiyomi: Zeta", "packageName": "a.zeta", "versionName": "1.4.2",
                  "contentWarning": "CONTENT_WARNING_NSFW", "resources": { "jarUrl": "https://x/z.jar" },
                  "sources": [{ "language": "en", "id": "11" }, { "language": "es" }, { "language": "en" }] },
                { "name": "Alpha", "packageName": "a.alpha", "versionName": "1.0",
                  "contentWarning": "CONTENT_WARNING_MIXED", "resources": { "jarUrl": "https://x/a.jar" },
                  "sources": [{ "language": "fr" }, { "language": "de" }, { "language": "it" }, { "language": "pt" }] }
            ]}
        });
        let mut list = parse_index(&index.to_string(), OLD_KEY).unwrap();
        list.sort_by_key(|e| e.name.to_lowercase());
        assert_eq!(
            list.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["Alpha", "Zeta"]
        );
        assert_eq!(list[0].langs, ["all"]);
        assert_eq!(list[1].langs, ["en", "es"]);
        assert_eq!(list[1].source_ids, ["11"]);
        assert!(list[1].nsfw && !list[0].nsfw && list[0].mixed && !list[1].mixed);
        assert_eq!(
            package_of("eu.kanade.tachiyomi.extension.all.mangadex-1.6.4.jar").unwrap(),
            "eu.kanade.tachiyomi.extension.all.mangadex"
        );
        assert_eq!(package_of("x.part"), None);
    }

    #[test]
    fn sweeps_jars_that_could_not_be_deleted() {
        let data = temp("sweep-jars");
        std::fs::create_dir_all(crate::extensions_dir(&data)).unwrap();
        let file = |name: &str| crate::extensions_dir(&data).join(name);
        for name in [
            "gone-1.jar",
            "gone-1.removed",
            "old-1.jar",
            "old-2.jar",
            "old-2.key",
            "legacy-1.jar",
        ] {
            std::fs::write(file(name), "").unwrap();
        }
        let names = || {
            installed(&data)
                .into_iter()
                .map(|(_, j)| j.file_name().unwrap().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(), ["legacy-1.jar", "old-1.jar", "old-2.jar"]);
        sweep(&data);
        assert_eq!(names(), ["legacy-1.jar", "old-2.jar"]);
        assert!(
            !file("gone-1.jar").exists()
                && !file("gone-1.removed").exists()
                && !file("old-1.jar").exists()
        );
        // A directory can't be removed as a file, which stands in for a locked jar
        std::fs::create_dir(file("held-1.jar")).unwrap();
        uninstall("held", &data);
        assert!(file("held-1.removed").exists() && !names().contains(&"held-1.jar".to_string()));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn shared_icons_survive_uninstall_until_the_last_reference() {
        let dir = temp("shared-icon");
        let source = dir.join("custom.png");
        std::fs::write(&source, png()).unwrap();
        let first = install_local(&local(&dir, "first.ext", "1.0"), Some(&source), &dir).unwrap();
        let second = install_local(&local(&dir, "second.ext", "1.0"), Some(&source), &dir).unwrap();
        let pointer = icon_for(&first, &dir).unwrap();
        assert_eq!(icon_for(&second, &dir).as_deref(), Some(pointer.as_str()));
        uninstall("first.ext", &dir);
        assert!(
            dir.join(&pointer).exists(),
            "uninstall keeps an icon another sidecar still uses"
        );
        sweep_icons(&dir);
        assert!(
            dir.join(&pointer).exists(),
            "the startup sweep keeps a shared icon"
        );
        uninstall("second.ext", &dir);
        assert!(
            !dir.join(&pointer).exists(),
            "the last uninstall removes the shared icon"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn splits_sites_sharing_a_jar() {
        let src = |v: &[(&str, &str)]| {
            v.iter()
                .map(|(l, n)| (l.to_string(), n.to_string()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            split_sites(&src(&[
                ("en", "LewdManhwa"),
                ("en", "Toonx"),
                ("en", "Toonz")
            ])),
            ["LewdManhwa", "Toonx", "Toonz"]
        );
        assert!(
            split_sites(&src(&[
                ("all", "Komga"),
                ("all", "Komga (2)"),
                ("all", "Komga (3)")
            ]))
            .is_empty()
        );
        assert!(
            split_sites(&src(&[
                ("en", "MangaToon"),
                ("es", "MangaToon"),
                ("fr", "MangaToon")
            ]))
            .is_empty()
        );
        assert!(split_sites(&src(&[("en", "Site"), ("es", "Sitio")])).is_empty());
        assert_eq!(site_of("Shadow Manga (+18)"), "Shadow Manga (+18)");
    }

    #[test]
    #[ignore = "needs the network"]
    fn adds_keiyoushi_from_its_mihon_address() {
        let repo =
            add_repo("https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.min.json")
                .unwrap();
        assert_eq!(repo.key, OLD_KEY);
        let dir = std::env::temp_dir().join("nano-repo-test");
        let (list, errors) = fetch_index(&[repo], &dir);
        assert!(errors.is_empty() && list.len() > 100);
    }

    #[test]
    fn a_repo_install_takes_its_icon_from_the_jar_and_refreshes_on_update() {
        register_jxl();
        let dir = temp("repo-icon");
        let first = png();
        let second = jxl_16();
        let mut e = ext(1);
        e.version = "1.0".into();
        e.icon_url = unreachable_icon_url();
        let jar1 = repo_jar(&dir, &e.pkg, &e.version, &[("res/icon.png", &first)]);
        let installed1 = install(&e, &dir).unwrap();
        assert_eq!(installed1, jar1);
        assert_eq!(
            icon_for(&installed1, &dir).as_deref(),
            Some(format!("icons/{}", hash(&first)).as_str()),
            "the JAR icon is stored"
        );
        assert_eq!(
            std::fs::read(dir.join("icons").join(hash(&first))).unwrap(),
            first
        );

        let mut up = e.clone();
        up.version = "2.0".into();
        let jar2 = repo_jar(&dir, &up.pkg, &up.version, &[("res/icon.jxl", &second)]);
        let installed2 = install(&up, &dir).unwrap();
        assert_eq!(installed2, jar2);
        assert_eq!(
            icon_for(&installed2, &dir).as_deref(),
            Some(format!("icons/{}", hash(&second)).as_str())
        );
        assert!(
            !jar1.exists() && !jar1.with_extension("icon").exists(),
            "the old version and icon are gone"
        );
        assert!(
            !dir.join("icons").join(hash(&first)).exists(),
            "the replaced Managed icon is removed once the new pointer is committed"
        );

        let mut blocked = up.clone();
        blocked.version = "3.0".into();
        let jar3 = repo_jar(
            &dir,
            &blocked.pkg,
            &blocked.version,
            &[("res/icon.png", &first)],
        );
        std::fs::create_dir(jar3.with_extension("icon")).unwrap();
        assert_eq!(
            install(&blocked, &dir).unwrap(),
            jar3,
            "the install still succeeds"
        );
        assert!(
            !jar2.exists() && !jar2.with_extension("icon").exists(),
            "the old version and icon are removed when the new Icon sidecar cannot be written"
        );
        assert!(
            icon_for(&jar3, &dir).is_none(),
            "the new version has no icon"
        );
        assert!(
            !dir.join("icons").join(hash(&second)).exists(),
            "the old Managed icon is removed"
        );
        assert!(
            dir.join("icons").join(hash(&first)).exists(),
            "the new blob waits for the startup sweep"
        );
        sweep_icons(&dir);
        assert!(
            !dir.join("icons").join(hash(&first)).exists(),
            "the startup sweep removes the orphaned blob"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_repo_update_reuses_an_unchanged_jar_icon() {
        register_jxl();
        let dir = temp("repo-icon-reuse");
        let icon = jxl_16();
        let mut e = ext(1);
        e.version = "1.0".into();
        e.icon_url = unreachable_icon_url();
        repo_jar(&dir, &e.pkg, &e.version, &[("res/icon.jxl", &icon)]);
        let jar1 = install(&e, &dir).unwrap();
        let managed_path = dir.join("icons").join(hash(&icon));
        let old_blob = set_old_mtime(&managed_path);
        let old_sidecar = set_old_mtime(&jar1.with_extension("icon"));

        let installed = install(&e, &dir).unwrap();
        assert_eq!(installed, jar1);
        assert_eq!(
            std::fs::metadata(&managed_path)
                .unwrap()
                .modified()
                .unwrap(),
            old_blob,
            "unchanged bytes reuse the existing Managed icon"
        );
        assert_eq!(
            std::fs::metadata(jar1.with_extension("icon"))
                .unwrap()
                .modified()
                .unwrap(),
            old_sidecar,
            "an unchanged pointer is not rewritten"
        );

        let mut up = e.clone();
        up.version = "2.0".into();
        let jar2 = repo_jar(&dir, &up.pkg, &up.version, &[("res/icon.jxl", &icon)]);
        let installed = install(&up, &dir).unwrap();
        assert_eq!(installed, jar2);
        assert_eq!(
            icon_for(&installed, &dir).as_deref(),
            Some(format!("icons/{}", hash(&icon)).as_str())
        );
        assert_eq!(
            std::fs::metadata(&managed_path)
                .unwrap()
                .modified()
                .unwrap(),
            old_blob,
            "an update with the same bytes keeps the Managed icon"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_jar_icon_falls_back_across_leftover_previous_versions() {
        let dir = temp("multi-old-icon");
        let first_icon = png_with([1, 2, 3, 255]);
        let mut e = ext(1);
        e.pkg = "my.ext".into();
        e.version = "1.9".into();
        e.icon_url = unreachable_icon_url();
        repo_jar(&dir, &e.pkg, &e.version, &[("res/icon.png", &first_icon)]);
        let jar_old = install(&e, &dir).unwrap();
        let previous = icon_for(&jar_old, &dir).unwrap();

        let jar_leftover = repo_jar(&dir, &e.pkg, "1.10", &[("classes.dex", b"x")]);

        let mut next = e.clone();
        next.version = "1.11".into();
        let jar_next = repo_jar(&dir, &next.pkg, &next.version, &[("classes.dex", b"x")]);
        let installed_next = install(&next, &dir).unwrap();
        assert_eq!(installed_next, jar_next);
        assert_eq!(
            icon_for(&installed_next, &dir).as_deref(),
            Some(previous.as_str()),
            "the icon from the older surviving version is kept"
        );
        assert!(dir.join(&previous).exists());
        assert!(!jar_old.exists() && !jar_leftover.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_repo_install_and_update_make_no_cdn_request() {
        let dir = temp("repo-no-cdn");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut e = ext(1);
        e.version = "1.0".into();
        e.icon_url = format!("http://{}/icon.png", listener.local_addr().unwrap());
        let first = png();
        let jar = repo_jar(&dir, &e.pkg, &e.version, &[("res/icon.png", &first)]);
        let installed = install(&e, &dir).unwrap();
        assert_eq!(installed, jar);
        assert_eq!(
            icon_for(&installed, &dir).as_deref(),
            Some(format!("icons/{}", hash(&first)).as_str())
        );
        assert!(listener.accept().is_err(), "install makes no CDN request");

        let second = png_with([10, 20, 30, 255]);
        let mut up = e.clone();
        up.version = "2.0".into();
        repo_jar(&dir, &up.pkg, &up.version, &[("res/icon.png", &second)]);
        let updated = install(&up, &dir).unwrap();
        assert_eq!(
            icon_for(&updated, &dir).as_deref(),
            Some(format!("icons/{}", hash(&second)).as_str())
        );
        assert!(listener.accept().is_err(), "update makes no CDN request");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_or_broken_jar_icon_keeps_the_previous_icon() {
        let dir = temp("failed-icon");
        let source = dir.join("picked.png");
        std::fs::write(&source, png_with([10, 20, 30, 255])).unwrap();
        let v1 = install_local(&local(&dir, "my.ext", "1.0"), Some(&source), &dir).unwrap();
        let previous = icon_for(&v1, &dir).unwrap();
        let mut e = ext(1);
        e.pkg = "my.ext".into();
        e.version = "2.0".into();
        e.icon_url = unreachable_icon_url();
        let jar2 = repo_jar(
            &dir,
            &e.pkg,
            &e.version,
            &[("res/icon.png", b"not an image")],
        );
        let v2 = install(&e, &dir).unwrap();
        assert_eq!(v2, jar2);
        assert_eq!(
            icon_for(&v2, &dir).as_deref(),
            Some(previous.as_str()),
            "a broken JAR icon keeps the previous one and the install succeeds"
        );
        assert!(dir.join(&previous).exists());

        let mut missing = e.clone();
        missing.version = "3.0".into();
        let jar3 = repo_jar(
            &dir,
            &missing.pkg,
            &missing.version,
            &[("classes.dex", b"x")],
        );
        let v3 = install(&missing, &dir).unwrap();
        assert_eq!(v3, jar3);
        assert_eq!(
            icon_for(&v3, &dir).as_deref(),
            Some(previous.as_str()),
            "a missing JAR icon keeps the previous one"
        );
        assert!(!jar2.exists());
        assert!(dir.join(&previous).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn uninstall_and_sweep_clean_up_icons_and_orphans() {
        let dir = temp("uninstall-icon");
        let source = dir.join("custom.png");
        std::fs::write(&source, png()).unwrap();
        let jar = install_local(&local(&dir, "my.ext", "1.0"), Some(&source), &dir).unwrap();
        let pointer = icon_for(&jar, &dir).unwrap();
        let other = jar_path(&dir, "other.ext", "1.0").unwrap();
        std::fs::write(other.with_extension("icon"), pointer.as_bytes()).unwrap();
        let held_icon = store_icon(&dir, &png_with([9, 9, 9, 255])).unwrap();
        let held = jar_path(&dir, "held.ext", "1.0").unwrap();
        std::fs::write(&held, b"jar").unwrap();
        std::fs::write(held.with_extension("removed"), "").unwrap();
        std::fs::write(held.with_extension("icon"), held_icon.as_bytes()).unwrap();
        let orphan = format!("{:x}.img", sha2::Sha256::digest(b"orphan"));
        std::fs::write(icons_dir(&dir).join(&orphan), b"x").unwrap();
        std::fs::write(icons_dir(&dir).join("dead.tmp0"), b"x").unwrap();
        std::fs::write(crate::extensions_dir(&dir).join("dead.tmp0"), b"x").unwrap();
        uninstall("my.ext", &dir);
        assert!(
            !jar.with_extension("icon").exists(),
            "uninstall removes the sidecar"
        );
        let own_source = dir.join("own.png");
        std::fs::write(&own_source, png_with([1, 2, 3, 255])).unwrap();
        let own = install_local(&local(&dir, "own.ext", "1.0"), Some(&own_source), &dir).unwrap();
        let own_pointer = icon_for(&own, &dir).unwrap();
        uninstall("own.ext", &dir);
        assert!(
            !dir.join(&own_pointer).exists(),
            "uninstall removes an unshared blob right away"
        );
        sweep_icons(&dir);
        assert!(dir.join(&pointer).exists(), "a shared icon is kept");
        assert!(
            dir.join(&held_icon).exists(),
            "a pending removal still references its icon"
        );
        assert!(
            !icons_dir(&dir).join(&orphan).exists(),
            "an unreferenced blob is removed"
        );
        assert!(
            !icons_dir(&dir).join("dead.tmp0").exists(),
            "an interrupted temp file is removed"
        );
        std::fs::remove_file(held.with_extension("icon")).unwrap();
        std::fs::remove_file(other.with_extension("icon")).unwrap();
        sweep_icons(&dir);
        assert!(
            !dir.join(&held_icon).exists(),
            "the blob is removed once nothing points at it"
        );
        assert!(
            !dir.join(&pointer).exists(),
            "and so is the uninstalled icon"
        );
        sweep(&dir);
        assert!(
            !crate::extensions_dir(&dir).join("dead.tmp0").exists(),
            "an interrupted sidecar temp file is removed"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_signing_key_is_saved_before_the_jar_icon() {
        let dir = temp("key-before-icon");
        let icon = png();
        let jar = repo_jar(&dir, "my.ext", "1.0", &[("res/icon.png", &icon)]);
        std::fs::create_dir(jar.with_extension("key")).unwrap();
        let ext = Ext {
            pkg: "my.ext".into(),
            name: "Mine".into(),
            version: "1.0".into(),
            langs: vec![],
            nsfw: false,
            mixed: false,
            source_ids: vec![],
            sites: vec![],
            site: None,
            icon_url: unreachable_icon_url(),
            jar_url: String::new(),
            key: "cd".repeat(32),
        };
        assert!(
            install(&ext, &dir).is_err(),
            "a key that cannot be saved stops the install"
        );
        assert!(
            !jar.with_extension("icon").exists(),
            "no icon is handled before the key"
        );
        assert!(!icons_dir(&dir).join(hash(&icon)).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_and_oversized_icons_install_without_damaging_existing() {
        let dir = temp("invalid-icon");
        let source = dir.join("custom.png");
        std::fs::write(&source, png()).unwrap();
        let picked = local(&dir, "my.ext", "1.0");
        let jar = install_local(&picked, Some(&source), &dir).unwrap();
        let before = icon_for(&jar, &dir).unwrap();
        let bad = dir.join("bad.png");
        std::fs::write(&bad, b"not an image").unwrap();
        install_local(&picked, Some(&bad), &dir).unwrap();
        assert_eq!(
            icon_for(&jar, &dir).as_deref(),
            Some(before.as_str()),
            "an invalid icon keeps the previous one"
        );
        let big = dir.join("big.png");
        std::fs::write(&big, vec![0; ICON_LIMIT + 1]).unwrap();
        install_local(&picked, Some(&big), &dir).unwrap();
        assert_eq!(icon_for(&jar, &dir).as_deref(), Some(before.as_str()));
        install_local(&picked, Some(&dir.join("missing.png")), &dir).unwrap();
        assert_eq!(icon_for(&jar, &dir).as_deref(), Some(before.as_str()));
        install_local(&picked, None, &dir).unwrap();
        assert_eq!(
            icon_for(&jar, &dir).as_deref(),
            Some(before.as_str()),
            "no picked or JAR icon keeps the previous icon"
        );
        assert!(dir.join(&before).exists(), "the Managed icon is untouched");
        assert!(store_icon(&dir, b"").is_err());
        assert!(store_icon(&dir, b"not an image").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_picked_icon_that_cannot_be_stored_falls_back_to_the_jar_icon() {
        let dir = temp("picked-store-failure");
        let picked_bytes = png_with([1, 2, 3, 255]);
        let picked = dir.join("picked.png");
        std::fs::write(&picked, &picked_bytes).unwrap();
        let jar_bytes = png_with([4, 5, 6, 255]);
        std::fs::create_dir_all(icons_dir(&dir)).unwrap();
        let blocked = icons_dir(&dir).join(hash(&picked_bytes));
        std::fs::create_dir(&blocked).unwrap();
        let jar = install_local(
            &local_jar(&dir, "my.ext", "1.0", &[("res/icon.png", &jar_bytes)]),
            Some(&picked),
            &dir,
        )
        .unwrap();
        assert_eq!(
            icon_for(&jar, &dir).as_deref(),
            Some(format!("icons/{}", hash(&jar_bytes)).as_str()),
            "a picked icon that cannot be stored falls back to the JAR icon"
        );
        assert_eq!(
            std::fs::read(dir.join("icons").join(hash(&jar_bytes))).unwrap(),
            jar_bytes
        );
        assert!(blocked.is_dir());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn local_icons_fall_back_from_picked_to_jar_to_previous() {
        let dir = temp("local-fallback");
        let picked = dir.join("picked.png");
        let picked_bytes = png_with([1, 1, 1, 255]);
        std::fs::write(&picked, &picked_bytes).unwrap();
        let bad = dir.join("bad.png");
        std::fs::write(&bad, b"not an image").unwrap();
        let big = dir.join("big.png");
        std::fs::write(&big, vec![0; ICON_LIMIT + 1]).unwrap();

        let jar1_bytes = png_with([2, 2, 2, 255]);
        let v1 = install_local(
            &local_jar(&dir, "a.ext", "1.0", &[("res/icon.png", &jar1_bytes)]),
            Some(&picked),
            &dir,
        )
        .unwrap();
        assert_eq!(
            icon_for(&v1, &dir).as_deref(),
            Some(format!("icons/{}", hash(&picked_bytes)).as_str()),
            "a valid picked icon beats the JAR icon"
        );

        let jar2_bytes = png_with([3, 3, 3, 255]);
        let v2 = install_local(
            &local_jar(&dir, "a.ext", "2.0", &[("res/icon.png", &jar2_bytes)]),
            None,
            &dir,
        )
        .unwrap();
        assert_eq!(
            icon_for(&v2, &dir).as_deref(),
            Some(format!("icons/{}", hash(&jar2_bytes)).as_str()),
            "the JAR icon beats the previous Managed icon"
        );

        let jar3_bytes = png_with([4, 4, 4, 255]);
        let v3 = install_local(
            &local_jar(&dir, "a.ext", "3.0", &[("res/icon.png", &jar3_bytes)]),
            Some(&bad),
            &dir,
        )
        .unwrap();
        assert_eq!(
            icon_for(&v3, &dir).as_deref(),
            Some(format!("icons/{}", hash(&jar3_bytes)).as_str()),
            "an invalid picked icon falls back to the JAR icon"
        );

        let v4 = install_local(&local_jar(&dir, "a.ext", "4.0", &[]), Some(&big), &dir).unwrap();
        assert_eq!(
            icon_for(&v4, &dir).as_deref(),
            Some(format!("icons/{}", hash(&jar3_bytes)).as_str()),
            "an oversized picked icon falls back to the previous Managed icon"
        );

        let b1 = install_local(&local_jar(&dir, "b.ext", "1.0", &[]), None, &dir).unwrap();
        assert_eq!(
            icon_for(&b1, &dir),
            None,
            "with no picked, JAR, or previous icon the placeholder stays"
        );
        assert!(!b1.with_extension("icon").exists());
        assert!(!v3.exists(), "the replaced version is gone");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_mixed_local_batch_keeps_each_jars_pick() {
        let dir = temp("local-batch");
        let icon_a = dir.join("a.png");
        let bytes_a = png_with([10, 0, 0, 255]);
        std::fs::write(&icon_a, &bytes_a).unwrap();
        let icon_b = dir.join("b.png");
        let bytes_b = png_with([0, 10, 0, 255]);
        std::fs::write(&icon_b, &bytes_b).unwrap();
        let old_b = install_local(&local_jar(&dir, "b.ext", "1.0", &[]), None, &dir).unwrap();
        let a = install_local(&local_jar(&dir, "a.ext", "1.0", &[]), Some(&icon_a), &dir).unwrap();
        let b = install_local(&local_jar(&dir, "b.ext", "2.0", &[]), Some(&icon_b), &dir).unwrap();
        assert_eq!(
            icon_for(&a, &dir).as_deref(),
            Some(format!("icons/{}", hash(&bytes_a)).as_str()),
            "the new extension keeps its own picked icon"
        );
        assert_eq!(
            icon_for(&b, &dir).as_deref(),
            Some(format!("icons/{}", hash(&bytes_b)).as_str()),
            "the updated extension keeps its own picked icon"
        );
        assert!(!old_b.exists(), "the replaced version is gone");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    struct RestorePermissions {
        path: PathBuf,
        permissions: std::fs::Permissions,
    }

    #[cfg(unix)]
    impl Drop for RestorePermissions {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.path, self.permissions.clone());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_sidecar_replace_keeps_the_old_icon_pointer() {
        let dir = temp("sidecar-replace");
        let first = png_with([1, 2, 3, 255]);
        let source = dir.join("first.png");
        std::fs::write(&source, &first).unwrap();
        let picked = local(&dir, "my.ext", "1.0");
        let jar = install_local(&picked, Some(&source), &dir).unwrap();
        let old_pointer = icon_for(&jar, &dir).unwrap();
        let new_source = dir.join("second.png");
        std::fs::write(&new_source, png_with([4, 5, 6, 255])).unwrap();

        let ext_dir = crate::extensions_dir(&dir);
        let blocked = {
            use std::os::unix::fs::PermissionsExt;
            let permissions = std::fs::metadata(&ext_dir).unwrap().permissions();
            let _restore = RestorePermissions {
                path: ext_dir.clone(),
                permissions,
            };
            std::fs::set_permissions(&ext_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            let probe = ext_dir.join(".write-probe");
            if std::fs::write(&probe, b"").is_ok() {
                let _ = std::fs::remove_file(&probe);
                false
            } else {
                crate::icons::persist_icon(&jar, &[], Some(&new_source), &dir);
                true
            }
        };

        if blocked {
            assert_eq!(
                icon_for(&jar, &dir).as_deref(),
                Some(old_pointer.as_str()),
                "the old sidecar stays valid when its replacement fails"
            );
            assert_eq!(std::fs::read(dir.join(&old_pointer)).unwrap(), first);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_interrupted_icon_replace_leaves_the_previous_sidecar() {
        let dir = temp("atomic-icon");
        let source = dir.join("first.png");
        std::fs::write(&source, png()).unwrap();
        let picked = local(&dir, "my.ext", "1.0");
        let jar = install_local(&picked, Some(&source), &dir).unwrap();
        let new_source = dir.join("second.png");
        std::fs::write(&new_source, png_with([10, 20, 30, 255])).unwrap();
        std::fs::remove_file(jar.with_extension("icon")).unwrap();
        std::fs::create_dir(jar.with_extension("icon")).unwrap();
        assert!(
            install_local(&picked, Some(&new_source), &dir).is_ok(),
            "a sidecar that cannot be written does not abort the install"
        );
        assert!(
            jar.with_extension("icon").is_dir(),
            "the existing sidecar was not destroyed"
        );
        assert_eq!(key_for(&jar), "ab".repeat(32));
        assert!(
            !std::fs::read_dir(icons_dir(&dir))
                .unwrap()
                .flatten()
                .any(|e| {
                    e.path()
                        .extension()
                        .and_then(|x| x.to_str())
                        .is_some_and(|x| x.starts_with("tmp"))
                }),
            "no temp file is left behind"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn http_icons_are_validated_before_decoding() {
        let (url, server) = serve_many(vec![
            crate::images::HUGE_PNG.to_vec(),
            vec![0; ICON_LIMIT],
            vec![0; ICON_LIMIT + 1],
        ]);
        let dir = temp("http-icons");
        let budget = fetch_icon(&url, &dir).unwrap_err();
        assert!(budget.contains("decode budget"), "{budget}");
        let at_limit = fetch_icon(&url, &dir).unwrap_err();
        assert!(at_limit.contains("not an image"), "{at_limit}");
        let over_limit = fetch_icon(&url, &dir).unwrap_err();
        assert!(!over_limit.contains("not an image"), "{over_limit}");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
