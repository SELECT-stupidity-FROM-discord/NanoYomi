//! Managed icon storage, Icon sidecars, fetching, and cleanup.

use sha2::Digest;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::images::ICON_LIMIT;

const ICON_TIMEOUT: Duration = Duration::from_secs(15);
const ICON_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn icons_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("icons")
}

fn is_url(s: &str) -> bool {
    ["https://", "http://"].iter().any(|prefix| {
        s.get(..prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
    })
}

/// Only `<64 hex>.img` names inside `icons/` are managed pointers, normalized to lowercase.
fn managed_hash(pointer: &str) -> Option<String> {
    let name = pointer.strip_prefix("icons/")?.strip_suffix(".img")?;
    (name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| name.to_ascii_lowercase())
}

/// Resolves any letter case in a managed pointer to the canonical lowercase `<hash>.img` path.
fn managed_icon(icons: &Path, pointer: &str) -> Option<PathBuf> {
    managed_hash(pointer).map(|h| icons.join(format!("{h}.img")))
}

fn read_icon_file(path: &Path) -> Result<Vec<u8>, String> {
    let mut file = std::fs::File::open(path).map_err(|e| {
        if path.is_dir() {
            format!("{}: not a file", path.display())
        } else {
            format!("{}: {e}", path.display())
        }
    })?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a file", path.display()));
    }
    if meta.len() > ICON_LIMIT as u64 {
        return Err(format!("{}: icon is too large", path.display()));
    }
    let mut bytes = Vec::with_capacity(meta.len().min(ICON_LIMIT as u64) as usize);
    let read = file
        .by_ref()
        .take(ICON_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if read > ICON_LIMIT {
        return Err(format!("{}: icon is too large", path.display()));
    }
    Ok(bytes)
}

/// Saves image bytes under `icons/<sha256>.img` and returns the relative pointer.
pub fn store_icon(data_dir: &Path, bytes: &[u8]) -> Result<String, String> {
    crate::images::valid(bytes)?;
    let name = format!("{:x}.img", sha2::Sha256::digest(bytes));
    let dir = icons_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join(&name);
    if !target.exists()
        && let Err(e) = crate::atomic_write(&target, bytes)
        && !target.is_file()
    {
        return Err(format!("{}: {e}", target.display()));
    }
    Ok(format!("icons/{name}"))
}

/// A saved icon takes precedence over a repository's icon URL.
pub fn displayed_icon(icons: &HashMap<String, String>, pkg: &str, index_url: &str) -> String {
    icons
        .get(pkg)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(index_url)
        .to_string()
}

/// Loads a Managed icon pointer or fetches an icon URL; sidecars only pass managed pointers.
pub fn fetch_icon(url: &str, data_dir: &Path) -> Result<Vec<u8>, String> {
    if is_url(url) {
        let bytes = fetch_url_bytes(url)?;
        crate::images::valid(&bytes)?;
        return Ok(bytes);
    }
    let path = managed_icon(&icons_dir(data_dir), url)
        .ok_or_else(|| format!("{url}: not a managed pointer"))?;
    read_icon_file(&path)
}

fn fetch_url_bytes(url: &str) -> Result<Vec<u8>, String> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(ICON_TIMEOUT))
        .timeout_connect(Some(ICON_CONNECT_TIMEOUT))
        .build();
    let mut res = ureq::Agent::new_with_config(config)
        .get(url)
        .call()
        .map_err(|e| format!("{url}: {e}"))?;
    res.body_mut()
        .with_config()
        .limit(ICON_LIMIT as u64)
        .read_to_vec()
        .map_err(|e| format!("{url}: {e}"))
}

/// An icon download is best effort; an update keeps the previous icon if none arrives.
pub fn persist_icon(url: &str, jar: &Path, previous: Option<&Path>, data_dir: &Path) {
    let icon_file = jar.with_extension("icon");
    if icon_file.exists() {
        return;
    }
    let pointer = fetch_and_store_icon(url, data_dir)
        .ok()
        .flatten()
        .or_else(|| previous.and_then(|old| icon_for(old, data_dir)));
    if let Some(pointer) = pointer
        && let Err(e) = crate::atomic_write(&icon_file, pointer.as_bytes())
    {
        eprintln!("icon: {}: {e}", icon_file.display());
    }
}

/// Repository installs may download their listed icon URL; non-URL values are skipped.
fn fetch_and_store_icon(url: &str, data_dir: &Path) -> Result<Option<String>, String> {
    if !is_url(url) {
        return Ok(None);
    }
    store_icon(data_dir, &fetch_url_bytes(url)?).map(Some)
}

