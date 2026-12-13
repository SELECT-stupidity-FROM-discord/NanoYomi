//! Koma WASI Preview 2 components. All compilation and guest calls run on Tokio.
mod adapter;
mod wasm;
mod wasm_v2;

use crate::host::HostError;
use reqwest::{Client, Url, cookie::Jar};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};
use suwayomi_source_api::*;

fn error(e: impl std::fmt::Display) -> SourceError {
    SourceError::Other(e.to_string())
}
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

tokio::task_local! {
    static CHALLENGE: std::cell::RefCell<Option<HostError>>;
    static CLIENT: Arc<Network>;
}

#[derive(Default)]
struct Network {
    client: OnceLock<Client>,
    cookies: Arc<Jar>,
    agents: Mutex<HashMap<String, String>>,
}

struct Transport;

#[async_trait::async_trait]
impl Http for Transport {
    async fn send(&self, r: Request) -> Result<Response, SourceError> {
        let network = CLIENT
            .try_with(Arc::clone)
            .map_err(|_| error("Network unavailable during extension inspection"))?;
        let client = network.client.get_or_init(|| {
            Client::builder()
                .cookie_provider(network.cookies.clone())
                .timeout(std::time::Duration::from_secs(60))
                .build()
                .expect("HTTP client")
        });
        let url = Url::parse(&r.url).map_err(error)?;
        if !matches!(url.scheme(), "https" | "http") {
            return Err(SourceError::Unsupported);
        }
        let mut request = client.request(r.method.parse().map_err(error)?, url.clone());
        let mut agent = "Mozilla/5.0".to_string();
        for (key, value) in r.headers {
            if key.eq_ignore_ascii_case("user-agent") {
                agent = value;
            } else {
                request = request.header(key, value);
            }
        }
        if let Some(ua) = network
            .agents
            .lock()
            .unwrap()
            .get(url.host_str().unwrap_or_default())
        {
            agent = ua.clone();
        }
        if let Some(body) = r.body {
            request = request.body(body);
        }
        let mut res = request
            .header("user-agent", &agent)
            .send()
            .await
            .map_err(error)?;
        let code = res.status().as_u16();
        let url = res.url().to_string();
        if res
            .headers()
            .get("cf-mitigated")
            .is_some_and(|h| h == "challenge")
        {
            CHALLENGE.with(|slot| {
                slot.replace(Some(HostError::Challenge {
                    url,
                    user_agent: agent,
                }))
            });
            return Err(SourceError::Http { code });
        }
        let headers = res
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_owned())))
            .collect();
        let mut body = vec![];
        while let Some(chunk) = res.chunk().await.map_err(error)? {
            if body.len() + chunk.len() > 64 * 1024 * 1024 {
                return Err(error("Extension response exceeds 64 MiB"));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Response {
            code,
            url,
            headers,
            body,
        })
    }
}

type Loaded = (Manifest, Vec<wasm::WasmSource>);
#[derive(Default)]
pub struct Runtime {
    engine: OnceLock<Result<wasm::WasmHost, SourceError>>,
    loaded: tokio::sync::Mutex<indexmap::IndexMap<PathBuf, (Loaded, std::time::Instant)>>,
    networks: Mutex<HashMap<String, Arc<Network>>>,
    writes: tokio::sync::Mutex<()>,
}

