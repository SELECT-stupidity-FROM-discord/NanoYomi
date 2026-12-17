//! Light novel library, history and updates.

use crate::store::{Stats, now_ms};
use gpui::Context;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod db;

mod arc_vec {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer, T: Serialize>(v: &Arc<Vec<T>>, s: S) -> Result<S::Ok, S::Error> {
        v.as_slice().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Arc<Vec<T>>, D::Error> {
        Vec::<T>::deserialize(d).map(Arc::new)
    }
}

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
pub struct Chapter {
    pub name: String,
    pub path: String,
    /// As the plugin wrote it, so it stays whatever format the site uses.
    pub release: String,
    pub number: Option<f64>,
    /// Which page of the chapter list it came from, for plugins that page them.
    pub page: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Progress {
    pub chapter: String,
    pub name: String,
    /// How far down the chapter you got, from 0 to 1.
    pub scroll: f32,
    pub at: i64,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Novel {
    pub source: String,
    pub source_name: String,
    pub path: String,
    pub name: String,
    pub cover: String,
    pub summary: String,
    pub author: String,
    pub status: String,
    pub genres: String,
    pub in_library: bool,
    pub added_at: i64,
    #[serde(with = "arc_vec")]
    pub chapters: Arc<Vec<Chapter>>,
    /// Read or unread marks, by chapter path.
    pub marks: BTreeMap<String, bool>,
    /// Old read set, moved into `marks` on load.
    #[serde(default, skip_serializing)]
    pub(crate) read: BTreeSet<String>,
    /// Bookmarked chapters, by path.
    pub bookmarks: BTreeSet<String>,
    /// Per-chapter scroll progress (0 to 1), by path.
    pub chapter_progress: BTreeMap<String, f32>,
    pub progress: Option<Progress>,
    /// Timestamp of the last explicit history clear.
    pub history_cleared_at: i64,
}

impl Novel {
    /// Upgrades old read data.
    pub fn migrate_read_marks(&mut self) {
        if !self.read.is_empty() {
            for path in std::mem::take(&mut self.read) {
                self.marks.entry(path).or_insert(true);
            }
        }
        if self.chapter_progress.is_empty()
            && let Some(p) = &self.progress
            && p.scroll > 0.
            && !self.marks.contains_key(&p.chapter)
        {
            self.chapter_progress.insert(p.chapter.clone(), p.scroll.clamp(0., 1.));
        }
    }

    pub fn is_read(&self, chapter_path: &str) -> bool {
        self.marks.get(chapter_path) == Some(&true)
    }

    /// Read flags, oldest first.
    pub fn read_flags(&self) -> Vec<bool> {
        self.chapters.iter().map(|c| self.marks.get(&c.path) == Some(&true)).collect()
    }

    /// Matches manga's `Series::stats_of`.
    pub fn stats(&self) -> Stats {
        let mark = |c: &Chapter| self.marks.get(&c.path).copied();
        let latest_read = self.chapters.iter().rposition(|c| mark(c) == Some(true));
        let (mut read_count, mut unread) = (0usize, 0usize);
        for (i, c) in self.chapters.iter().enumerate() {
            match mark(c) {
                Some(true) => read_count += 1,
                Some(false) => unread += 1,
                None => unread += latest_read.is_some_and(|r| i > r) as usize,
            }
        }
        let caught_up = (self.progress.is_some() || !self.marks.is_empty()) && !self.chapters.is_empty() && read_count == self.chapters.len();
        let read_fraction = self.progress.as_ref().filter(|_| !self.chapters.is_empty()).map(|p| {
            let partial = match self.chapters.iter().position(|c| c.path == p.chapter) {
                Some(i) if mark(&self.chapters[i]) != Some(true) => p.scroll.clamp(0., 1.),
                _ => 0.,
            };
            ((read_count as f32 + partial) / self.chapters.len() as f32).min(1.)
        });
        Stats { unread, not_read: self.chapters.len() - read_count, caught_up, read_fraction }
    }

    pub fn unread(&self) -> usize {
        self.stats().unread
    }

    /// Marking also drops the saved scroll.
    pub fn mark(&mut self, paths: &[String], read: bool) {
        for path in paths {
            self.marks.insert(path.clone(), read);
            self.chapter_progress.remove(path);
        }
    }

    pub fn toggle_bookmark(&mut self, path: &str) {
        if !self.bookmarks.remove(path) {
            self.bookmarks.insert(path.into());
        }
    }

    pub fn set_progress(&mut self, mut p: Progress) {
        p.scroll = p.scroll.clamp(0., 1.);
        self.chapter_progress.insert(p.chapter.clone(), p.scroll);
        self.progress = Some(p);
    }

    pub fn clear_progress(&mut self) {
        self.progress = None;
        self.chapter_progress.clear();
    }

    pub fn resume_scroll(&self, chapter_path: &str) -> f32 {
        if self.is_read(chapter_path) {
            return 0.;
        }
        self.chapter_progress.get(chapter_path).copied().filter(|&s| s > 0. && s < 0.95).unwrap_or(0.)
    }

    /// Where Continue reading lands, or `None`.
    pub fn resume_at(&self) -> Option<(usize, f32)> {
        if self.chapters.is_empty() {
            return None;
        }
        let Some(p) = &self.progress else {
            let i = self.chapters.iter().position(|c| !self.is_read(&c.path)).unwrap_or(0);
            return Some((i, self.resume_scroll(&self.chapters[i].path)));
        };
        let at = self.chapters.iter().position(|c| c.path == p.chapter)?;
        if !self.is_read(&p.chapter) {
            return Some((at, self.resume_scroll(&p.chapter)));
        }
        self.chapters[at + 1..]
            .iter()
            .enumerate()
            .find(|(_, c)| !self.is_read(&c.path))
            .map(|(offset, c)| (at + 1 + offset, self.resume_scroll(&c.path)))
    }

    /// The chapter the novel page's button opens.
    pub fn resume_index(&self) -> usize {
        self.resume_at()
            .map(|(i, _)| i)
            .or_else(|| self.chapters.iter().position(|c| !self.is_read(&c.path)))
            .unwrap_or(0)
    }

    pub fn last_active(&self) -> i64 {
        self.progress.as_ref().map_or(self.added_at, |p| p.at.max(self.added_at))
    }

    /// Whether it's worth saving.
    pub(crate) fn kept(&self) -> bool {
        self.in_library || self.progress.is_some() || !self.marks.is_empty() || !self.bookmarks.is_empty()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Update {
    pub source: String,
    pub path: String,
    pub novel: String,
    pub chapter: String,
    pub chapter_path: String,
    pub at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Prefs {
    pub font_size: f32,
    pub line_height: f32,
    pub width: f32,
    pub oldest_first: bool,
    pub repos: Vec<String>,
    /// Source ids in the order the sidebar shows them.
    pub source_order: Vec<String>,
    /// Pinned source ids.
    pub pinned: Vec<String>,
}

impl Prefs {
    pub fn toggle_pin(&mut self, id: &str) {
        match self.pinned.iter().position(|p| p == id) {
            Some(i) => _ = self.pinned.remove(i),
            None => self.pinned.push(id.into()),
        }
    }
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            font_size: 19.,
            line_height: 1.7,
            width: 720.,
            oldest_first: false,
            repos: vec![super::plugins::DEFAULT_REPO.into()],
            source_order: vec![],
            pinned: vec![],
        }
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub(crate) struct Data {
    pub(crate) novels: Vec<Novel>,
    pub(crate) updates: Vec<Update>,
    pub(crate) prefs: Prefs,
}

#[derive(Clone)]
pub enum HistoryEntry {
    Kept {
        source: String,
        path: String,
        progress: Progress,
        chapter_progress: BTreeMap<String, f32>,
        prev_cleared_at: i64,
    },
    Dropped(Novel),
}

const MAX_UPDATES: usize = 300;
const UNDO_FOR: Duration = Duration::from_secs(8);

pub struct LnStore {
    db: Arc<Mutex<db::Db>>,
    data: Data,
    saving: bool,
    dirty: bool,
    library_undo: Vec<Novel>,
    library_undo_at: Instant,
    history_undo: Vec<HistoryEntry>,
    history_undo_gen: u64,
}

impl LnStore {
    fn rebuild_from(src: &Path, db_path: &Path, db: &mut db::Db, set_aside: bool) -> Option<Data> {
        let mut data = std::fs::read(src).ok().and_then(|b| {
            serde_json::from_slice::<Data>(&b)
                .map_err(|e| eprintln!("{}: {e}", src.display()))
                .ok()
        })?;
        for n in &mut data.novels {
            n.migrate_read_marks();
        }
        data.novels.retain(Novel::kept);
        let staging = db_path.with_extension("db.new");
        let _ = std::fs::remove_file(&staging);
        let built = {
            let mut tmp = db::Db::new(staging.clone());
            tmp.save(data.clone())
        };
        if let Err(e) = built {
            eprintln!("{}: {e}", staging.display());
            return Some(data);
        }
        if std::fs::rename(&staging, db_path).is_err() {
            return Some(data);
        }
        match db.load() {
            Ok(Some(stored)) => {
                if set_aside {
                    let _ = std::fs::rename(src, src.with_extension("json.pre-sqlite"));
                }
                Some(stored)
            }
            _ => Some(data),
        }
    }

    fn restore_backup(db_path: &Path, db: &mut db::Db) -> Option<Data> {
        let backup = db_path.with_extension("db.bak");
        std::fs::copy(&backup, db_path).ok()?;
        *db = db::Db::new(db_path.to_path_buf());
        match db.load() {
            Ok(Some(data)) => {
                eprintln!("{} restored from {}", db_path.display(), backup.display());
                Some(data)
            }
            _ => {
                *db = db::Db::new(db_path.to_path_buf());
                let _ = std::fs::remove_file(db_path);
                None
            }
        }
    }

    fn recover(path: &Path, db_path: &Path, db: &mut db::Db) -> Data {
        Self::rebuild_from(path, db_path, db, true)
            .or_else(|| Self::restore_backup(db_path, db))
            .or_else(|| Self::rebuild_from(&path.with_extension("json.pre-sqlite"), db_path, db, false))
            .unwrap_or_default()
    }

    fn set_aside(db_path: &Path) {
        for (from, to) in [("db", "db.broken"), ("db-wal", "db.broken-wal"), ("db-shm", "db.broken-shm")] {
            let to = db_path.with_extension(to);
            let _ = std::fs::remove_file(&to);
            let _ = std::fs::rename(db_path.with_extension(from), to);
        }
    }

    fn keep_a_backup(db_path: &Path) {
        let (from, to) = (db_path.to_path_buf(), db_path.with_extension("db.bak"));
        let run = move || {
            if let Err(e) = db::backup(&from, &to) {
                eprintln!("backup {}: {e}", to.display());
            }
        };
        if cfg!(test) {
            run();
        } else {
            std::thread::spawn(run);
        }
    }

    pub fn load(path: PathBuf) -> Self {
        let db_path = path.with_extension("db");
        let mut db = db::Db::new(db_path.clone());
        let mut data: Data = match db.load() {
            Ok(Some(data)) => data,
            Ok(None) => Self::recover(&path, &db_path, &mut db),
            Err(e) => {
                eprintln!("{}: {e}", db_path.display());
                db = db::Db::new(db_path.clone());
                Self::set_aside(&db_path);
                Self::recover(&path, &db_path, &mut db)
            }
        };
        if db_path.exists() {
            Self::keep_a_backup(&db_path);
        }
        for n in &mut data.novels {
            n.migrate_read_marks();
        }
        data.novels.retain(Novel::kept);
        if data.prefs.repos.is_empty() {
            data.prefs.repos = Prefs::default().repos;
        }
        LnStore {
            db: Arc::new(Mutex::new(db)),
            data,
            saving: false,
            dirty: false,
            library_undo: vec![],
            library_undo_at: Instant::now(),
            history_undo: vec![],
            history_undo_gen: 0,
        }
    }

    pub fn prefs(&self) -> &Prefs {
        &self.data.prefs
    }

    pub fn edit_prefs(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Prefs)) {
        f(&mut self.data.prefs);
        self.save_soon(cx);
        cx.notify();
    }

    pub fn get(&self, source: &str, path: &str) -> Option<&Novel> {
        self.data.novels.iter().find(|n| n.source == source && n.path == path)
    }

    pub fn library(&self) -> Vec<&Novel> {
        let mut list: Vec<&Novel> = self.data.novels.iter().filter(|n| n.in_library).collect();
        list.sort_by_key(|n| std::cmp::Reverse(n.last_active()));
        list
    }

    pub fn history(&self) -> Vec<&Novel> {
        let mut list: Vec<&Novel> = self.data.novels.iter().filter(|n| n.progress.is_some()).collect();
        list.sort_by_key(|n| std::cmp::Reverse(n.progress.as_ref().map_or(0, |p| p.at)));
        list
    }

    pub fn updates(&self) -> &[Update] {
        &self.data.updates
    }

    /// Updates details and keeps your reading state.
    pub fn remember(&mut self, mut novel: Novel, cx: &mut Context<Self>) {
        match self.data.novels.iter_mut().find(|n| n.source == novel.source && n.path == novel.path) {
            Some(old) => {
                novel.in_library = old.in_library;
                novel.added_at = old.added_at;
                novel.marks = std::mem::take(&mut old.marks);
                novel.bookmarks = std::mem::take(&mut old.bookmarks);
                novel.chapter_progress = std::mem::take(&mut old.chapter_progress);
                novel.progress = old.progress.take();
                novel.history_cleared_at = old.history_cleared_at;
                if novel.chapters.is_empty() {
                    novel.chapters = std::mem::take(&mut old.chapters);
                }
                *old = novel;
            }
            None => self.data.novels.push(novel),
        }
        self.save_soon(cx);
        cx.notify();
    }

    /// Changes a stored novel. Nothing happens for one that isn't stored.
    pub fn edit(&mut self, source: &str, path: &str, cx: &mut Context<Self>, f: impl FnOnce(&mut Novel)) {
        if let Some(n) = self.data.novels.iter_mut().find(|n| n.source == source && n.path == path) {
            let before_progress = n.progress.clone();
            f(n);
            if n.progress.is_some() && n.progress != before_progress {
                self.history_undo.clear();
            }
            self.data.novels.retain(Novel::kept);
            self.save_soon(cx);
            cx.notify();
        }
    }

    pub fn set_in_library(&mut self, source: &str, path: &str, on: bool, cx: &mut Context<Self>) {
        if !on {
            return self.remove_from_library(source, path, cx);
        }
        self.edit(source, path, cx, |n| {
            n.in_library = true;
            n.added_at = now_ms();
        });
    }

    pub fn library_undo(&self) -> &[Novel] {
        &self.library_undo
    }

    pub fn remove_from_library(&mut self, source: &str, path: &str, cx: &mut Context<Self>) {
        let now = now_ms();
        let removed = self.data.novels.iter_mut().find(|n| n.source == source && n.path == path && n.in_library).map(|n| {
            let old = n.clone();
            n.in_library = false;
            n.added_at = now;
            old
        });
        let Some(old) = removed else { return };
        self.data.novels.retain(Novel::kept);
        self.library_undo.push(old);
        let stamp = Instant::now();
        self.library_undo_at = stamp;
        self.save_soon(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_FOR).await;
            let _ = this.update(cx, |s, cx| {
                if s.library_undo_at == stamp {
                    s.dismiss_library_undo(cx);
                }
            });
        })
        .detach();
    }

    pub fn undo_library_removal(&mut self, cx: &mut Context<Self>) {
        let removed = std::mem::take(&mut self.library_undo);
        if removed.is_empty() {
            return;
        }
        restore_removed(&mut self.data.novels, removed);
        self.save_soon(cx);
        cx.notify();
    }

    pub fn dismiss_library_undo(&mut self, cx: &mut Context<Self>) {
        if !self.library_undo.is_empty() {
            self.library_undo.clear();
            cx.notify();
        }
    }

    pub fn history_undo(&self) -> &[HistoryEntry] {
        &self.history_undo
    }

    pub fn remove_from_history(&mut self, source: &str, path: &str, cx: &mut Context<Self>) {
        let at = now_ms();
        if let Some(entry) = clear_progress_for(&mut self.data.novels, source, path, at) {
            self.data.novels.retain(Novel::kept);
            self.history_undo.push(entry);
            self.save_soon(cx);
            cx.notify();
            self.schedule_history_undo_dismiss(cx);
        }
    }

    pub fn clear_history(&mut self, cx: &mut Context<Self>) {
        let at = now_ms();
        let cleared = clear_all_progress(&mut self.data.novels, at);
        if !cleared.is_empty() {
            self.data.novels.retain(Novel::kept);
            self.history_undo.extend(cleared);
            self.save_soon(cx);
            cx.notify();
            self.schedule_history_undo_dismiss(cx);
        }
    }

    pub fn undo_history(&mut self, cx: &mut Context<Self>) {
        if self.history_undo.is_empty() {
            return;
        }
        let saved = std::mem::take(&mut self.history_undo);
        restore_progress_entries(&mut self.data.novels, saved);
        self.save_soon(cx);
        cx.notify();
    }

    pub fn dismiss_history_undo(&mut self, cx: &mut Context<Self>) {
        if !self.history_undo.is_empty() {
            self.history_undo.clear();
            cx.notify();
        }
    }

    fn schedule_history_undo_dismiss(&mut self, cx: &mut Context<Self>) {
        self.history_undo_gen = self.history_undo_gen.wrapping_add(1);
        let stamp = self.history_undo_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_FOR).await;
            let _ = this.update(cx, |s, cx| {
                if s.history_undo_gen == stamp {
                    s.dismiss_history_undo(cx);
                }
            });
        })
        .detach();
    }

