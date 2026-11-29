//! Anime extensions and their sources, run by a host of their own so nothing is shared with manga.

use super::store::AnimeStore;
use crate::extensions::{self, Ext, Repo};
use crate::host::Host;
use crate::registry::SourceInfo;
use crate::{Source, call};
use gpui::{AsyncApp, Context, SharedString, WeakEntity};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

/// The repo Nano builds from a fork of the community anime extensions, added the first time anime mode opens.
pub fn default_repo() -> Repo {
    Repo {
        url: "https://raw.githubusercontent.com/SELECT-stupidity-FROM-discord/anime-extensions/repo/index.json".into(),
        name: "Nano anime extensions".into(),
        key: "021937501adbb3dfebe278e3d048235e9058c10050ff6622ce3bcb5520524803".into(),
    }
}

pub struct Registry {
    host: Arc<Host>,
    /// The anime folder, where extensions and the host's own data live.
    dir: PathBuf,
    pub sources: Vec<SourceInfo>,
    pub installed: HashSet<String>,
    pub versions: HashMap<String, String>,
    /// True once every installed extension has been tried.
    pub ready: bool,
    pub busy: HashSet<String>,
    pub errors: HashMap<String, String>,
    pub index: Option<Arc<Vec<Ext>>>,
    pub status: SharedString,
    pub index_errors: Vec<String>,
}

impl Registry {
    pub fn new(host: Arc<Host>, dir: PathBuf, cx: &mut Context<Self>) -> Self {
        let this = Registry {
            host,
            dir,
            sources: vec![],
            installed: HashSet::new(),
            versions: HashMap::new(),
            ready: false,
            busy: HashSet::new(),
            errors: HashMap::new(),
            index: None,
            status: "Loading extensions…".into(),
            index_errors: vec![],
        };
        cx.spawn(async move |this, cx| {
            let (host, dir) = this.read_with(cx, |r, _| (r.host.clone(), r.dir.clone())).ok()?;
            let prepared: Vec<(String, PathBuf, String, String)> = cx
                .background_executor()
                .spawn(async move {
                    extensions::installed(&dir)
                        .into_iter()
                        .map(|(pkg, jar)| {
                            let key = extensions::key_for(&jar);
                            let version = extensions::version_of(&jar);
                            (pkg, jar, key, version)
                        })
                        .collect()
                })
                .await;
            let loaded = futures::future::join_all(prepared.into_iter().map(|(pkg, jar, key, version)| {
                let host = host.clone();
                let cx = cx.clone();
                async move {
                    let mut cx = cx;
                    let result = call(&host, &mut cx, "load", json!({ "jar": jar, "signingKey": key })).await;
                    (pkg, version, result)
                }
            }))
            .await;
            this.update(cx, |r, cx| {
                for (pkg, version, result) in loaded {
                    apply_loaded(r, pkg, version, result);
                }
                r.sources.sort_by_cached_key(|s| s.name.to_lowercase());
                r.ready = true;
                if r.status.starts_with("Loading") {
                    r.status = "".into();
                }
                cx.notify();
            })
            .ok()
        })
        .detach();
        this
    }

    pub fn host(&self) -> &Arc<Host> {
        &self.host
    }

    pub fn source(&self, id: &str) -> Option<Source> {
        self.sources.iter().find(|s| s.id == id).map(|s| Source { host: self.host.clone(), id: s.id.clone(), name: s.name.clone(), lang: s.lang.clone(), base_url: s.base_url.clone(), installed: true })
    }

    /// Falls back to a stand-in that opens a show from what was saved.
    pub fn source_or_saved(&self, id: &str, name: &str) -> Source {
        self.source(id).unwrap_or_else(|| Source { host: self.host.clone(), id: id.into(), name: name.into(), lang: String::new(), base_url: String::new(), installed: false })
    }

    pub fn languages(&self, pkg: &str) -> Vec<String> {
        let mut langs: Vec<String> = self.sources.iter().filter(|s| s.pkg == pkg).map(|s| s.lang.clone()).collect();
        langs.sort_by_key(|l| (l != "all", l.clone()));
        langs.dedup();
        langs
    }

