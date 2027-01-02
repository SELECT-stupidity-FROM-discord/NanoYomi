//! JAR icon extraction, Managed icon storage, Icon sidecars, preview fetching, and cleanup.

use sha2::Digest;
use std::collections::HashMap;
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::images::ICON_LIMIT;

/// Caps how many `res/` images one archive can make the installer inspect.
const MAX_ICON_CANDIDATES: usize = 128;
/// Enough of an image to read its header dimensions before ranking it.
const HEADER_PEEK: usize = 64 * 1024;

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
#[cfg(test)]
pub fn store_icon(data_dir: &Path, bytes: &[u8]) -> Result<String, String> {
    crate::images::valid(bytes)?;
    write_icon_blob(data_dir, bytes)
}

/// Writes already-validated bytes under `icons/<sha256>.img` and returns the relative pointer.
fn write_icon_blob(data_dir: &Path, bytes: &[u8]) -> Result<String, String> {
    let name = format!("{:x}.img", sha2::Sha256::digest(bytes));
    let dir = icons_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join(&name);
    if !target.is_file()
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
        return crate::covers::fetch_preview_icon(url);
    }
    let path = managed_icon(&icons_dir(data_dir), url)
        .ok_or_else(|| format!("{url}: not a managed pointer"))?;
    read_icon_file(&path)
}

/// The largest valid image directly under `res/` in a JAR, so installs need no CDN.
fn jar_icon(jar: &Path) -> Option<Vec<u8>> {
    let file = BufReader::new(std::fs::File::open(jar).ok()?);
    let mut zip = zip::ZipArchive::new(file).ok()?;
    let mut ranked = Vec::new();
    let mut seen = 0;
    for i in 0..zip.len() {
        let Ok(mut entry) = zip.by_index(i) else {
            continue;
        };
        let Ok(name) = entry.name() else { continue };
        if entry.is_dir() || entry.size() > ICON_LIMIT as u64 || !is_jar_icon_name(&name) {
            continue;
        }
        if seen == MAX_ICON_CANDIDATES {
            break;
        }
        seen += 1;
        let name = name.into_owned();
        let mut bytes = Vec::new();
        if entry
            .by_ref()
            .take(HEADER_PEEK as u64 + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        let mut size = crate::images::size(&bytes);
        if size.is_none() && bytes.len() > HEADER_PEEK {
            let remaining = (ICON_LIMIT + 1 - bytes.len()) as u64;
            if entry
                .by_ref()
                .take(remaining)
                .read_to_end(&mut bytes)
                .is_ok()
            {
                size = (bytes.len() <= ICON_LIMIT)
                    .then(|| crate::images::size(&bytes))
                    .flatten();
            }
        }
        let area = size.map_or(0, |(width, height)| u64::from(width) * u64::from(height));
        // Keep complete small icons so the winner is not decompressed twice.
        let complete = (bytes.len() <= HEADER_PEEK).then_some(bytes);
        ranked.push((area, name, i, complete));
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.into_iter().find_map(|(_, _, i, complete)| {
        let bytes = match complete {
            Some(bytes) => bytes,
            None => read_entry(&mut zip, i, ICON_LIMIT)?,
        };
        crate::images::valid(&bytes).is_ok().then_some(bytes)
    })
}

fn read_entry<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
    i: usize,
    limit: usize,
) -> Option<Vec<u8>> {
    let mut entry = zip.by_index(i).ok()?;
    let mut bytes = Vec::new();
    entry
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

/// Only icon formats directly under `res/` count, so unrelated images aren't mistaken for the icon.
fn is_jar_icon_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("res/") else {
        return false;
    };
    if rest.contains('/') || rest.contains('\\') {
        return false;
    }
    let Some((stem, ext)) = rest.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "jxl")
}

/// Serializes sidecar and blob changes so cleanup can't drop an icon another install is linking.
static ICON_LOCK: Mutex<()> = Mutex::new(());

fn lock_icons() -> std::sync::MutexGuard<'static, ()> {
    ICON_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_valid_picked_icon(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = read_icon_file(path)?;
    crate::images::valid(&bytes)?;
    Ok(bytes)
}

/// Reads the picked icon or JAR icon for the drawer in memory.
pub(crate) fn local_icon_bytes(jar: &Path, picked: Option<&Path>) -> Option<Vec<u8>> {
    if let Some(path) = picked {
        match read_valid_picked_icon(path) {
            Ok(bytes) => return Some(bytes),
            Err(e) => eprintln!("icon: {e}"),
        }
    }
    jar_icon(jar)
}

