//! Covers load when their card is drawn, through the extension, and are decoded at card size.
//! A downloaded series with no working cover borrows one from its own folder.

use crate::downloads::{chapter_name, images_in, is_archive, is_image, natural};
use crate::images::{self, ImageCache, Picture};
use crate::migrate::chapter_number;
use crate::theme::rgb;
use crate::u;
use crate::{SURFACE, Source, TEXT, drop_images};
use gpui::{
    AnyElement, Bounds, Context, Entity, FontWeight, IntoElement, ObjectFit, ParentElement, Pixels,
    RenderImage, SharedString, Styled, StyledImage, div, img, point, prelude::FluentBuilder, px,
    relative,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const CARD_W: f32 = 168.;
pub const CARD_H: f32 = 252.;

/// How many cards fit across `width` (in real pixels), and how wide each is in design points.
pub fn grid(width: f32, pad: f32, gap: f32, min: f32) -> (usize, f32) {
    let inner = (width / crate::zoom() - 2. * pad).max(min);
    let cols = (((inner + gap) / (min + gap)).floor() as usize).max(1);
    (cols, (inner - gap * (cols - 1) as f32) / cols as f32)
}

#[cfg(test)]
#[test]
fn grid_fills_the_width() {
    let (cols, w) = grid(1280., 40., 24., CARD_W);
    assert_eq!(cols, 6);
    assert!((cols as f32 * w + 5. * 24. - 1200.).abs() < 0.01);
    assert_eq!(grid(100., 40., 24., CARD_W).0, 1);
}

/// Cached images on disk are reused for this long before asking the source again.
const CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const ICON_TIMEOUT: Duration = Duration::from_secs(15);
const ICON_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn set_cache_dir(dir: PathBuf) {
    let _ = CACHE_DIR.set(dir);
}

pub fn clear_cache() {
    if let Some(dir) = CACHE_DIR.get() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

static ICON_CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn set_icon_cache_dir(dir: PathBuf) {
    let _ = ICON_CACHE_DIR.set(dir);
}

pub fn clear_icon_cache() {
    if let Some(dir) = ICON_CACHE_DIR.get() {
        clear_icon_cache_in(dir);
    }
}

fn clear_icon_cache_in(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

static CUSTOM_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn set_custom_dir(dir: PathBuf) {
    let _ = CUSTOM_DIR.set(dir);
}

pub fn custom_dir_ready() -> bool {
    CUSTOM_DIR.get().is_some()
}

/// Custom covers are plain filenames inside `CUSTOM_DIR`, never paths.
fn valid_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
        return false;
    }
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(std::path::Component::Normal(part)), None) if part.to_str() == Some(name))
}

fn custom_path_in(dir: &Path, name: &str) -> Option<PathBuf> {
    valid_name(name).then(|| dir.join(name))
}

pub fn custom_path(name: &str) -> Option<PathBuf> {
    CUSTOM_DIR.get().and_then(|d| custom_path_in(d, name))
}

pub fn has_custom(name: &str) -> bool {
    custom_path(name).is_some_and(|p| p.is_file())
}

fn write_custom_in(dir: &Path, bytes: &[u8], key: &str, ext: &str) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let base = format!("{:016x}-{}", crate::fnv(key), crate::store::now_ms());
    let mut n = 0;
    let mut name = format!("{base}.{ext}");
    while dir.join(&name).exists() {
        n += 1;
        name = format!("{base}-{n}.{ext}");
    }
    let dest = dir.join(&name);
    if let Err(e) = std::fs::write(&dest, bytes) {
        let _ = std::fs::remove_file(&dest);
        return Err(format!("{}: {e}", dest.display()));
    }
    Ok(name)
}

fn save_custom_in(dir: &Path, src: &Path, key: &str) -> Result<String, String> {
    let bytes = std::fs::read(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let ext = images::validate_image(&bytes)?;
    write_custom_in(dir, &bytes, key, ext)
}

pub fn save_custom(src: &Path, key: &str) -> Result<String, String> {
    let dir = CUSTOM_DIR
        .get()
        .ok_or_else(|| "custom covers folder not set".to_string())?;
    save_custom_in(dir, src, key)
}

fn copy_custom_in(dir: &Path, name: &str, key: &str) -> Result<String, String> {
    let path = custom_path_in(dir, name).ok_or_else(|| "invalid custom cover name".to_string())?;
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let ext = images::validate_image(&bytes)?;
    write_custom_in(dir, &bytes, key, ext)
}

/// Makes a separate copy of an existing custom cover under a new filename.
pub fn copy_custom(name: &str, key: &str) -> Result<String, String> {
    let dir = CUSTOM_DIR
        .get()
        .ok_or_else(|| "custom covers folder not set".to_string())?;
    copy_custom_in(dir, name, key)
}

pub fn remove_custom(name: &str) {
    if let Some(p) = custom_path(name)
        && let Err(e) = std::fs::remove_file(&p)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("cover: remove {}: {e}", p.display());
    }
}

