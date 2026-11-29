//! The anime side's own library, history and updates, kept apart from manga in anime/library.db.

use super::db;
use crate::extensions::Repo;
use crate::store::now_ms;
use gpui::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One episode as the host hands it over, and as it goes back to the host to be played.
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
pub struct Episode {
    pub url: String,
    pub name: String,
    #[serde(rename = "chapterNumber")]
    pub number: f32,
    pub scanlator: Option<String>,
    #[serde(rename = "dateUpload")]
    pub date: i64,
    #[serde(rename = "fillermark")]
    pub filler: bool,
    pub summary: Option<String>,
    #[serde(rename = "previewUrl")]
    pub preview: Option<String>,
    /// Whatever the extension wants back with the episode.
    pub memo: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub episode: String,
    pub name: String,
    /// Where the player left off, when it could say. Seconds.
    pub position: f64,
    pub duration: f64,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Show {
    pub source: String,
    pub source_name: String,
    pub url: String,
    pub title: String,
    pub cover: String,
    pub description: String,
    pub author: String,
    pub genres: String,
    pub status: i32,
    /// The anime as the extension described it, which goes back to it untouched on every refresh.
    pub raw: Value,
    pub in_library: bool,
    pub added_at: i64,
    pub episodes: Vec<Episode>,
    /// Episodes finished, by url.
    pub watched: BTreeSet<String>,
    pub progress: Option<Progress>,
}

impl Show {
    /// A show from what a source listed or described.
    pub fn from_raw(source: &str, source_name: &str, raw: &Value) -> Show {
        let mut show = Show {
            source: source.into(),
            source_name: source_name.into(),
            url: String::new(),
            title: String::new(),
            cover: String::new(),
            description: String::new(),
            author: String::new(),
            genres: String::new(),
            status: 0,
            raw: Value::Null,
            in_library: false,
            added_at: 0,
            episodes: vec![],
            watched: BTreeSet::new(),
            progress: None,
        };
        show.set_raw(raw);
        show
    }

    /// Takes what the extension now says about the show. Blank fields don't wipe what's known.
    pub fn set_raw(&mut self, raw: &Value) {
        let text = |k: &str| raw[k].as_str().unwrap_or_default().to_string();
        let keep = |new: String, old: &mut String| {
            if !new.is_empty() {
                *old = new;
            }
        };
        keep(text("url"), &mut self.url);
        keep(text("title"), &mut self.title);
        keep(text("thumbnailUrl"), &mut self.cover);
        keep(text("description"), &mut self.description);
        keep(text("author"), &mut self.author);
        keep(text("genre"), &mut self.genres);
        if let Some(s) = raw["status"].as_i64().filter(|s| *s != 0) {
            self.status = s as i32;
        }
        self.raw = raw.clone();
    }

    pub fn key(&self) -> String {
        key(&self.source, &self.url)
    }

    pub fn unwatched(&self) -> usize {
        self.episodes.iter().filter(|e| !self.watched.contains(&e.url)).count()
    }

    /// The episode to open: the one in progress, else the first unwatched, else the first.
    pub fn resume_index(&self) -> usize {
        let by_progress = self.progress.as_ref().and_then(|p| self.episodes.iter().position(|e| e.url == p.episode));
        by_progress.or_else(|| self.episodes.iter().position(|e| !self.watched.contains(&e.url))).unwrap_or(0)
    }

    /// Kept while it's in the library or you've watched any of it.
    pub fn kept(&self) -> bool {
        self.in_library || self.progress.is_some() || !self.watched.is_empty()
    }

    pub fn status_label(&self) -> &'static str {
        match self.status {
            1 => "Ongoing",
            2 => "Completed",
            3 => "Licensed",
            4 => "Finished publishing",
            5 => "Cancelled",
            6 => "On hiatus",
            _ => "",
        }
    }
}

pub fn key(source: &str, url: &str) -> String {
    format!("{source}|{url}")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub source: String,
    pub url: String,
    pub show: String,
    pub episode: String,
    pub episode_url: String,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    /// "" picks one that's installed. See `player::PLAYERS`.
    pub player: String,
    pub custom_player: String,
    pub oldest_first: bool,
    pub repos: Vec<Repo>,
    /// Source ids in the order the sidebar shows them.
    pub source_order: Vec<String>,
    /// The host's heap in MB, or None to size it from the machine's memory.
    pub host_heap_mb: Option<u32>,
    /// The languages chosen for an extension, by package. One that isn't here shows English, else everything.
    pub languages: BTreeMap<String, Vec<String>>,
    /// Set once the default repo has been added, so removing it sticks.
    pub seeded: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { player: String::new(), custom_player: String::new(), oldest_first: false, repos: vec![], source_order: vec![], host_heap_mb: None, languages: BTreeMap::new(), seeded: false }
    }
}