    /// Notes chapters the library hasn't seen. Returns how many were new.
    pub fn found_chapters(&mut self, source: &str, path: &str, chapters: Vec<Chapter>, cx: &mut Context<Self>) -> usize {
        let Some(n) = self.data.novels.iter_mut().find(|n| n.source == source && n.path == path) else { return 0 };
        let known: BTreeSet<&str> = n.chapters.iter().map(|c| c.path.as_str()).collect();
        let fresh: Vec<Chapter> = chapters.iter().filter(|c| !known.contains(c.path.as_str())).cloned().collect();
        // The first check only learns the list.
        let first = n.chapters.is_empty();
        if *n.chapters != chapters {
            n.chapters = Arc::new(chapters);
        }
        if !first && n.in_library {
            let (novel, source, path) = (n.name.clone(), n.source.clone(), n.path.clone());
            for c in &fresh {
                self.data.updates.insert(
                    0,
                    Update { source: source.clone(), path: path.clone(), novel: novel.clone(), chapter: c.name.clone(), chapter_path: c.path.clone(), at: now_ms() },
                );
            }
            self.data.updates.truncate(MAX_UPDATES);
        }
        self.save_soon(cx);
        cx.notify();
        if first { 0 } else { fresh.len() }
    }

    pub fn clear_updates(&mut self, cx: &mut Context<Self>) {
        self.data.updates.clear();
        self.save_soon(cx);
        cx.notify();
    }