/// A bad picked icon leaves the current one alone.
pub fn store_picked_icon(icon: Option<&Path>, data_dir: &Path) -> Option<String> {
    icon.and_then(
        |p| match read_icon_file(p).and_then(|bytes| store_icon(data_dir, &bytes)) {
            Ok(pointer) => Some(pointer),
            Err(e) => {
                eprintln!("icon: {e}");
                None
            }
        },
    )
}

/// Writes through a temp file so an interrupted replace keeps the old pointer.
pub fn write_icon_sidecar(jar: &Path, pointer: &str) -> Result<(), String> {
    crate::atomic_write(&jar.with_extension("icon"), pointer.as_bytes())
}

/// Clears the Icon sidecar; a missing one is fine.
pub fn clear_icon_sidecar(jar: &Path) {
    let _ = std::fs::remove_file(jar.with_extension("icon"));
}

/// Removes the Icon sidecar without dropping a Managed icon another jar still uses.
pub fn remove_icon(jar: &Path, data_dir: &Path) {
    let icon_file = jar.with_extension("icon");
    if let Ok(text) = std::fs::read_to_string(&icon_file) {
        remove_icon_blob(&icon_file, &text, data_dir);
    }
    let _ = std::fs::remove_file(&icon_file);
}

fn referenced_hashes(data_dir: &Path) -> Vec<(PathBuf, String)> {
    let mut found = vec![];
    if let Ok(sidecars) = std::fs::read_dir(crate::extensions_dir(data_dir)) {
        for entry in sidecars.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("icon") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Some(hash) = managed_hash(text.trim())
            {
                found.push((path, hash));
            }
        }
    }
    found
}

/// Deletes a Managed icon once no other Icon sidecar points at it.
fn remove_icon_blob(icon_file: &Path, pointer: &str, data_dir: &Path) {
    let Some(hash) = managed_hash(pointer.trim()) else {
        return;
    };
    if referenced_hashes(data_dir)
        .into_iter()
        .any(|(path, other)| path != icon_file && other == hash)
    {
        return;
    }
    let _ = std::fs::remove_file(icons_dir(data_dir).join(format!("{hash}.img")));
}

/// Reads the Icon sidecar, returning its pointer only when the Managed icon exists.
pub fn icon_for(jar: &Path, data_dir: &Path) -> Option<String> {
    let icon = std::fs::read_to_string(jar.with_extension("icon"))
        .ok()?
        .trim()
        .to_string();
    if icon.is_empty() {
        return None;
    }
    managed_icon(&icons_dir(data_dir), &icon)
        .filter(|p| p.is_file())
        .map(|_| icon)
}