#[derive(Default)]
pub struct Data {
    pub shows: Vec<Show>,
    pub updates: Vec<Update>,
    pub prefs: Prefs,
}

/// What changed since the last save, so a save writes only that.
#[derive(Default)]
pub struct Batch {
    pub shows: Vec<(usize, Show)>,
    pub removed: Vec<String>,
    pub prefs: Option<Prefs>,
    pub updates: Option<Vec<Update>>,
}

#[derive(Default)]
struct Dirty {
    shows: HashSet<String>,
    removed: HashSet<String>,
    prefs: bool,
    updates: bool,
}

const MAX_UPDATES: usize = 300;

pub struct AnimeStore {
    db: Arc<Mutex<Option<rusqlite::Connection>>>,
    data: Data,
    dirty: Dirty,
    saving: bool,
}

impl AnimeStore {
    pub fn load(path: PathBuf) -> Self {
        let (conn, mut data) = db::open(&path);
        data.shows.retain(Show::kept);
        let mut dirty = Dirty::default();
        if !data.prefs.seeded {
            data.prefs.seeded = true;
            data.prefs.repos.push(super::registry::default_repo());
            dirty.prefs = true;
        }
        AnimeStore { db: Arc::new(Mutex::new(conn)), data, dirty, saving: false }
    }

    /// Writes anything the first load changed, like seeding the default repo.
    pub fn flush_first(&mut self, cx: &mut Context<Self>) {
        if self.dirty.prefs {
            self.changed(cx);
        }
    }

    pub fn peek_heap(path: &std::path::Path) -> Option<u32> {
        db::peek_heap(path)
    }

    pub fn prefs(&self) -> &Prefs {
        &self.data.prefs
    }