fn prune_custom_covers_in(dir: &Path, referenced: &HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if valid_name(name)
            && !referenced.contains(name)
            && entry.path().is_file()
            && let Err(e) = std::fs::remove_file(entry.path())
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("cover: remove orphan {}: {e}", entry.path().display());
        }
    }
}

/// Removes custom cover files no series points at any more.
pub fn prune_custom_covers(referenced: &HashSet<String>) {
    if let Some(dir) = CUSTOM_DIR.get() {
        prune_custom_covers_in(dir, referenced);
    }
}

fn cache_path(url: &str) -> Option<PathBuf> {
    CACHE_DIR
        .get()
        .map(|d| d.join(format!("{:016x}", crate::fnv(url))))
}

fn fresh(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age < CACHE_TTL))
}

fn icon_cache_file(dir: &Path, url: &str) -> PathBuf {
    use sha2::Digest;
    dir.join(format!("{:x}.img", sha2::Sha256::digest(url.as_bytes())))
}

fn http_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(ICON_TIMEOUT))
            .timeout_connect(Some(ICON_CONNECT_TIMEOUT))
            .build();
        ureq::Agent::new_with_config(config)
    })
}

fn fetch_url_bytes(url: &str) -> Result<Vec<u8>, String> {
    let mut res = http_agent()
        .get(url)
        .call()
        .map_err(|e| format!("{url}: {e}"))?;
    res.body_mut()
        .with_config()
        .limit(images::ICON_LIMIT as u64)
        .read_to_vec()
        .map_err(|e| format!("{url}: {e}"))
}

fn read_cached_icon(path: &Path, fresh_only: bool) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > images::ICON_LIMIT as u64 {
        return None;
    }
    if fresh_only {
        let modified = meta.modified().ok()?;
        if !modified.elapsed().is_ok_and(|age| age < CACHE_TTL) {
            return None;
        }
    }
    let bytes = std::fs::read(path).ok()?;
    images::valid(&bytes).is_ok().then_some(bytes)
}

fn fetch_icon_url_in(cache: Option<&Path>, url: &str) -> Result<Vec<u8>, String> {
    let path = cache.map(|dir| icon_cache_file(dir, url));
    if let Some(bytes) = path.as_deref().and_then(|p| read_cached_icon(p, true)) {
        return Ok(bytes);
    }
    let downloaded = fetch_url_bytes(url).and_then(|bytes| {
        images::valid(&bytes)?;
        Ok(bytes)
    });
    match downloaded {
        Ok(bytes) => {
            if let Some(target) = &path
                && let Some(dir) = target.parent()
            {
                let saved = std::fs::create_dir_all(dir)
                    .map_err(|e| e.to_string())
                    .and_then(|()| crate::atomic_write(target, &bytes));
                if let Err(e) = saved {
                    eprintln!("icon cache: {}: {e}", target.display());
                }
            }
            Ok(bytes)
        }
        Err(e) => path
            .as_deref()
            .and_then(|p| read_cached_icon(p, false))
            .ok_or(e),
    }
}

/// Fetches and validates a Preview icon URL through the shared seven-day disk cache.
pub(crate) fn fetch_preview_icon(url: &str) -> Result<Vec<u8>, String> {
    fetch_icon_url_in(ICON_CACHE_DIR.get().map(PathBuf::as_path), url)
}

/// Uses the disk copy while it's under a week old, or any old copy if the download fails.
pub async fn load_cover(
    source: &Source,
    cx: &mut gpui::AsyncApp,
    url: &str,
) -> Result<Picture, String> {
    let size = || images::fill((CARD_W * 2.) as u32, (CARD_H * 2.) as u32);
    let read = move |p: PathBuf| async move {
        images::decode_bytes(std::fs::read(&p).map_err(|e| e.to_string())?, size()).await
    };
    let cached = cache_path(url);
    if let Some(p) = cached.clone().filter(|p| fresh(p))
        && let Ok(picture) = cx.background_executor().spawn(read(p)).await
    {
        return Ok(picture);
    }
    let downloaded = source
        .call(cx, "download", json!({ "url": url }))
        .await
        .and_then(|v| {
            v.as_str()
                .map(PathBuf::from)
                .ok_or_else(|| "no file from host".to_string())
        });
    let path = match (downloaded, &cached) {
        (Ok(path), _) => path,
        (Err(e), Some(p)) if p.exists() => {
            return cx
                .background_executor()
                .spawn(read(p.clone()))
                .await
                .map_err(|_| e);
        }
        (Err(e), _) => return Err(e),
    };
    let Some(target) = cached else {
        return cx
            .background_executor()
            .spawn(images::decode_file(path, size()))
            .await;
    };
    cx.background_executor()
        .spawn(async move {
            let kept = std::fs::create_dir_all(target.parent().unwrap()).and_then(|_| {
                std::fs::rename(&path, &target)
                    .or_else(|_| std::fs::copy(&path, &target).map(|_| ()))
            });
            if kept.is_err() {
                return images::decode_file(path, size()).await;
            }
            let _ = std::fs::remove_file(&path);
            let result = read(target.clone()).await;
            if result.is_err() {
                let _ = std::fs::remove_file(&target); // an error page, not a cover
            }
            result
        })
        .await
}

