use super::*;
use crate::extensions;
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

pub static IDLE_MINUTES: AtomicU64 = AtomicU64::new(10);

fn executor() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    })
}

#[derive(Clone)]
struct Route {
    pkg: String,
    path: PathBuf,
}

struct Process {
    child: Arc<Jvm>,
    loaded: std::collections::HashSet<PathBuf>,
    last: Instant,
}

pub struct Host {
    bin: PathBuf,
    dir: PathBuf,
    heap: u32,
    jvm: AsyncMutex<Option<Process>>,
    callbacks: Mutex<std::sync::Weak<Jvm>>,
    routes: Mutex<HashMap<String, Route>>,
    wasm: crate::runtime::Runtime,
    events: futures::channel::mpsc::UnboundedSender<Value>,
    receiver: Mutex<Option<futures::channel::mpsc::UnboundedReceiver<Value>>>,
    installing: AsyncMutex<()>,
    options: AsyncMutex<()>,
}

fn failed(e: impl fmt::Display) -> HostError {
    HostError::Failed(e.to_string())
}

impl Host {
    pub fn spawn(bin: &Path, dir: &Path, heap: u32) -> std::io::Result<Arc<Self>> {
        std::fs::create_dir_all(dir)?;
        let (events, rx) = futures::channel::mpsc::unbounded();
        let host = Arc::new(Self {
            bin: bin.into(),
            dir: dir.into(),
            heap,
            jvm: Default::default(),
            callbacks: Default::default(),
            routes: Default::default(),
            wasm: Default::default(),
            events,
            receiver: Mutex::new(Some(rx)),
            installing: Default::default(),
            options: Default::default(),
        });
        let weak = Arc::downgrade(&host);
        executor().spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                let Some(host) = weak.upgrade() else { break };
                host.wasm.release_idle().await;
                host.reap(Duration::from_secs(
                    IDLE_MINUTES.load(Ordering::Relaxed) * 60,
                ))
                .await;
            }
        });
        Ok(host)
    }
    async fn reap(&self, limit: Duration) {
        let mut slot = self.jvm.lock().await;
        if let Some(proc) = slot.as_ref()
            && Arc::strong_count(&proc.child) == 1
            && proc.child.pending.lock().unwrap().is_empty()
            && proc.last.elapsed() >= limit
        {
            slot.take();
        }
    }
    pub fn take_webview_requests(
        &self,
    ) -> Option<futures::channel::mpsc::UnboundedReceiver<Value>> {
        self.receiver.lock().unwrap().take()
    }
    pub fn notify(&self, event: &Value) {
        // WebView callbacks must be delivered even while a JAR is loading.
        if let Some(child) = self.callbacks.lock().unwrap().upgrade() {
            child.notify(event);
        }
    }
    #[cfg(test)]
    pub async fn set_cookies(self: &Arc<Self>, url: &str, cookies: Vec<String>) -> Reply {
        self.call("setCookies", json!({"url":url,"cookies":cookies}))
            .await
    }
    pub fn forget(self: &Arc<Self>, pkg: &str) {
        let host = self.clone();
        let package = pkg.to_string();
        executor().spawn(async move {
            host.wasm.forget(&package).await;
        });
        self.routes.lock().unwrap().retain(|_, r| r.pkg != pkg);
    }
    pub async fn call(self: &Arc<Self>, op: &str, p: Value) -> Reply {
        let host = self.clone();
        let op = op.to_owned();
        executor()
            .spawn(async move { host.dispatch(&op, p).await })
            .await
            .map_err(failed)?
    }

    async fn dispatch(&self, op: &str, p: Value) -> Reply {
        if matches!(op, "load" | "inspect") {
            let path = PathBuf::from(
                p["jar"]
                    .as_str()
                    .ok_or_else(|| failed("No extension file"))?,
            );
            if extensions::is_wasm(&path)
                && tokio::fs::metadata(&path).await.map_err(failed)?.len() > 64 * 1024 * 1024
            {
                return Err(failed("WASM file exceeds 64 MiB"));
            }
            if op == "inspect" {
                if extensions::is_wasm(&path) {
                    let digest =
                        crate::runtime::digest(&tokio::fs::read(&path).await.map_err(failed)?);
                    return self.wasm.inspect(&path, &digest, "").await;
                }
                return self.java(op, p, None).await;
            }
            let _guard = self.installing.lock().await;
            let pkg = p["pkg"]
                .as_str()
                .ok_or_else(|| failed("Missing package"))?
                .to_owned();
            let cache = path.with_added_extension("sources");
            let cached = if p["restore"] == true {
                tokio::fs::read(&cache)
                    .await
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            } else {
                None
            };
            let restored = cached.is_some();
            let mut list = if let Some(list) = cached {
                list
            } else if extensions::is_wasm(&path) {
                let meta = extensions::wasm_meta(&path).map_err(failed)?;
                let info = self
                    .wasm
                    .inspect(&path, &meta.sha256, &meta.descriptor)
                    .await?;
                if info["pkg"] != pkg {
                    return Err(failed("WASM manifest package mismatch"));
                }
                self.wasm.clear().await;
                info["sources"].clone()
            } else {
                self.java("load", p.clone(), None).await?
            };
            let sources = list
                .as_array()
                .filter(|l| !l.is_empty())
                .ok_or_else(|| failed("Extension has no sources"))?;
            let mut ids = std::collections::HashSet::new();
            {
                let routes = self.routes.lock().unwrap();
                for item in sources {
                    let id = item["id"]
                        .as_str()
                        .filter(|s| s.parse::<u64>().is_ok())
                        .ok_or_else(|| failed("Invalid source ID"))?;
                    if !ids.insert(id.to_string()) || routes.get(id).is_some_and(|r| r.pkg != pkg) {
                        return Err(failed(format!("Source {id} is already installed")));
                    }
                }
                if routes.iter().any(|(id, r)| {
                    r.pkg == pkg
                        && extensions::is_wasm(&r.path) != extensions::is_wasm(&path)
                        && !ids.contains(id)
                }) {
                    return Err(failed("Replacement is missing an installed source ID"));
                }
            }
            if !restored {
                // Downloads are keyed by the original source name and language.
                let old_path = self
                    .routes
                    .lock()
                    .unwrap()
                    .values()
                    .find(|r| r.pkg == pkg)
                    .map(|r| r.path.clone());
                if let Some(previous) = old_path {
                    if let Ok(bytes) =
                        tokio::fs::read(previous.with_added_extension("sources")).await
                        && let Ok(old) = serde_json::from_slice::<Vec<Value>>(&bytes)
                    {
                        for item in list.as_array_mut().unwrap() {
                            if let Some(saved) = old.iter().find(|v| v["id"] == item["id"]) {
                                item["name"] = saved["name"].clone();
                                item["lang"] = saved["lang"].clone();
                            }
                        }
                    }
                    if extensions::is_wasm(&previous) != extensions::is_wasm(&path) {
                        for id in &ids {
                            self.migrate_options(id, &pkg, &path).await;
                        }
                    }
                }
                tokio::fs::write(cache, list.to_string())
                    .await
                    .map_err(failed)?;
            }
            let mut routes = self.routes.lock().unwrap();
            routes.retain(|_, r| r.pkg != pkg);
            for id in ids {
                routes.insert(
                    id,
                    Route {
                        pkg: pkg.clone(),
                        path: path.clone(),
                    },
                );
            }
            return Ok(list);
        }
        let route = p["source"]
            .as_str()
            .and_then(|id| self.routes.lock().unwrap().get(id).cloned());
        if let Some(r) = &route
            && extensions::is_wasm(&r.path)
        {
            if matches!(op, "setCookies" | "setUserAgent" | "browserOnly") {
                return self.wasm.session(&r.pkg, op, &p);
            }
            let result = self
                .wasm
                .call(&r.path, &r.pkg, op, p.clone(), &self.dir)
                .await?;
            self.save_options("wasm", op, &p, &result).await;
            return Ok(result);
        }
        if p["source"].is_string() && route.is_none() {
            return Err(failed("Source is not installed"));
        }
        let result = self.java(op, p.clone(), route).await?;
        self.save_options("jvm", op, &p, &result).await;
        Ok(result)
    }

    async fn save_options(&self, runtime: &str, op: &str, p: &Value, result: &Value) {
        if !matches!(op, "settings" | "setSetting") || result == false {
            return;
        }
        let Some(id) = p["source"].as_str().and_then(|id| id.parse::<u64>().ok()) else {
            return;
        };
        let _guard = self.options.lock().await;
        let path = self.dir.join(format!("{runtime}-{id}.options"));
        if op == "setSetting" {
            if let Ok(bytes) = tokio::fs::read(&path).await
                && let Ok(mut items) = serde_json::from_slice::<Vec<Value>>(&bytes)
                && let Some(item) = items.iter_mut().find(|v| v["key"] == p["key"])
            {
                item["value"] = p["value"].clone();
                let _ = tokio::fs::write(&path, json!(items).to_string()).await;
            }
            return;
        }
        let items: Vec<_> = result
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| matches!(item["type"].as_str(), Some("switch" | "multi" | "list")))
            .collect();
        let _ = tokio::fs::write(path, json!(items).to_string()).await;
    }

    // Only seed matching toggles and enumerated options on the first switch.
    // Free text can contain credentials and stays private to the original runtime.
    async fn migrate_options(&self, id: &str, pkg: &str, path: &Path) {
        let wasm = extensions::is_wasm(path);
        let target = if wasm {
            self.dir.join(format!("wasm-{id}.json"))
        } else {
            self.dir
                .join("prefs")
                .join(format!("source_{id}.properties"))
        };
        if target.exists() {
            return;
        }
        let origin = if wasm { "jvm" } else { "wasm" };
        let Ok(bytes) = tokio::fs::read(self.dir.join(format!("{origin}-{id}.options"))).await
        else {
            return;
        };
        let Ok(previous) = serde_json::from_slice::<Vec<Value>>(&bytes) else {
            return;
        };
        let invoke = |op: &'static str, p: Value| async move {
            if wasm {
                self.wasm.call(path, pkg, op, p, &self.dir).await
            } else {
                self.java(op, p, None).await
            }
        };
        let Ok(current) = invoke("settings", json!({"source":id})).await else {
            return;
        };
        for item in current.as_array().into_iter().flatten() {
            if let Some(value) = compatible_option(item, &previous) {
                let _ = invoke(
                    "setSetting",
                    json!({"source":id,"key":item["key"],"value":value}),
                )
                .await;
            }
        }
    }

    fn load_request(&self, pkg: &str, path: &Path) -> Value {
        // Reject overlaps inside the JVM before it changes its source map.
        let reserved: Vec<_> = self
            .routes
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, r)| r.pkg != pkg)
            .map(|(id, _)| id.clone())
            .collect();
        json!({"jar":path,"signingKey":extensions::key_for(path),"reserved":reserved})
    }

    async fn java(&self, op: &str, p: Value, route: Option<Route>) -> Reply {
        let child = {
            let mut slot = self.jvm.lock().await;
            if slot.as_ref().is_some_and(|s| {
                s.child
                    .child
                    .lock()
                    .unwrap()
                    .try_wait()
                    .ok()
                    .flatten()
                    .is_some()
            }) {
                slot.take();
            }
            if slot.is_none() {
                let child = Jvm::spawn(&self.bin, &self.dir, self.heap, self.events.clone())
                    .map_err(failed)?;
                *self.callbacks.lock().unwrap() = Arc::downgrade(&child);
                *slot = Some(Process {
                    child,
                    loaded: Default::default(),
                    last: Instant::now(),
                });
            }
            let proc = slot.as_mut().unwrap();
            if let Some(route) = route
                && !proc.loaded.contains(&route.path)
            {
                proc.child
                    .call("load", self.load_request(&route.pkg, &route.path))
                    .await?;
                proc.loaded.insert(route.path);
            }
            if op == "load" {
                let path = PathBuf::from(p["jar"].as_str().ok_or_else(|| failed("No JAR"))?);
                let request = self.load_request(p["pkg"].as_str().unwrap_or_default(), &path);
                let result = proc.child.call(op, request).await?;
                proc.loaded.insert(path);
                proc.last = Instant::now();
                return Ok(result);
            }
            proc.child.clone()
        };
        let result = child.call(op, p).await;
        if let Some(proc) = self.jvm.lock().await.as_mut() {
            proc.last = Instant::now();
        }
        result
    }
}