    pub fn edit_prefs(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Prefs)) {
        f(&mut self.data.prefs);
        self.dirty.prefs = true;
        self.changed(cx);
    }

    pub fn get(&self, source: &str, url: &str) -> Option<&Show> {
        self.data.shows.iter().find(|s| s.source == source && s.url == url)
    }

    pub fn library(&self) -> Vec<&Show> {
        let mut list: Vec<&Show> = self.data.shows.iter().filter(|s| s.in_library).collect();
        list.sort_by_key(|s| std::cmp::Reverse(s.progress.as_ref().map_or(s.added_at, |p| p.at.max(s.added_at))));
        list
    }

    pub fn history(&self) -> Vec<&Show> {
        let mut list: Vec<&Show> = self.data.shows.iter().filter(|s| s.progress.is_some()).collect();
        list.sort_by_key(|s| std::cmp::Reverse(s.progress.as_ref().map_or(0, |p| p.at)));
        list
    }

    pub fn updates(&self) -> &[Update] {
        &self.data.updates
    }

    /// Saves what the source knows about a show. Your library flag, watched marks and progress stay.
    pub fn remember(&mut self, mut show: Show, cx: &mut Context<Self>) {
        let key = show.key();
        match self.data.shows.iter_mut().find(|s| s.source == show.source && s.url == show.url) {
            Some(old) => {
                show.in_library = old.in_library;
                show.added_at = old.added_at;
                show.watched = std::mem::take(&mut old.watched);
                show.progress = old.progress.take();
                if show.episodes.is_empty() {
                    show.episodes = std::mem::take(&mut old.episodes);
                }
                *old = show;
            }
            None => self.data.shows.push(show),
        }
        self.dirty.shows.insert(key);
        self.changed(cx);
    }

    /// Changes a stored show. Nothing happens for one that isn't stored.
    pub fn edit(&mut self, source: &str, url: &str, cx: &mut Context<Self>, f: impl FnOnce(&mut Show)) {
        let Some(i) = self.data.shows.iter().position(|s| s.source == source && s.url == url) else { return };
        f(&mut self.data.shows[i]);
        let key = self.data.shows[i].key();
        if self.data.shows[i].kept() {
            self.dirty.shows.insert(key);
        } else {
            self.data.shows.remove(i);
            self.dirty.shows.remove(&key);
            self.dirty.removed.insert(key);
        }
        self.changed(cx);
    }

    pub fn set_in_library(&mut self, source: &str, url: &str, on: bool, cx: &mut Context<Self>) {
        self.edit(source, url, cx, |s| {
            s.in_library = on;
            s.added_at = if on { now_ms() } else { 0 };
        });
    }

    /// Notes that an episode was started, so History and Continue watching find it again.
    /// Starting the episode that's already in progress keeps how far it got.
    pub fn started(&mut self, source: &str, url: &str, episode: &Episode, cx: &mut Context<Self>) {
        self.edit(source, url, cx, |s| {
            let (position, duration) = s.progress.as_ref().filter(|p| p.episode == episode.url).map_or((0., 0.), |p| (p.position, p.duration));
            s.progress = Some(Progress { episode: episode.url.clone(), name: episode.name.clone(), position, duration, at: now_ms() });
        });
    }

    /// Saves how far playback got. Finishing an episode, or most of it, marks it watched.
    pub fn played(&mut self, source: &str, url: &str, episode: &Episode, position: f64, duration: f64, finished: bool, cx: &mut Context<Self>) {
        let done = finished || (duration > 0. && position / duration >= 0.9);
        self.edit(source, url, cx, |s| {
            // A finished episode starts over next time, not at its last second.
            s.progress = Some(Progress { episode: episode.url.clone(), name: episode.name.clone(), position: if done { 0. } else { position }, duration, at: now_ms() });
            if done {
                s.watched.insert(episode.url.clone());
            }
        });
    }

    /// Notes episodes the library hasn't seen. Returns how many were new.
    pub fn found_episodes(&mut self, source: &str, url: &str, episodes: Vec<Episode>, cx: &mut Context<Self>) -> usize {
        let Some(s) = self.data.shows.iter_mut().find(|s| s.source == source && s.url == url) else { return 0 };
        let known: BTreeSet<&str> = s.episodes.iter().map(|e| e.url.as_str()).collect();
        let fresh: Vec<Episode> = episodes.iter().filter(|e| !known.contains(e.url.as_str())).cloned().collect();
        // The first check only learns the list.
        let first = s.episodes.is_empty();
        s.episodes = episodes;
        let key = s.key();
        if !first && s.in_library {
            let (show, source, url) = (s.title.clone(), s.source.clone(), s.url.clone());
            for e in &fresh {
                self.data.updates.insert(0, Update { source: source.clone(), url: url.clone(), show: show.clone(), episode: e.name.clone(), episode_url: e.url.clone(), at: now_ms() });
            }
            self.data.updates.truncate(MAX_UPDATES);
            self.dirty.updates = true;
        }
        self.dirty.shows.insert(key);
        self.changed(cx);
        if first { 0 } else { fresh.len() }
    }

    pub fn clear_updates(&mut self, cx: &mut Context<Self>) {
        self.data.updates.clear();
        self.dirty.updates = true;
        self.changed(cx);
    }

    fn batch(&mut self) -> Batch {
        let dirty = std::mem::take(&mut self.dirty);
        let shows = self.data.shows.iter().enumerate().filter(|(_, s)| dirty.shows.contains(&s.key())).map(|(i, s)| (i, s.clone())).collect();
        Batch { shows, removed: dirty.removed.into_iter().collect(), prefs: dirty.prefs.then(|| self.data.prefs.clone()), updates: dirty.updates.then(|| self.data.updates.clone()) }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if self.saving {
            return;
        }
        self.saving = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let Ok((db, batch)) = this.update(cx, |s, _| {
                s.saving = false;
                (s.db.clone(), s.batch())
            }) else {
                return;
            };
            cx.background_executor()
                .spawn(async move {
                    if let Some(conn) = db.lock().unwrap().as_mut()
                        && let Err(e) = db::save(conn, batch)
                    {
                        eprintln!("couldn't save the anime library: {e}");
                    }
                })
                .await;
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(u: &str) -> Episode {
        Episode { url: u.into(), name: u.into(), ..Default::default() }
    }

    #[test]
    fn resume_picks_progress_then_first_unwatched() {
        let mut s = Show::from_raw("1", "Src", &serde_json::json!({ "url": "/a", "title": "A" }));
        s.episodes = vec![ep("a"), ep("b"), ep("c")];
        assert_eq!(s.resume_index(), 0);
        s.watched.insert("a".into());
        assert_eq!(s.resume_index(), 1);
        s.progress = Some(Progress { episode: "c".into(), name: "c".into(), position: 0., duration: 0., at: 1 });
        assert_eq!(s.resume_index(), 2);
        assert_eq!(s.unwatched(), 2);
    }

    #[test]
    fn a_show_nobody_kept_is_dropped() {
        let mut s = Show::from_raw("1", "Src", &serde_json::json!({ "url": "/a", "title": "A" }));
        assert!(!s.kept());
        s.in_library = true;
        assert!(s.kept());
    }

    #[test]
    fn blank_details_dont_wipe_what_is_known() {
        let mut s = Show::from_raw("1", "Src", &serde_json::json!({ "url": "/a", "title": "A", "description": "About", "status": 2 }));
        s.set_raw(&serde_json::json!({ "url": "/a", "title": "", "description": "", "status": 0 }));
        assert_eq!((s.title.as_str(), s.description.as_str(), s.status), ("A", "About", 2));
    }
}
