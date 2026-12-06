//! A portable copy ships with portable.txt and keeps what it saves in a data folder beside the app.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The folder a portable copy lives in, or None for an installed one
pub fn root() -> Option<&'static Path> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| root_of(&std::env::current_exe().ok()?)).as_deref()
}

pub fn data() -> Option<PathBuf> {
    Some(root()?.join("data"))
}

fn root_of(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    // A macOS bundle keeps the marker in Resources, and its data goes beside the .app so the signature stays valid
    if dir.ends_with("Contents/MacOS") {
        let contents = dir.parent()?;
        return contents.join("Resources/portable.txt").is_file().then(|| contents.parent()?.parent().map(Path::to_path_buf))?;
    }
    dir.join("portable.txt").is_file().then(|| dir.to_path_buf())
}

/// A folder inside a portable copy is saved relative to it, so it still works after the drive moves
pub fn stored(path: &Path) -> String {
    stored_in(root(), path)
}

fn stored_in(root: Option<&Path>, path: &Path) -> String {
    match root.and_then(|r| path.strip_prefix(r).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => ".".into(),
        // Forward slashes work everywhere, so the data folder can move between systems
        Some(rest) => rest.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"),
        None => path.display().to_string(),
    }
}

/// Turns a saved folder back into a path. Full paths come through unchanged.
pub fn resolve(saved: &str) -> PathBuf {
    root().map_or_else(|| saved.into(), |r| r.join(saved))
}

/// macOS runs a freshly downloaded app from a read-only copy elsewhere, where there's nowhere to save
pub fn check() {
    if cfg!(target_os = "macos") && root().is_some_and(|r| r.to_string_lossy().contains("/AppTranslocation/")) {
        let alert = r#"display alert "Nano can't save here yet" message "macOS is running this download from a temporary copy. In Terminal, type xattr -cr followed by a space, drag the Nano folder onto the window, press Return, then open Nano again.""#;
        eprintln!("portable: running from a translocated copy");
        let _ = std::process::Command::new("osascript").args(["-e", alert]).status();
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_decides_where_a_copy_keeps_its_data() {
        let dir = std::env::temp_dir().join(format!("nano-portable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bundle = dir.join("Nano.app/Contents");
        std::fs::create_dir_all(bundle.join("Resources")).unwrap();
        let (plain, bundled) = (dir.join("nano-reader"), bundle.join("MacOS/nano-reader"));
        assert_eq!((root_of(&plain), root_of(&bundled)), (None, None));
        std::fs::write(dir.join("portable.txt"), "").unwrap();
        std::fs::write(bundle.join("Resources/portable.txt"), "").unwrap();
        assert_eq!((root_of(&plain), root_of(&bundled)), (Some(dir.clone()), Some(dir.clone())));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn folders_inside_the_copy_are_saved_relative_to_it() {
        let root = Path::new("/drive/Nano");
        assert_eq!(stored_in(Some(root), &root.join("data").join("manga")), "data/manga");
        assert_eq!(stored_in(Some(root), root), ".");
        assert_eq!(stored_in(Some(root), Path::new("/home/me/manga")), "/home/me/manga");
        assert_eq!(stored_in(None, &root.join("manga")), root.join("manga").display().to_string());
        assert_eq!(Path::new("/other/Nano").join("data/manga"), Path::new("/other/Nano/data/manga"));
    }
}