/// Uses the picked, JAR, or previous Managed icon; failures leave the extension without an icon.
pub fn persist_icon(jar: &Path, previous: &[PathBuf], picked: Option<&Path>, data_dir: &Path) {
    if let Some(bytes) = read_picked_icon(picked)
        && save_icon(jar, data_dir, &bytes)
    {
        return;
    }
    if let Some(bytes) = jar_icon(jar)
        && save_icon(jar, data_dir, &bytes)
    {
        return;
    }
    let _guard = lock_icons();
    let Some(pointer) = previous.iter().find_map(|old| icon_for(old, data_dir)) else {
        return;
    };
    if let Err(e) = write_sidecar(jar, &pointer) {
        eprintln!("icon: {e}");
    }
}

/// Returns false when saving the icon fails, so callers try the next source.
fn save_icon(jar: &Path, data_dir: &Path, bytes: &[u8]) -> bool {
    let _guard = lock_icons();
    let pointer = match write_icon_blob(data_dir, bytes) {
        Ok(pointer) => pointer,
        Err(e) => {
            eprintln!("icon: {e}");
            return false;
        }
    };
    match write_sidecar(jar, &pointer) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("icon: {e}");
            false
        }
    }
}

fn write_sidecar(jar: &Path, pointer: &str) -> Result<(), String> {
    let icon_file = jar.with_extension("icon");
    if std::fs::read_to_string(&icon_file)
        .ok()
        .and_then(|text| managed_hash(text.trim()))
        == managed_hash(pointer)
    {
        return Ok(());
    }
    crate::atomic_write(&icon_file, pointer.as_bytes())
        .map_err(|e| format!("{}: {e}", icon_file.display()))
}

/// A bad picked icon logs an error so callers fall back to the next source.
fn read_picked_icon(icon: Option<&Path>) -> Option<Vec<u8>> {
    icon.and_then(|p| match read_valid_picked_icon(p) {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            eprintln!("icon: {e}");
            None
        }
    })
}