/// The cover as downloaded (or the user's custom cover if present), for viewing large.
pub async fn load_full(
    cx: &mut gpui::AsyncApp,
    url: Option<&str>,
    custom: Option<String>,
) -> Option<Picture> {
    if let Some(path) = custom
        .as_deref()
        .and_then(custom_path)
        .filter(|p| p.is_file())
        && let Some(pic) = cx
            .background_executor()
            .spawn(async move {
                images::decode_bytes(std::fs::read(path).ok()?, images::fit(1600, 2400))
                    .await
                    .ok()
            })
            .await
    {
        return Some(pic);
    }
    let path = cache_path(url?)?;
    cx.background_executor()
        .spawn(async move {
            images::decode_bytes(std::fs::read(path).ok()?, images::fit(1600, 2400))
                .await
                .ok()
        })
        .await
}

/// The folder or archive name of the lowest numbered chapter, by name among ties and unnumbered ones
pub fn earliest_chapter(chapters: &[Value]) -> Option<String> {
    chapters
        .iter()
        .map(|c| (chapter_number(c).unwrap_or(f64::INFINITY), chapter_name(c)))
        .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| natural(&a.1, &b.1)))
        .map(|(_, name)| name)
}

/// Names a series folder's own cover, and changes when anything at its top level is added, removed or replaced
pub fn local_key(series: &Path) -> String {
    let mut entries: Vec<_> = std::fs::read_dir(series)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            (
                e.file_name(),
                e.metadata().ok().map(|m| (m.len(), m.modified().ok())),
            )
        })
        .collect();
    entries.sort();
    let mut hash = std::hash::DefaultHasher::new();
    entries.hash(&mut hash);
    format!("local:{}:{:016x}", series.display(), hash.finish())
}

/// Skips hidden files and the copies macOS adds to archives
fn visible(name: &str) -> bool {
    !name
        .split(['/', '\\'])
        .any(|part| part.starts_with('.') || part == "__MACOSX")
}

fn cover_files(series: &Path) -> Vec<PathBuf> {
    let is_cover = |p: &PathBuf| {
        p.is_file()
            && is_image(p)
            && p.file_stem()
                .is_some_and(|s| s.eq_ignore_ascii_case("cover"))
    };
    let mut found: Vec<PathBuf> = std::fs::read_dir(series)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(is_cover)
        .collect();
    found.sort();
    found
}

/// The first page of a downloaded chapter. One from an archive is kept in the cover cache, so it's opened once.
fn first_page(series: &Path, chapter: &str) -> Option<Vec<u8>> {
    let file_name = |p: &Path| {
        p.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string()
    };
    let dir = series.join(chapter);
    if dir.is_dir() {
        let page = images_in(&dir)?
            .into_iter()
            .filter(|p| visible(&file_name(p)))
            .min_by(|a, b| natural(&file_name(a), &file_name(b)))?;
        return std::fs::read(page).ok();
    }
    let archive = std::fs::read_dir(series)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| is_archive(p) && p.file_stem().is_some_and(|s| s == chapter))?;
    let meta = archive.metadata().ok()?;
    let cached = cache_path(&format!(
        "page:{}:{}:{:?}",
        archive.display(),
        meta.len(),
        meta.modified().ok()
    ));
    if let Some(bytes) = cached.as_ref().and_then(|p| std::fs::read(p).ok()) {
        return Some(bytes);
    }
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive).ok()?).ok()?;
    let name = zip
        .file_names()
        .flatten()
        .filter(|n| is_image(Path::new(&**n)) && visible(n))
        .min_by(|a, b| natural(a, b))?
        .into_owned();
    let mut bytes = Vec::new();
    // Capped so a broken or hostile archive can't fill the memory
    zip.by_name(&name)
        .ok()?
        .take(64 << 20)
        .read_to_end(&mut bytes)
        .ok()?;
    if let Some(target) = cached {
        let part = target.with_extension("part");
        let _ = std::fs::create_dir_all(target.parent()?)
            .and_then(|_| std::fs::write(&part, &bytes))
            .and_then(|_| std::fs::rename(&part, &target));
    }
    Some(bytes)
}