fn compatible_option(item: &Value, previous: &[Value]) -> Option<Value> {
    let old = previous
        .iter()
        .find(|o| o["key"] == item["key"] && o["type"] == item["type"])?;
    let value = &old["value"];
    let valid = |v: &Value| {
        item["values"]
            .as_array()
            .is_some_and(|values| values.contains(v))
    };
    match item["type"].as_str()? {
        "switch" if value.is_boolean() => Some(value.clone()),
        "list" if valid(value) => Some(value.clone()),
        "multi" if value.as_array()?.iter().all(valid) => Some(value.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_filters_private_or_incompatible_preferences() {
        let previous = vec![
            json!({"type":"list","key":"lang","value":"en"}),
            json!({"type":"text","key":"name","value":"private"}),
        ];
        assert_eq!(
            compatible_option(
                &json!({"type":"list","key":"lang","values":["en"]}),
                &previous
            ),
            Some(json!("en"))
        );
        assert!(
            compatible_option(
                &json!({"type":"list","key":"lang","values":["fr"]}),
                &previous
            )
            .is_none()
        );
        assert!(compatible_option(&json!({"type":"text","key":"name"}), &previous).is_none());
    }

    #[test]
    fn cached_routes_are_lazy_and_reject_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let host = Host::spawn(Path::new("missing-java"), dir.path(), 64).unwrap();
        executor().block_on(async {
            let register = |pkg: &str, ext: &str, id: &str| {
                let file = dir.path().join(format!("{pkg}-1.{ext}"));
                std::fs::write(&file, []).unwrap();
                std::fs::write(
                    file.with_added_extension("sources"),
                    json!([{"id":id}]).to_string(),
                )
                .unwrap();
                json!({"restore":true,"pkg":pkg,"jar":file})
            };
            host.call("load", register("a", "jar", "33")).await.unwrap();
            assert!(
                host.call("load", register("b", "wasm", "33"))
                    .await
                    .is_err()
            );
            assert!(
                host.call("load", register("a", "wasm", "34"))
                    .await
                    .is_err()
            );
            host.call("load", register("a", "wasm", "33"))
                .await
                .unwrap();
            host.call(
                "setCookies",
                json!({"source":"33","url":"https://example.org","cookies":["a=1"]}),
            )
            .await
            .unwrap();
            assert!(host.jvm.lock().await.is_none());
            assert!(extensions::is_wasm(&host.routes.lock().unwrap()["33"].path));
        });
    }

    #[test]
    fn idle_java_restarts_on_demand() {
        let bin = host_bin();
        if !bin.exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let host = Host::spawn(&bin, dir.path(), 64).unwrap();
        executor().block_on(async {
            for _ in 0..2 {
                assert!(host.jvm.lock().await.is_none());
                assert_eq!(
                    host.set_cookies("https://example.org", vec![])
                        .await
                        .unwrap(),
                    true
                );
                assert!(host.jvm.lock().await.is_some());
                host.reap(Duration::ZERO).await;
            }
        });
    }

    #[test]
    fn real_component_without_java() {
        let Some(file) = std::env::var_os("NANO_TEST_WASM") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let bin = Path::new("missing-java");
        let host = Host::spawn(bin, dir.path(), 64).unwrap();
        executor().block_on(async {
            let file = PathBuf::from(file);
            let info = host.call("inspect", json!({"jar":file})).await.unwrap();
            let local = extensions::local_from(file, &info).unwrap();
            let path = extensions::install_local(&local, "", dir.path()).unwrap();
            let sources = host
                .call("load", json!({"jar":path,"pkg":local.pkg}))
                .await
                .unwrap();
            let id = &sources[0]["id"];
            // A new process can restore source identity before compiling anything.
            let reopened = Host::spawn(bin, dir.path(), 64).unwrap();
            let restored = reopened
                .call("load", json!({"jar":path,"pkg":local.pkg,"restore":true}))
                .await
                .unwrap();
            assert_eq!(sources, restored);
            assert!(reopened.jvm.lock().await.is_none());
            assert!(id.is_string());
            if local.pkg == "nano.fixture" {
                let found = host
                    .call("search", json!({"source":id,"query":"sandbox"}))
                    .await
                    .unwrap();
                let manga = &found["mangas"][0];
                assert_eq!(manga["thumbnailUrl"], "/cover");
                let update = host
                    .call("update", json!({"source":id,"manga":manga}))
                    .await
                    .unwrap();
                let pages = host
                    .call(
                        "pages",
                        json!({"source":id,"chapter":update["chapters"][0]}),
                    )
                    .await
                    .unwrap();
                let file = host
                    .call("download", json!({"source":id,"page":pages[0]}))
                    .await
                    .unwrap();
                let bytes = std::fs::read(file.as_str().unwrap()).unwrap();
                assert_eq!(image::load_from_memory(&bytes).unwrap().width(), 1);
                std::fs::write(&path, b"tampered").unwrap();
                let error = reopened
                    .call("filters", json!({"source":id}))
                    .await
                    .unwrap_err();
                assert!(error.to_string().contains("checksum"));
                assert!(reopened.jvm.lock().await.is_none());
            }
            let filters = host.call("filters", json!({"source":id})).await.unwrap();
            assert!(filters.is_array());
            let settings = host.call("settings", json!({"source":id})).await.unwrap();
            if let Some(pref) = settings
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["type"] == "switch")
            {
                let value = !pref["value"].as_bool().unwrap();
                host.call(
                    "setSetting",
                    json!({"source":id,"key":pref["key"],"value":value}),
                )
                .await
                .unwrap();
                host.wasm.clear().await;
                let restored = host.call("settings", json!({"source":id})).await.unwrap();
                assert!(
                    restored
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|p| p["key"] == pref["key"] && p["value"] == value)
                );
            }
            assert!(host.jvm.lock().await.is_none());
        });
    }

    #[test]
    #[ignore = "requires a signed repository URL in NANO_TEST_REPO"]
    fn signed_store_install() {
        let dir = tempfile::tempdir().unwrap();
        let repo =
            extensions::add_repo(&std::env::var("NANO_TEST_REPO").unwrap(), dir.path()).unwrap();
        let list = extensions::cached_index(&[repo], dir.path());
        let host = Host::spawn(Path::new("missing-java"), dir.path(), 64).unwrap();
        for descriptor in [false, true] {
            let ext = list
                .iter()
                .find(|e| {
                    e.wasm
                        .as_ref()
                        .is_some_and(|m| m.descriptor.is_empty() != descriptor)
                })
                .unwrap();
            let path = extensions::install(ext, dir.path()).unwrap();
            let sources = executor()
                .block_on(host.call("load", json!({"pkg":ext.pkg,"jar":path})))
                .unwrap();
            assert!(sources.as_array().unwrap().iter().all(|s| {
                ext.source_ids
                    .contains(&s["id"].as_str().unwrap().to_owned())
            }));
        }
    }
}