/// Removes the Icon sidecar without dropping a Managed icon another jar still uses.
pub fn remove_icon(jar: &Path, data_dir: &Path) {
    let _guard = lock_icons();
    let icon_file = jar.with_extension("icon");
    if let Ok(text) = std::fs::read_to_string(&icon_file) {
        remove_icon_blob(&icon_file, &text, data_dir);
    }
    let _ = std::fs::remove_file(&icon_file);
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || std::fs::canonicalize(a)
            .ok()
            .zip(std::fs::canonicalize(b).ok())
            .is_some_and(|(a, b)| a == b)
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
        .any(|(path, other)| other == hash && !same_file(&path, icon_file))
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
// Files from an interrupted write wait for startup, so sweeps never race with installs.
pub fn sweep_icons(data_dir: &Path) {
    let _guard = lock_icons();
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
        png_sized(8, 8, color)
    }

    pub(crate) fn png_sized(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
        image_sized(image::ImageFormat::Png, w, h, color)
    }

    pub(crate) fn jpeg_sized(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
        image_sized(image::ImageFormat::Jpeg, w, h, color)
    }

    fn jpeg_with_header_padding(w: u32, h: u32, color: [u8; 4], pad: usize) -> Vec<u8> {
        const MAX_APP1_PAYLOAD: usize = u16::MAX as usize - 2;
        let jpeg = jpeg_sized(w, h, color);
        let mut padded = Vec::with_capacity(jpeg.len() + pad);
        padded.extend_from_slice(&jpeg[..2]);
        let mut left = pad;
        while left > 0 {
            let len = left.min(MAX_APP1_PAYLOAD);
            padded.extend_from_slice(&[0xFF, 0xE1]);
            let segment = u16::try_from(len + 2).unwrap();
            padded.extend_from_slice(&segment.to_be_bytes());
            let start = padded.len();
            padded.resize(start + len, 0);
            left -= len;
        }
        padded.extend_from_slice(&jpeg[2..]);
        padded
    }

    pub(crate) fn webp_sized(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
        image_sized(image::ImageFormat::WebP, w, h, color)
    }

    fn image_sized(format: image::ImageFormat, w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(color));
        let mut out = std::io::Cursor::new(vec![]);
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, format)
            .unwrap();
        out.into_inner()
    }

    pub(crate) fn jar_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
        for (name, bytes) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    pub(crate) fn jar_file(dir: &Path, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
        let jar = dir.join(name);
        std::fs::write(&jar, jar_with(entries)).unwrap();
        jar
    }

    pub(crate) fn register_jxl() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let _ = jxl_oxide::integration::register_image_decoding_hook();
        });
    }

    fn from_hex(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    pub(crate) fn jxl_16() -> Vec<u8> {
        from_hex(
            "ff0a430600138802007800b59fe0258ccdf6c22021e10cf1365c15cd93840353656f081a4310402509",
        )
    }

    pub(crate) fn jxl_32() -> Vec<u8> {
        from_hex(
            "ff0a470600138802007c00b59fe0258ccdf6c22021e1a8416936c103000000c4000000c33501002a4900",
        )
    }

    fn jxl_huge() -> Vec<u8> {
        from_hex(
            "ff0a3a9ce8700e00138802007800b59fe0258ccdf6c22021e10cf1365c15cd93840353656f081a4310402509",
        )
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
    fn the_largest_valid_jar_icon_wins() {
        let dir = temp("jar-largest");
        let small = png_sized(8, 8, [255, 0, 0, 255]);
        let mid = png_sized(16, 16, [0, 0, 255, 255]);
        let big_jpeg = jpeg_sized(32, 16, [0, 255, 0, 255]);
        let jar = jar_file(
            &dir,
            "big.jar",
            &[
                ("res/small.png", &small),
                ("res/mid.png", &mid),
                ("res/big.jpg", &big_jpeg),
            ],
        );
        assert_eq!(
            jar_icon(&jar),
            Some(big_jpeg.clone()),
            "a larger JPEG beats smaller PNGs"
        );

        let tied = png_sized(32, 16, [9, 9, 9, 255]);
        let jar = jar_file(
            &dir,
            "tied.jar",
            &[("res/big.jpg", &big_jpeg), ("res/aaa.png", &tied)],
        );
        assert_eq!(
            jar_icon(&jar),
            Some(tied),
            "equal sizes take the first entry name"
        );

        let valid = png_sized(8, 8, [3, 3, 3, 255]);
        let corrupt: Vec<String> = (0..129).map(|n| format!("res/corrupt{n:03}.png")).collect();
        let entries: Vec<(&str, &[u8])> = std::iter::once(("res/valid.png", valid.as_slice()))
            .chain(
                corrupt
                    .iter()
                    .map(|name| (name.as_str(), &crate::images::HUGE_PNG[..])),
            )
            .collect();
        let jar = jar_file(&dir, "many.jar", &entries);
        assert_eq!(
            jar_icon(&jar),
            Some(valid),
            "a valid icon still wins after higher-ranked corrupt ones fail"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn jar_icon_stops_after_the_candidate_cap() {
        let dir = temp("jar-cap");
        let small = png_sized(8, 8, [1, 2, 3, 255]);
        let huge = png_sized(64, 64, [4, 5, 6, 255]);
        let names: Vec<String> = (0..MAX_ICON_CANDIDATES)
            .map(|n| format!("res/{n:03}.png"))
            .collect();
        let mut entries: Vec<(&str, &[u8])> = names
            .iter()
            .map(|name| (name.as_str(), small.as_slice()))
            .collect();
        entries.push(("res/zzz.png", &huge));
        let jar = jar_file(&dir, "many.jar", &entries);
        assert_eq!(
            jar_icon(&jar),
            Some(small.clone()),
            "entries past the scan cap are not inspected"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_jpeg_with_a_large_header_is_ranked_by_its_dimensions() {
        let dir = temp("jar-jpeg-header");
        let png = png_sized(8, 8, [1, 2, 3, 255]);
        let jpeg = jpeg_with_header_padding(32, 16, [4, 5, 6, 255], HEADER_PEEK + 1024);
        assert_eq!(crate::images::size(&jpeg[..HEADER_PEEK]), None);
        assert_eq!(crate::images::size(&jpeg), Some((32, 16)));
        assert!(crate::images::valid(&jpeg).is_ok());
        let jar = jar_file(
            &dir,
            "padded.jar",
            &[("res/small.png", &png), ("res/padded.jpg", &jpeg)],
        );
        assert_eq!(
            jar_icon(&jar),
            Some(jpeg),
            "a JPEG whose header passes the peek still ranks by size"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn jar_icon_reads_webp_and_jxl() {
        register_jxl();
        let dir = temp("jar-formats");
        let png = png_sized(8, 8, [1, 1, 1, 255]);
        let jpeg = jpeg_sized(16, 8, [2, 2, 2, 255]);
        let webp = webp_sized(16, 16, [3, 3, 3, 255]);
        let jxl = jxl_32();
        let jar = jar_file(
            &dir,
            "mixed.jar",
            &[
                ("res/a.png", &png),
                ("res/b.jpg", &jpeg),
                ("res/c.webp", &webp),
                ("res/d.jxl", &jxl),
            ],
        );
        assert_eq!(
            jar_icon(&jar),
            Some(jxl.clone()),
            "all supported formats compete by dimensions"
        );

        let jar = jar_file(&dir, "webp.jar", &[("res/icon.webp", &webp)]);
        assert_eq!(jar_icon(&jar), Some(webp), "a WebP-only JAR works");

        let jar = jar_file(&dir, "jxl.jar", &[("RES/ICON.JXL", &jxl)]);
        assert_eq!(jar_icon(&jar), Some(jxl), "a JXL-only JAR works");
        assert_eq!(crate::images::size(&jxl_16()), Some((16, 16)));
        let huge = jxl_huge();
        assert_eq!(crate::images::size(&huge), Some((5000, 5000)));
        assert!(
            crate::images::valid(&huge)
                .unwrap_err()
                .contains("decode budget"),
            "JXL limits apply through the decoding hook"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn with_declared_size(mut jar: Vec<u8>, name: &str, size: u32) -> Vec<u8> {
        let mut pos = 0;
        while let Some(found) = jar[pos..]
            .windows(4)
            .position(|w| w == [0x50, 0x4b, 0x01, 0x02])
        {
            let off = pos + found;
            let name_len = u16::from_le_bytes([jar[off + 28], jar[off + 29]]) as usize;
            if &jar[off + 46..off + 46 + name_len] == name.as_bytes() {
                jar[off + 24..off + 28].copy_from_slice(&size.to_le_bytes());
                return jar;
            }
            pos = off + 4;
        }
        panic!("central directory entry not found");
    }

    #[test]
    fn jar_icon_skips_corrupt_and_oversized_entries() {
        register_jxl();
        let dir = temp("jar-skips");
        let ok = png_sized(8, 8, [1, 2, 3, 255]);
        let header_only = png_sized(64, 64, [255, 0, 0, 255]);
        let big_valid = png_sized(64, 64, [0, 255, 0, 255]);
        let oversized = vec![0; ICON_LIMIT + 1];
        let jar = jar_file(
            &dir,
            "mixed.jar",
            &[
                ("res/huge.png", &header_only[..33]),
                ("res/huge_dims.png", &crate::images::HUGE_PNG),
                ("res/oversized.png", &oversized),
                ("res/ok.png", &ok),
            ],
        );
        assert_eq!(
            jar_icon(&jar),
            Some(ok.clone()),
            "the next valid res/ image wins"
        );

        let spoofed = jar_with(&[("res/spoofed.png", &big_valid), ("res/small.png", &ok)]);
        let spoofed = with_declared_size(spoofed, "res/spoofed.png", (ICON_LIMIT + 1) as u32);
        let spoofed_path = dir.join("spoofed.jar");
        std::fs::write(&spoofed_path, spoofed).unwrap();
        assert_eq!(
            jar_icon(&spoofed_path),
            Some(ok),
            "an entry whose declared size is over the limit is skipped before reading"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn jar_icon_ignores_unrelated_images_and_matches_names() {
        register_jxl();
        let dir = temp("jar-unrelated");
        let ok = png_sized(8, 8, [1, 2, 3, 255]);
        let big_elsewhere = png_sized(64, 64, [0, 255, 0, 255]);
        let jar = jar_file(
            &dir,
            "mixed.jar",
            &[
                ("res/big.gif", &big_elsewhere),
                ("res/big.avif", include_bytes!("../testdata/red.avif")),
                ("res/drawable/nested.png", &big_elsewhere),
                ("big.png", &big_elsewhere),
                ("res/ok.png", &ok),
            ],
        );
        assert_eq!(jar_icon(&jar), Some(ok), "unrelated images are ignored");

        let upper = jpeg_sized(8, 8, [7, 7, 7, 255]);
        let jar = jar_file(&dir, "upper.jar", &[("RES/ICON.JPEG", &upper)]);
        assert_eq!(
            jar_icon(&jar),
            Some(upper),
            "entry names match case-insensitively"
        );

        let jar = jar_file(
            &dir,
            "nores.jar",
            &[
                ("big.png", &big_elsewhere),
                ("res/drawable/x.png", &big_elsewhere),
            ],
        );
        assert_eq!(
            jar_icon(&jar),
            None,
            "nested and top-level images are ignored"
        );
        let plain = dir.join("plain.jar");
        std::fs::write(&plain, b"not a zip").unwrap();
        assert_eq!(jar_icon(&plain), None);
        assert_eq!(jar_icon(&dir.join("missing.jar")), None);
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
    fn remove_icon_blob_matches_equivalent_sidecar_paths() {
        let dir = temp("sidecar-alias");
        let pointer = store_icon(&dir, &png()).unwrap();
        let ext_dir = dir.join("extensions");
        std::fs::create_dir_all(&ext_dir).unwrap();
        let sidecar = ext_dir.join("my.ext-1.0.icon");
        std::fs::write(&sidecar, pointer.as_bytes()).unwrap();
        let alias = ext_dir
            .join("..")
            .join("extensions")
            .join("my.ext-1.0.icon");
        assert_ne!(sidecar, alias);
        remove_icon_blob(&alias, &pointer, &dir);
        assert!(
            !dir.join(&pointer).exists(),
            "an equivalent sidecar path still counts as the same reference"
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