/// Deletes Managed icons no Icon sidecar points at, plus interrupted temp files.
// shortcut: files from an interrupted write wait for startup, so sweeps never race with installs.
pub fn sweep_icons(data_dir: &Path) {
    let icons = icons_dir(data_dir);
    let Ok(entries) = std::fs::read_dir(&icons) else {
        return;
    };
    let used: std::collections::HashSet<String> = referenced_hashes(data_dir)
        .into_iter()
        .map(|(_, hash)| hash)
        .collect();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let keep = name
            .strip_suffix(".img")
            .is_some_and(|h| used.contains(&h.to_ascii_lowercase()));
        if !keep {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(crate) fn temp(name: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "nano-icons-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn png_with(color: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba(color));
        let mut out = std::io::Cursor::new(vec![]);
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    pub(crate) fn png() -> Vec<u8> {
        png_with([200, 100, 50, 255])
    }

    pub(crate) fn hash(bytes: &[u8]) -> String {
        format!("{:x}.img", sha2::Sha256::digest(bytes))
    }

    #[test]
    fn a_saved_icon_beats_the_repo_url() {
        let saved = HashMap::from([("my.ext".to_string(), "icons/abc.img".to_string())]);
        assert_eq!(
            displayed_icon(&saved, "my.ext", "https://i.example/icon.png"),
            "icons/abc.img"
        );
        assert_eq!(
            displayed_icon(&saved, "other.ext", "https://i.example/icon.png"),
            "https://i.example/icon.png"
        );
        let empty = HashMap::from([("my.ext".to_string(), String::new())]);
        assert_eq!(
            displayed_icon(&empty, "my.ext", "https://i.example/icon.png"),
            "https://i.example/icon.png"
        );
    }

    #[test]
    fn non_managed_sidecars_are_ignored() {
        let dir = temp("non-managed");
        let ext_dir = dir.join("extensions");
        std::fs::create_dir_all(&ext_dir).unwrap();
        let jar = ext_dir.join("my.ext-1.0.jar");
        std::fs::write(&jar, b"jar").unwrap();
        let icon_file = jar.with_extension("icon");
        let outside = dir.join("outside.png");
        std::fs::write(&outside, png()).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/icon.png", listener.local_addr().unwrap());
        for sidecar in [
            url,
            outside.to_str().unwrap().to_string(),
            "icons/not-a-hash.img".to_string(),
            format!("icons/{}.img", "a".repeat(64)),
        ] {
            std::fs::write(&icon_file, &sidecar).unwrap();
            assert_eq!(icon_for(&jar, &dir), None, "{sidecar}");
        }
        assert!(
            listener.accept().is_err(),
            "a non-managed sidecar must not hit the network"
        );
        let pointer = store_icon(&dir, &png()).unwrap();
        std::fs::write(&icon_file, pointer.as_bytes()).unwrap();
        assert_eq!(
            icon_for(&jar, &dir).as_deref(),
            Some(pointer.as_str()),
            "a managed pointer still resolves"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn size_and_kind_are_checked_before_reading() {
        let dir = temp("read-check");
        let huge = dir.join("huge.png");
        std::fs::write(&huge, vec![0; ICON_LIMIT + 1]).unwrap();
        let err = read_icon_file(&huge).unwrap_err();
        assert!(
            err.contains("too large") && err.contains("huge.png"),
            "{err}"
        );
        let exact = dir.join("exact.bin");
        std::fs::write(&exact, vec![0; ICON_LIMIT]).unwrap();
        assert_eq!(read_icon_file(&exact).unwrap().len(), ICON_LIMIT);
        std::fs::write(&exact, vec![0; ICON_LIMIT + 1]).unwrap();
        assert!(read_icon_file(&exact).unwrap_err().contains("too large"));
        std::fs::create_dir(dir.join("folder")).unwrap();
        assert!(
            read_icon_file(&dir.join("folder"))
                .unwrap_err()
                .contains("not a file")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn url_schemes_and_managed_pointers_are_strict() {
        let dir = temp("pointer-strict");
        assert!(is_url("HTTP://I.EXAMPLE/icon.png"));
        assert!(is_url("https://i.example/icon.png"));
        assert!(!is_url("file:///tmp/icon.png"));
        assert!(!is_url("data:image/png;base64,AAAA"));
        let icons = icons_dir(&dir);
        let hash = "a".repeat(64);
        assert_eq!(
            managed_icon(&icons, &format!("icons/{hash}.img")).unwrap(),
            icons.join(format!("{hash}.img"))
        );
        assert_eq!(
            managed_icon(&icons, &format!("icons/{}.img", "A".repeat(64))).unwrap(),
            icons.join(format!("{}.img", "a".repeat(64)))
        );
        assert!(managed_icon(&icons, "icons/../x.img").is_none());
        assert!(managed_icon(&icons, &format!("icons/{}.img", "a".repeat(63))).is_none());
        assert!(managed_icon(&icons, &format!("icons/{}.img", "a".repeat(65))).is_none());
        assert!(managed_icon(&icons, &format!("icons/{hash}.png")).is_none());
        let outside = dir.join("outside.png");
        std::fs::write(&outside, png()).unwrap();
        assert!(
            fetch_icon(outside.to_str().unwrap(), &dir).is_err(),
            "raw filesystem paths are not icons"
        );
        let picked = dir.join("picked.jar");
        std::fs::write(&picked, b"jar").unwrap();
        let local = crate::extensions::local_from(
            picked,
            &serde_json::json!({ "pkg": "my.url", "version": "1.0", "name": "Mine", "key": "ab".repeat(32) }),
        )
        .unwrap();
        let jar = crate::extensions::install_local(
            &local,
            Some(Path::new("HTTP://I.EXAMPLE/icon.png")),
            &dir,
        )
        .unwrap();
        assert_eq!(
            icon_for(&jar, &dir),
            None,
            "local installs don't store URLs"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sweep_icons_keeps_uppercase_pointers() {
        let dir = temp("uppercase-icon");
        let pointer = store_icon(&dir, &png()).unwrap();
        let hash = pointer
            .strip_prefix("icons/")
            .unwrap()
            .strip_suffix(".img")
            .unwrap()
            .to_ascii_uppercase();
        let upper = format!("icons/{hash}.img");
        let ext_dir = dir.join("extensions");
        std::fs::create_dir_all(&ext_dir).unwrap();
        let jar = ext_dir.join("my.ext-1.0.jar");
        std::fs::write(jar.with_extension("icon"), upper.as_bytes()).unwrap();
        sweep_icons(&dir);
        assert!(
            dir.join(&pointer).exists(),
            "an uppercase pointer still keeps its Managed icon"
        );
        assert_eq!(
            icon_for(&jar, &dir).as_deref(),
            Some(upper.as_str()),
            "uppercase pointers resolve on every system"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