impl Runtime {
    pub async fn forget(&self, pkg: &str) {
        self.loaded
            .lock()
            .await
            .retain(|_, ((m, _), _)| m.pkg != pkg);
        self.networks.lock().unwrap().remove(pkg);
    }
    pub async fn release_idle(&self) {
        self.loaded
            .lock()
            .await
            .retain(|_, (_, used)| used.elapsed().as_secs() < 300);
    }
    pub async fn clear(&self) {
        self.loaded.lock().await.clear();
    }
    pub fn session(&self, pkg: &str, op: &str, p: &Value) -> Result<Value, HostError> {
        let network = self.network(pkg);
        let url = Url::parse(p["url"].as_str().unwrap_or_default())
            .map_err(|e| HostError::Failed(e.to_string()))?;
        match op {
            "setCookies" => {
                for item in p["cookies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    network.cookies.add_cookie_str(item, &url);
                }
            }
            "setUserAgent" => {
                network.agents.lock().unwrap().insert(
                    url.host_str().unwrap_or_default().into(),
                    p["userAgent"].as_str().unwrap_or_default().into(),
                );
            }
            _ => (),
        }
        Ok(json!(true))
    }
    fn network(&self, pkg: &str) -> Arc<Network> {
        self.networks
            .lock()
            .unwrap()
            .entry(pkg.into())
            .or_default()
            .clone()
    }
    async fn load(
        &self,
        path: &Path,
        expected: &str,
        descriptor: &str,
    ) -> Result<Loaded, SourceError> {
        if tokio::fs::metadata(path).await.map_err(error)?.len() > 64 * 1024 * 1024 {
            return Err(error("WASM file exceeds 64 MiB"));
        }
        let bytes = tokio::fs::read(path).await.map_err(error)?;
        if digest(&bytes) != expected {
            return Err(error("WASM checksum mismatch"));
        }
        let host = self
            .engine
            .get_or_init(|| wasm::WasmHost::new(Arc::new(Transport)))
            .as_ref()
            .map_err(Clone::clone)?;
        let loaded = host.load(host.component(bytes).await?, descriptor).await?;
        Ok(loaded)
    }
    async fn restore(loaded: &Loaded, dir: &Path) {
        for source in &loaded.1 {
            let prefs = read_prefs(dir, source.info().id).await;
            for (key, value) in prefs {
                let _ = adapter::apply(source, &key, value).await;
            }
        }
    }
    pub async fn inspect(
        &self,
        path: &Path,
        expected: &str,
        descriptor: &str,
    ) -> Result<Value, HostError> {
        let (manifest, _) = self
            .load(path, expected, descriptor)
            .await
            .map_err(|e| HostError::Failed(e.to_string()))?;
        let mut sources = json!(manifest.sources);
        for s in sources.as_array_mut().unwrap() {
            s["id"] = s["id"].to_string().into();
        }
        Ok(
            json!({"pkg":manifest.pkg,"name":manifest.name,"version":manifest.version_code.to_string(),"sources":sources,"key":expected}),
        )
    }
    pub async fn call(
        &self,
        path: &Path,
        pkg: &str,
        op: &str,
        p: Value,
        dir: &Path,
    ) -> Result<Value, HostError> {
        let id = p["source"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or_else(|| HostError::Failed("Missing source".into()))?;
        let source = {
            let mut loaded = self.loaded.lock().await;
            if !loaded.contains_key(path) {
                let meta = crate::extensions::wasm_meta(path).map_err(HostError::Failed)?;
                let loaded_source = self
                    .load(path, &meta.sha256, &meta.descriptor)
                    .await
                    .map_err(|e| HostError::Failed(e.to_string()))?;
                if loaded_source.0.pkg != pkg {
                    return Err(HostError::Failed("WASM package mismatch".into()));
                }
                Self::restore(&loaded_source, dir).await;
                if loaded.len() >= 6 {
                    loaded.shift_remove_index(0);
                }
                loaded.insert(path.to_owned(), (loaded_source, std::time::Instant::now()));
            }
            let (entry, used) = loaded.get_mut(path).unwrap();
            *used = std::time::Instant::now();
            entry
                .1
                .iter()
                .find(|s| s.info().id == id)
                .cloned()
                .ok_or_else(|| HostError::Failed("Unknown WASM source".into()))?
        };
        let _write = if op == "setSetting" {
            Some(self.writes.lock().await)
        } else {
            None
        };
        let result = CHALLENGE
            .scope(Default::default(), async {
                let result = CLIENT
                    .scope(
                        self.network(pkg),
                        adapter::call(&source, op, p.clone(), dir),
                    )
                    .await;
                if let Some(challenge) = CHALLENGE.with(|slot| slot.take()) {
                    return Err(challenge);
                }
                result.map_err(|e| HostError::Failed(e.to_string()))
            })
            .await?;
        if op == "setSetting" {
            let mut prefs = read_prefs(dir, id).await;
            prefs.insert(
                p["key"].as_str().unwrap_or_default().into(),
                p["value"].clone(),
            );
            let path = dir.join(format!("wasm-{id}.json"));
            tokio::fs::write(&path, json!(prefs).to_string())
                .await
                .map_err(|e| HostError::Failed(e.to_string()))?;
        }
        Ok(result)
    }
}

async fn read_prefs(dir: &Path, id: i64) -> serde_json::Map<String, Value> {
    tokio::fs::read(dir.join(format!("wasm-{id}.json")))
        .await
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