/// `cover.<ext>` in the series folder, else the earliest chapter's first page. Only reads the folder.
async fn load_local(series: PathBuf, chapter: Option<String>) -> Result<Picture, String> {
    let size = || images::fill((CARD_W * 2.) as u32, (CARD_H * 2.) as u32);
    for file in cover_files(&series) {
        if let Ok(bytes) = std::fs::read(file)
            && let Ok(picture) = images::decode_bytes(bytes, size()).await
        {
            return Ok(picture);
        }
    }
    let page = chapter
        .and_then(|c| first_page(&series, &c))
        .ok_or_else(|| format!("{}: no cover or page", series.display()))?;
    images::decode_bytes(page, size()).await
}

/// A downloaded series' folder, its earliest chapter and the key its own cover is cached under
#[derive(Clone)]
pub struct Folder {
    pub dir: PathBuf,
    pub chapter: Option<String>,
    pub key: String,
}

impl Folder {
    fn new(found: crate::downloads::Found) -> Self {
        let mut names = found.names;
        // Only the saved chapters have numbers
        let mut chapters: Vec<Value> = found.saved["chapters"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| names.remove(&chapter_name(c)))
            .cloned()
            .collect();
        chapters.extend(names.into_iter().map(|n| json!({ "name": n })));
        Folder {
            key: local_key(&found.dir),
            chapter: earliest_chapter(&chapters),
            dir: found.dir,
        }
    }
}

pub enum Fetch {
    Cover(Source),
    /// A user-chosen local cover image stored in `CUSTOM_DIR`.
    File(PathBuf),
    /// A series folder and its earliest chapter, for when the normal cover won't load
    Local(PathBuf, Option<String>),
    Icon(PathBuf),
    /// The local drawer's picked icon, falling back to the selected JAR's icon.
    LocalIcon {
        jar: PathBuf,
        picked: Option<PathBuf>,
    },
    /// A tracker's search-result thumbnail, sharing the Preview icon cache.
    Thumb,
}

async fn fetch(how: Fetch, cx: &mut gpui::AsyncApp, url: &str) -> Result<Picture, String> {
    match how {
        Fetch::Cover(source) => load_cover(&source, cx, url).await,
        Fetch::Local(series, chapter) => {
            cx.background_executor()
                .spawn(load_local(series, chapter))
                .await
        }
        Fetch::Thumb => {
            let url = url.to_string();
            cx.background_executor()
                .spawn(async move {
                    images::decode_bytes(fetch_preview_icon(&url)?, images::fill(88, 128)).await
                })
                .await
        }
        Fetch::Icon(dir) => {
            let url = url.to_string();
            cx.background_executor()
                .spawn(async move {
                    images::decode_bytes(
                        crate::icons::fetch_icon(&url, &dir)?,
                        images::fill_icon(88, 88),
                    )
                    .await
                })
                .await
        }
        Fetch::LocalIcon { jar, picked } => {
            cx.background_executor()
                .spawn(async move {
                    let Some(bytes) = crate::icons::local_icon_bytes(&jar, picked.as_deref())
                    else {
                        let empty: Picture = Arc::new(Vec::new());
                        return Ok(empty);
                    };
                    images::decode_bytes(bytes, images::fill_icon(88, 88)).await
                })
                .await
        }
        Fetch::File(path) => {
            let size = images::fill((CARD_W * 2.) as u32, (CARD_H * 2.) as u32);
            cx.background_executor()
                .spawn(async move {
                    let bytes =
                        std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                    images::decode_bytes(bytes, size).await
                })
                .await
        }
    }
}

const NEAR: f32 = 300.;

/// The most covers a page loads, leaving room for icons
const MOST: usize = images::BUDGET_BYTES / ((CARD_W * CARD_H * 16.) as usize) * 4 / 5;

/// Picks the cards near the window, as not all may fit
#[derive(Default)]
pub struct Near {
    found: Rc<RefCell<HashMap<(usize, usize), bool>>>,
    last: HashMap<(usize, usize), bool>,
    load: HashSet<(usize, usize)>,
    rows: Rc<RefCell<HashMap<usize, (f32, bool)>>>,
    last_rows: HashMap<usize, (f32, bool)>,
}

impl Near {
    pub fn start(&mut self) {
        self.last = self.found.take();
        self.last_rows = self.rows.take();
        // The ones on screen come first
        let mut cards: Vec<_> = self
            .last
            .iter()
            .map(|(card, seen)| (!seen, *card))
            .collect();
        cards.sort_unstable();
        self.load = cards.into_iter().take(MOST).map(|(_, card)| card).collect();
    }