    /// The chosen languages, else English, else everything.
    pub fn enabled_languages(&self, pkg: &str, store: &AnimeStore) -> Vec<String> {
        if let Some(chosen) = store.prefs().languages.get(pkg) {
            return chosen.clone();
        }
        let all = self.languages(pkg);
        if all.iter().any(|l| l == "en") { vec!["en".into()] } else { all }
    }

    /// Each extension's sources in its enabled languages, in the order the user arranged them.
    pub fn browsable(&self, store: &AnimeStore) -> Vec<SourceInfo> {
        let mut out: Vec<SourceInfo> = self.sources.iter().filter(|s| self.enabled_languages(&s.pkg, store).contains(&s.lang)).cloned().collect();
        let order = &store.prefs().source_order;
        out.sort_by_key(|s| order.iter().position(|id| *id == s.id).unwrap_or(usize::MAX));
        out
    }

    /// Shows the cached lists right away, then fetches fresh ones. Call again after the repos change.
    pub fn refresh_index(&mut self, repos: Vec<Repo>, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        cx.spawn(async move |this, cx| {
            let cached = {
                let (dir, repos) = (dir.clone(), repos.clone());
                cx.background_executor().spawn(async move { extensions::cached_index(&repos, &dir) }).await
            };
            let _ = this.update(cx, |r, cx| {
                r.index = Some(Arc::new(cached));
                cx.notify();
            });
            let (fresh, errors) = cx.background_executor().spawn(async move { extensions::fetch_index(&repos, &dir) }).await;
            let _ = this.update(cx, |r, cx| {
                r.index = Some(Arc::new(fresh));
                r.index_errors = errors;
                cx.notify();
            });
        })
        .detach();
    }

    pub fn install(&mut self, ext: Ext, cx: &mut Context<Self>) {
        if !self.busy.insert(ext.pkg.clone()) {
            return;
        }
        cx.notify();
        let (host, dir) = (self.host.clone(), self.dir.clone());
        cx.spawn(async move |this, cx| {
            let pkg = ext.pkg.clone();
            let jar = cx.background_executor().spawn(async move { extensions::install(&ext, &dir) }).await;
            match jar {
                Ok(jar) => load(&this, &host, cx, pkg.clone(), jar).await,
                Err(e) => {
                    let _ = this.update(cx, |r, _| r.status = e.into());
                }
            }
            let _ = this.update(cx, |r, cx| {
                r.busy.remove(&pkg);
                cx.notify();
            });
        })
        .detach();
    }

    /// The host keeps the classes loaded until the next start.
    pub fn uninstall(&mut self, pkg: &str, cx: &mut Context<Self>) {
        extensions::uninstall(pkg, &self.dir);
        self.installed.remove(pkg);
        self.versions.remove(pkg);
        self.sources.retain(|s| s.pkg != pkg);
        cx.notify();
    }
}

fn apply_loaded(r: &mut Registry, pkg: String, version: String, result: Result<serde_json::Value, String>) {
    r.installed.insert(pkg.clone());
    r.versions.insert(pkg.clone(), version);
    match result {
        Ok(list) => {
            r.errors.remove(&pkg);
            r.sources.retain(|s| s.pkg != pkg);
            r.sources.extend(list.as_array().into_iter().flatten().filter(|s| s["anime"].as_bool() == Some(true)).filter_map(|s| {
                Some(SourceInfo {
                    id: s["id"].as_str()?.to_string(),
                    name: s["name"].as_str()?.to_string(),
                    lang: s["lang"].as_str().unwrap_or("").to_string(),
                    pkg: pkg.clone(),
                    supports_latest: s["supportsLatest"].as_bool().unwrap_or(true),
                    base_url: s["baseUrl"].as_str().unwrap_or("").to_string(),
                })
            }));
        }
        Err(e) => {
            eprintln!("{pkg}: {e}");
            r.errors.insert(pkg, e);
        }
    }
}

async fn load(this: &WeakEntity<Registry>, host: &Arc<Host>, cx: &mut AsyncApp, pkg: String, jar: PathBuf) {
    let key = extensions::key_for(&jar);
    let version = extensions::version_of(&jar);
    let result = call(host, cx, "load", json!({ "jar": jar, "signingKey": key })).await;
    let _ = this.update(cx, |r, cx| {
        apply_loaded(r, pkg, version, result);
        r.sources.sort_by_cached_key(|s| s.name.to_lowercase());
        cx.notify();
    });
}