    /// Batches writes off the main thread.
    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        if self.saving {
            return;
        }
        self.saving = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            loop {
                let Ok((db, data)) = this.update(cx, |s, _| {
                    s.dirty = false;
                    (s.db.clone(), s.data.clone())
                }) else {
                    return;
                };
                cx.background_executor()
                    .spawn(async move {
                        if let Err(e) = db.lock().unwrap().save(data) {
                            eprintln!("couldn't save ln library: {e}");
                        }
                    })
                    .await;
                let again = this.update(cx, |s, _| {
                    if !s.dirty {
                        s.saving = false;
                    }
                    s.dirty
                });
                if !matches!(again, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }
}

pub(crate) fn clear_progress_for(novels: &mut [Novel], source: &str, path: &str, at: i64) -> Option<HistoryEntry> {
    let n = novels.iter_mut().find(|n| n.source == source && n.path == path)?;
    let progress = n.progress.clone()?;
    let snapshot = n.clone();
    let prev_cleared_at = n.history_cleared_at;
    let chapter_progress = n.chapter_progress.clone();
    n.clear_progress();
    n.history_cleared_at = n.history_cleared_at.max(at);
    Some(if n.kept() {
        HistoryEntry::Kept { source: n.source.clone(), path: n.path.clone(), progress, chapter_progress, prev_cleared_at }
    } else {
        HistoryEntry::Dropped(snapshot)
    })
}

pub(crate) fn clear_all_progress(novels: &mut [Novel], at: i64) -> Vec<HistoryEntry> {
    novels
        .iter_mut()
        .filter_map(|n| {
            let progress = n.progress.clone()?;
            let snapshot = n.clone();
            let prev_cleared_at = n.history_cleared_at;
            let chapter_progress = n.chapter_progress.clone();
            n.clear_progress();
            n.history_cleared_at = n.history_cleared_at.max(at);
            Some(if n.kept() {
                HistoryEntry::Kept { source: n.source.clone(), path: n.path.clone(), progress, chapter_progress, prev_cleared_at }
            } else {
                HistoryEntry::Dropped(snapshot)
            })
        })
        .collect()
}

pub(crate) fn restore_progress_entries(novels: &mut Vec<Novel>, saved: Vec<HistoryEntry>) {
    for entry in saved {
        match entry {
            HistoryEntry::Kept { source, path, progress, chapter_progress, prev_cleared_at } => {
                if let Some(n) = novels.iter_mut().find(|n| n.source == source && n.path == path)
                    && n.progress.as_ref().is_none_or(|p| progress.at > p.at)
                {
                    n.progress = Some(progress);
                    for (ch, sc) in chapter_progress {
                        n.chapter_progress.entry(ch).or_insert(sc);
                    }
                    n.history_cleared_at = prev_cleared_at;
                }
            }
            HistoryEntry::Dropped(old) => {
                match novels.iter_mut().find(|n| n.source == old.source && n.path == old.path) {
                    Some(n) => {
                        if let Some(p) = old.progress
                            && n.progress.as_ref().is_none_or(|cur| p.at > cur.at)
                        {
                            n.progress = Some(p);
                            for (ch, sc) in old.chapter_progress {
                                n.chapter_progress.entry(ch).or_insert(sc);
                            }
                            n.history_cleared_at = old.history_cleared_at;
                        }
                    }
                    None => novels.push(old),
                }
            }
        }
    }
}

pub(crate) fn restore_removed(novels: &mut Vec<Novel>, removed: Vec<Novel>) {
    for old in removed {
        match novels.iter_mut().find(|n| n.source == old.source && n.path == old.path) {
            Some(n) => {
                n.in_library = true;
                n.added_at = old.added_at;
            }
            None => novels.push(old),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(p: &str) -> Chapter {
        Chapter { name: p.into(), path: p.into(), ..Default::default() }
    }

    fn novel(chapters: &[&str]) -> Novel {
        Novel { source: "s".into(), path: "/n".into(), name: "N".into(), chapters: Arc::new(chapters.iter().map(|c| ch(c)).collect()), ..Default::default() }
    }

    fn test_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nano-ln-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn unread_counts_chapters_newer_than_the_latest_read() {
        let mut n = novel(&["c1", "c2", "c3", "c4"]);
        assert_eq!(n.unread(), 0, "unstarted novel has no backlog");

        n.mark(&["c2".into()], true);
        assert_eq!(n.unread(), 2, "c3 and c4 are newer than c2");

        n.mark(&["c1".into()], false);
        assert_eq!(n.unread(), 3, "explicit unread mark on c1 also counts");

        n.mark(&["c1".into(), "c3".into(), "c4".into()], true);
        assert_eq!(n.unread(), 0);
        assert!(n.stats().caught_up);
    }

    #[test]
    fn stats_match_reading_progress_calculation() {
        let mut n = novel(&["c1", "c2", "c3", "c4"]);
        assert_eq!(n.stats().read_fraction, None);
        n.mark(&["c1".into()], true);
        n.set_progress(Progress { chapter: "c2".into(), name: "c2".into(), scroll: 0.5, at: 10 });
        let st = n.stats();
        assert_eq!(st.unread, 3);
        assert!(!st.caught_up);
        assert!((st.read_fraction.unwrap() - 0.375).abs() < 1e-5, "1.5 / 4 = 0.375");
    }

    #[test]
    fn chapters_are_marked_independently_and_clear_chapter_progress() {
        let mut n = novel(&["c1", "c2", "c3"]);
        n.set_progress(Progress { chapter: "c2".into(), name: "c2".into(), scroll: 0.6, at: 5 });
        assert_eq!(n.resume_scroll("c2"), 0.6);
        n.mark(&["c2".into()], true);
        assert!(n.is_read("c2"));
        assert!(!n.is_read("c1"));
        assert_eq!(n.resume_scroll("c2"), 0.);
        assert!(!n.chapter_progress.contains_key("c2"));
    }

    #[test]
    fn continue_reading_never_falls_back_to_an_older_chapter() {
        let mut n = novel(&["c1", "c2", "c3"]);
        n.set_progress(Progress { chapter: "c2".into(), name: "c2".into(), scroll: 0.4, at: 1 });
        assert_eq!(n.resume_at(), Some((1, 0.4)));

        // Finished c2 -> opens next unread c3
        n.mark(&["c2".into()], true);
        assert_eq!(n.resume_at(), Some((2, 0.)));

        // Caught up, so nothing to resume
        n.mark(&["c3".into()], true);
        assert_eq!(n.resume_at(), None);
    }

    #[test]
    fn clear_and_undo_history() {
        let mut n = novel(&["c1", "c2"]);
        n.in_library = true;
        n.set_progress(Progress { chapter: "c1".into(), name: "c1".into(), scroll: 0.3, at: 100 });
        let mut list = vec![n];
        let entry = clear_progress_for(&mut list, "s", "/n", 200).unwrap();
        assert!(list[0].progress.is_none());
        assert!(list[0].chapter_progress.is_empty());
        assert_eq!(list[0].history_cleared_at, 200);
        restore_progress_entries(&mut list, vec![entry]);
        assert_eq!(list[0].progress.as_ref().unwrap().chapter, "c1");
        assert_eq!(list[0].chapter_progress.get("c1"), Some(&0.3));
        assert_eq!(list[0].history_cleared_at, 0);
    }

    #[test]
    fn undoing_a_library_removal_brings_the_novel_back() {
        let mut old = novel(&["c1"]);
        old.in_library = true;
        old.added_at = 42;
        let mut kept = vec![old.clone()];
        kept[0].in_library = false;
        restore_removed(&mut kept, vec![old.clone()]);
        assert!(kept.len() == 1 && kept[0].in_library && kept[0].added_at == 42);
        let mut dropped = vec![];
        restore_removed(&mut dropped, vec![old]);
        assert!(dropped.len() == 1 && dropped[0].in_library);
    }

    #[test]
    fn the_old_json_library_moves_into_sqlite_once() {
        let d = test_dir("migrate");
        let json = d.join("library.json");
        let old = serde_json::json!({
            "novels": [{
                "source": "rr",
                "source_name": "Royal Road",
                "path": "/n1",
                "name": "Story",
                "in_library": true,
                "added_at": 10,
                "chapters": [{"name": "Ch 1", "path": "/c1"}, {"name": "Ch 2", "path": "/c2"}],
                "read": ["/c1"],
                "progress": {"chapter": "/c2", "name": "Ch 2", "scroll": 0.5, "at": 20}
            }],
            "updates": [],
            "prefs": {"font_size": 22.0, "repos": ["https://example.com/p.json"]}
        });
        std::fs::write(&json, serde_json::to_vec(&old).unwrap()).unwrap();
        let store = LnStore::load(json.clone());
        let n = store.get("rr", "/n1").unwrap();
        assert!(n.is_read("/c1"));
        assert_eq!(n.chapter_progress.get("/c2"), Some(&0.5));
        assert_eq!(store.prefs().font_size, 22.);
        assert!(!json.exists());
        assert!(d.join("library.json.pre-sqlite").exists());
        assert!(d.join("library.db").exists());
        assert!(d.join("library.db.bak").exists());

        // Reloading reads from SQLite directly.
        let again = LnStore::load(json);
        assert!(again.get("rr", "/n1").unwrap().is_read("/c1"));
    }

    #[test]
    fn a_broken_database_comes_back_from_the_last_backup() {
        let d = test_dir("recover-bak");
        let json = d.join("library.json");
        let mut data = Data::default();
        let mut n = novel(&["c1"]);
        n.in_library = true;
        data.novels.push(n);
        db::Db::new(d.join("library.db")).save(data).unwrap();
        db::backup(&d.join("library.db"), &d.join("library.db.bak")).unwrap();
        std::fs::write(d.join("library.db"), b"not sqlite").unwrap();
        let store = LnStore::load(json);
        assert!(store.get("s", "/n").is_some());
        assert!(d.join("library.db.broken").exists());
    }

    #[test]
    fn without_a_backup_it_falls_back_to_the_copy_kept_at_the_upgrade() {
        let d = test_dir("recover-pre");
        let json = d.join("library.json");
        let old = serde_json::json!({
            "novels": [{"source": "s", "path": "/n", "name": "N", "in_library": true}],
            "updates": [],
            "prefs": {}
        });
        std::fs::write(d.join("library.json.pre-sqlite"), serde_json::to_vec(&old).unwrap()).unwrap();
        std::fs::write(d.join("library.db"), b"broken").unwrap();
        let store = LnStore::load(json);
        assert!(store.get("s", "/n").is_some());
    }

    #[test]
    fn with_nothing_left_it_starts_empty_instead_of_failing() {
        let d = test_dir("empty");
        std::fs::write(d.join("library.db"), b"broken").unwrap();
        let store = LnStore::load(d.join("library.json"));
        assert!(store.library().is_empty());
    }
}