    pub fn has(&self, card: (usize, usize)) -> bool {
        self.load.contains(&card)
    }

    pub fn away(&self, row: usize) -> Option<f32> {
        self.last_rows
            .get(&row)
            .filter(|(_, near)| !near)
            .map(|(h, _)| *h)
    }

    pub fn mark(&self, card: (usize, usize)) -> impl IntoElement + use<> {
        let (found, before) = (self.found.clone(), self.last.get(&card).copied());
        watch(move |bounds, screen| {
            if !bounds.intersects(&screen.dilate(u(NEAR))) {
                return false;
            }
            let seen = bounds.intersects(&screen);
            found.borrow_mut().insert(card, seen);
            before != Some(seen)
        })
    }

    pub fn mark_row(&self, row: usize) -> impl IntoElement + use<> {
        let (rows, before) = (
            self.rows.clone(),
            self.last_rows.get(&row).map(|(_, near)| *near),
        );
        watch(move |bounds, screen| {
            // Further out than the cards, so they're ready first
            let near = bounds.intersects(&screen.dilate(u(NEAR * 2.)));
            rows.borrow_mut()
                .insert(row, (f32::from(bounds.size.height) / crate::zoom(), near));
            near && before == Some(false)
        })
    }
}

fn watch(check: impl FnOnce(Bounds<Pixels>, Bounds<Pixels>) -> bool + 'static) -> impl IntoElement {
    gpui::canvas(
        move |bounds, window, _| {
            if check(
                bounds,
                Bounds {
                    origin: point(px(0.), px(0.)),
                    size: window.viewport_size(),
                },
            ) {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
#[test]
fn only_far_rows_are_left_out() {
    let mut near = Near::default();
    near.rows
        .borrow_mut()
        .extend([(0, (200., true)), (1, (210., false))]);
    near.start();
    assert_eq!(
        (near.away(0), near.away(1), near.away(2)),
        (None, Some(210.), None),
        "a new row is drawn once to measure it"
    );
}

#[cfg(test)]
#[test]
fn covers_settle_when_a_page_has_more_than_fit() {
    use crate::images::ImageCache;
    let pixel = || -> Picture {
        Arc::new(vec![Arc::new(RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::new(1, 1),
        )]))])
    };
    let fits = images::BUDGET_BYTES / (CARD_W * CARD_H * 16.) as usize;
    let loads = |near_rows: std::ops::Range<usize>, seen_rows: std::ops::Range<usize>| {
        let (mut cache, mut near) = (ImageCache::new(fits * 4), Near::default());
        let loads: Vec<usize> = (0..6)
            .map(|_| {
                near.start();
                let mut missing = vec![];
                for card in (0..61).flat_map(|r| (0..20).map(move |c| (r, c))) {
                    if near.has(card) && cache.get(&format!("{card:?}")).is_none() {
                        missing.push(card);
                    }
                    if near_rows.contains(&card.0) {
                        near.found
                            .borrow_mut()
                            .insert(card, seen_rows.contains(&card.0));
                    }
                }
                missing
                    .iter()
                    .for_each(|card| drop(cache.insert(format!("{card:?}"), pixel())));
                missing.len()
            })
            .collect();
        (
            loads,
            seen_rows.clone().all(|r| (0..20).all(|c| near.has((r, c)))),
        )
    };
    assert_eq!(
        loads(3..10, 4..9),
        (vec![0, 140, 0, 0, 0, 0], true),
        "only the rows near the window load, once"
    );
    assert_eq!(
        loads(3..14, 6..13),
        (vec![0, MOST, 0, 0, 0, 0], true),
        "the rows on screen come first"
    );
    assert_eq!(
        loads(0..61, 0..61),
        (vec![0, MOST, 0, 0, 0, 0], false),
        "a huge window stops short instead of flashing"
    );
    assert!(MOST < fits);
}

#[derive(Default)]
pub struct Covers {
    requested: HashSet<String>,
    failed: HashSet<String>,
    /// Not on disk while its extension isn't loaded. Tried again once there's a source to fetch from.
    missing: HashSet<String>,
    /// Kept until the disk changes
    folders: HashMap<(String, String, String), Option<Folder>>,
    disk_seen: u64,
}

impl Covers {
    pub fn folder(&mut self, source: &Source, title: &str) -> Option<Folder> {
        let disk = crate::downloads::disk_gen();
        if self.disk_seen != disk {
            self.disk_seen = disk;
            self.folders.clear();
        }
        self.folders
            .entry((source.id.clone(), source.lang.clone(), title.into()))
            .or_insert_with(|| crate::downloads::find(source, title).map(Folder::new))
            .clone()
    }

    /// Like `get_or_borrow`, but prefers the user's custom cover when present on disk.
    #[allow(clippy::too_many_arguments)]
    pub fn get_custom<V: 'static>(
        &mut self,
        cache: &Entity<ImageCache>,
        custom: Option<&str>,
        how: Option<Fetch>,
        url: Option<&str>,
        folder: impl FnOnce(&mut Covers) -> Option<Folder>,
        field: fn(&mut V) -> &mut Covers,
        cx: &mut Context<V>,
    ) -> Option<Arc<RenderImage>> {
        if let Some(name) = custom {
            let key = format!("custom:{name}");
            if let Some(path) = custom_path(name).filter(|p| p.is_file()) {
                let img = self.get(cache, Some(Fetch::File(path)), Some(&key), field, cx);
                if img.is_some() || !self.failed.contains(&key) {
                    return img;
                }
            }
        }
        self.get_or_borrow(cache, how, url, folder, field, cx)
    }

    /// Clears a failed-fetch entry so a future lookup can retry.
    pub fn forget(&mut self, url: &str) {
        self.failed.remove(url);
    }
    /// `get`, borrowing from a downloaded series' folder once the normal cover can't be loaded
    pub fn get_or_borrow<V: 'static>(
        &mut self,
        cache: &Entity<ImageCache>,
        how: Option<Fetch>,
        url: Option<&str>,
        folder: impl FnOnce(&mut Covers) -> Option<Folder>,
        field: fn(&mut V) -> &mut Covers,
        cx: &mut Context<V>,
    ) -> Option<Arc<RenderImage>> {
        let offline = how.is_none();
        let image = self.get(cache, how, url, field, cx);
        let gave_up =
            url.is_none_or(|u| self.failed.contains(u) || (offline && self.missing.contains(u)));
        if image.is_some() || !gave_up {
            return image;
        }
        let f = folder(self)?;
        self.get(
            cache,
            Some(Fetch::Local(f.dir, f.chapter)),
            Some(&f.key),
            field,
            cx,
        )
    }

    /// The cover if it's decoded, otherwise starts loading it and redraws when it's in.
    pub fn get<V: 'static>(
        &mut self,
        cache: &Entity<ImageCache>,
        how: Option<Fetch>,
        url: Option<&str>,
        field: fn(&mut V) -> &mut Covers,
        cx: &mut Context<V>,
    ) -> Option<Arc<RenderImage>> {
        self.get_lazy(cache, || how, url, field, cx)
    }

    /// Like `get`, but only builds `how` when a fetch is needed.
    pub(crate) fn get_lazy<V: 'static>(
        &mut self,
        cache: &Entity<ImageCache>,
        how: impl FnOnce() -> Option<Fetch>,
        url: Option<&str>,
        field: fn(&mut V) -> &mut Covers,
        cx: &mut Context<V>,
    ) -> Option<Arc<RenderImage>> {
        let url = url?;
        if let Some(picture) = cache.update(cx, |c, _| c.get(url)) {
            return picture.first().cloned();
        }
        if self.failed.contains(url) || self.requested.contains(url) {
            return None;
        }
        let how = how();
        let offline = how.is_none();
        if offline && self.missing.contains(url) {
            return None;
        }
        let key = url.to_string();
        self.requested.insert(key.clone());
        let (url, cache) = (key, cache.clone());
        cx.spawn(async move |this, cx| {
            let result = match how {
                Some(how) => fetch(how, cx, &url).await,
                // The extension is gone, so only a cover saved on disk can show.
                None => match cache_path(&url) {
                    Some(p) => {
                        cx.background_executor()
                            .spawn(async move {
                                images::decode_bytes(
                                    std::fs::read(&p).map_err(|e| e.to_string())?,
                                    images::fill((CARD_W * 2.) as u32, (CARD_H * 2.) as u32),
                                )
                                .await
                            })
                            .await
                    }
                    None => Err("no cached cover".into()),
                },
            };
            let _ = this.update(cx, |view, cx| {
                let covers = field(view);
                covers.requested.remove(&url);
                match result {
                    Ok(picture) => {
                        let evicted = cache.update(cx, |c, _| c.insert(url, picture));
                        drop_images(cx, None, evicted);
                    }
                    Err(_) if offline => {
                        covers.missing.insert(url);
                    }
                    Err(e) => {
                        eprintln!("cover: {e}");
                        covers.failed.insert(url);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        None
    }
}

/// Shows the title in display caps until the image loads. `badge` is the count in the corner.
pub fn cover(
    image: Option<Arc<RenderImage>>,
    title: &str,
    w: f32,
    h: f32,
    badge: usize,
) -> AnyElement {
    cover_with_downloads(image, title, w, h, badge, 0)
}

pub fn download_icon(color: u32) -> gpui::Svg {
    gpui::svg()
        .path("icons/downloaded.svg")
        .flex_none()
        .size(u(12.))
        .text_color(rgb(color))
}

fn pill() -> gpui::Div {
    div()
        .min_w(u(24.))
        .h(u(24.))
        .px(u(7.))
        .rounded(u(12.))
        .bg(rgb(crate::theme::SHADE))
        .flex()
        .items_center()
        .justify_center()
        .gap(u(4.))
        .font_family(crate::fonts::mono())
        .text_size(u(12.))
        .text_color(rgb(crate::theme::ON_SHADE))
}

/// A cover that also counts downloaded chapters, left of the badge.
pub fn cover_with_downloads(
    image: Option<Arc<RenderImage>>,
    title: &str,
    w: f32,
    h: f32,
    badge: usize,
    downloads: usize,
) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .w(u(w))
        .h(u(h))
        .rounded(u(4.))
        .overflow_hidden()
        .bg(rgb(SURFACE))
        .map(|d| match image {
            Some(image) => d.child(img(image).size_full().object_fit(ObjectFit::Cover)),
            None => d.flex().items_end().p_3().child(
                div()
                    .font_family(crate::fonts::display())
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_size(u((w / 8.).clamp(14., 26.)))
                    .line_height(relative(1.))
                    .text_color(rgb(TEXT))
                    .line_clamp(4)
                    .child(SharedString::from(title.to_uppercase())),
            ),
        })
        .when(badge > 0 || downloads > 0, |d| {
            d.child(
                div()
                    .absolute()
                    .top(u(8.))
                    .right(u(8.))
                    // Stop short of the READING tag, and wrap if both don't fit
                    .when(downloads > 0, |d| d.left(u(72.)).flex_wrap().justify_end())
                    .flex()
                    .gap(u(4.))
                    .children((downloads > 0).then(|| {
                        pill()
                            .child(download_icon(TEXT))
                            .child(downloads.to_string())
                    }))
                    .children((badge > 0).then(|| pill().child(badge.to_string()))),
            )
        })
        .into_any_element()
}

#[cfg(test)]
#[test]
fn a_series_folder_stands_in_for_its_cover() {
    let ch = |name: &str| json!({ "name": name });
    assert_eq!(
        earliest_chapter(&[ch("Chapter 10"), ch("Extra"), ch("Chapter 2")]).as_deref(),
        Some("Chapter 2")
    );
    assert_eq!(
        earliest_chapter(&[ch("Vol 10"), ch("Vol 2")]).as_deref(),
        Some("Vol 2")
    );

    let root = std::env::temp_dir().join(format!("nano-cover-test-{}", std::process::id()));
    let pages = root.join("Chapter 1");
    std::fs::create_dir_all(&pages).unwrap();
    for name in ["10.jpg", "2.jpg", "._1.jpg", "ComicInfo.xml"] {
        std::fs::write(pages.join(name), name).unwrap();
    }
    assert_eq!(first_page(&root, "Chapter 1").unwrap(), b"2.jpg");

    let mut zip = zip::ZipWriter::new(std::fs::File::create(root.join("Chapter 2.CBZ")).unwrap());
    for name in ["__MACOSX/0.jpg", "p10.png", "p9.png", ".hidden.png"] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut zip, name.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    assert_eq!(first_page(&root, "Chapter 2").unwrap(), b"p9.png");

    let folder = |saved: Value| {
        Folder::new(crate::downloads::Found {
            dir: root.clone(),
            source_dir: "Local (ALL)".into(),
            title: "Mine".into(),
            names: ["Chapter 1", "Chapter 2"].map(String::from).into(),
            saved,
        })
    };
    let chapter = |saved| folder(saved).chapter;
    assert_eq!(chapter(Value::Null).as_deref(), Some("Chapter 1"));
    let saved = json!({ "chapters": [
        { "name": "Chapter 2", "chapterNumber": 0.5 },
        { "name": "Deleted", "chapterNumber": 0.1 },
    ] });
    assert_eq!(chapter(saved).as_deref(), Some("Chapter 2"));

    let before = local_key(&root);
    assert!(cover_files(&root).is_empty());
    std::fs::write(root.join("Cover.JPG"), b"art").unwrap();
    assert_eq!(cover_files(&root), [root.join("Cover.JPG")]);
    assert_ne!(local_key(&root), before);
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(test)]
#[test]
fn custom_cover_names_are_plain_files_and_copies_validate() {
    for good in ["a.png", "abc-123.webp"] {
        assert!(valid_name(good), "{good}");
    }
    for bad in ["", ".", "..", "a/b", "a\\b", "a\0b", "../x"] {
        assert!(!valid_name(bad), "{bad:?}");
    }
    let root = std::env::temp_dir().join(format!("nano-custom-cover-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let covers = root.join("custom_covers");
    let source = root.join("red.avif");
    let avif = include_bytes!("../testdata/red.avif");
    std::fs::write(&source, avif).unwrap();
    let saved = save_custom_in(&covers, &source, "one").unwrap();
    assert!(saved.ends_with(".avif"), "{saved}");
    let copy = copy_custom_in(&covers, &saved, "two").unwrap();
    assert_ne!(saved, copy);
    assert_eq!(std::fs::read(covers.join(&copy)).unwrap(), avif);

    let bad = root.join("bad.png");
    std::fs::write(&bad, b"not an image").unwrap();
    assert!(save_custom_in(&covers, &bad, "bad").is_err());
    assert!(copy_custom_in(&covers, "../outside", "bad").is_err());

    let referenced = HashSet::from([saved.clone()]);
    prune_custom_covers_in(&covers, &referenced);
    assert!(covers.join(&saved).is_file());
    assert!(!covers.join(&copy).exists());
    prune_custom_covers_in(&covers, &HashSet::new());
    assert!(!covers.join(&saved).exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(test)]
mod preview_icon_cache_tests {
    use super::*;
    use crate::icons::tests::{png, png_with, temp};
    use std::io::{Read, Write};
    use std::time::{Duration, UNIX_EPOCH};

    fn serve(bodies: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<()>) {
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

    fn expire(path: &Path) {
        let old = UNIX_EPOCH + Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    #[test]
    fn preview_icons_are_cached_and_refreshed_after_a_week() {
        let root = temp("preview-cache");
        let cache = root.join("icon-cache");
        let first = png_with([1, 2, 3, 255]);
        let second = png_with([4, 5, 6, 255]);
        let (base, server) = serve(vec![first.clone(), second.clone()]);
        let url = format!("{base}?size=large");

        let miss = fetch_icon_url_in(Some(&cache), &url).unwrap();
        assert_eq!(miss, first, "a cache miss downloads the icon");
        let file = icon_cache_file(&cache, &url);
        let expected_name = format!(
            "{:x}.img",
            <sha2::Sha256 as sha2::Digest>::digest(url.as_bytes())
        );
        assert_eq!(
            file.file_name().unwrap(),
            expected_name.as_str(),
            "saved as <sha256>.img under the full URL hash"
        );
        assert_eq!(std::fs::read(&file).unwrap(), first);

        let hit = fetch_icon_url_in(Some(&cache), &url).unwrap();
        assert_eq!(hit, first, "a fresh file skips the second network response");

        expire(&file);
        let refreshed = fetch_icon_url_in(Some(&cache), &url).unwrap();
        assert_eq!(refreshed, second, "an expired file is refreshed");
        assert_eq!(
            std::fs::read(&file).unwrap(),
            second,
            "the cache is replaced"
        );
        server.join().unwrap();

        let offline = fetch_icon_url_in(Some(&cache), &url).unwrap();
        assert_eq!(offline, second, "a fresh file is reused offline");

        expire(&file);
        let stale = fetch_icon_url_in(Some(&cache), &url).unwrap();
        assert_eq!(
            stale, second,
            "a failed refresh falls back to the stale file"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            second,
            "the stale file stays"
        );

        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let uncached = format!("http://{}/none.png", closed.local_addr().unwrap());
        drop(closed);
        assert!(
            fetch_icon_url_in(Some(&cache), &uncached).is_err(),
            "no cached file and no network fails to the placeholder"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn clearing_preview_icons_keeps_installed_icons() {
        let root = temp("icon-cache-clear");
        let cache = root.join("icon-cache");
        std::fs::create_dir_all(&cache).unwrap();
        let url = "https://i.example/icon.png";
        let cached = icon_cache_file(&cache, url);
        std::fs::write(&cached, png()).unwrap();

        let pointer = crate::icons::store_icon(&root, &png()).unwrap();
        let ext = root.join("extensions");
        std::fs::create_dir_all(&ext).unwrap();
        let jar = ext.join("my.ext-1.0.jar");
        std::fs::write(&jar, b"jar").unwrap();
        std::fs::write(jar.with_extension("icon"), &pointer).unwrap();

        clear_icon_cache_in(&cache);

        assert!(
            !cache.exists(),
            "only the preview cache directory is removed"
        );
        assert!(root.join(&pointer).is_file(), "the Managed icon stays");
        assert_eq!(
            crate::icons::icon_for(&jar, &root).as_deref(),
            Some(pointer.as_str()),
            "the Icon sidecar and its Managed icon still resolve"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
