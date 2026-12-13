//! WASM publishers sign the exact bytes of index.json. The key is pinned per URL.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use std::sync::Mutex;

static SAVE: Mutex<()> = Mutex::new(());

fn verify(bytes: &[u8], signature: &str, key: &str) -> Result<(), String> {
    let public: [u8; 32] = STANDARD
        .decode(key)
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "Invalid WASM public key")?;
    let sig = STANDARD
        .decode(signature.trim())
        .map_err(|e| e.to_string())?;
    let signature = Signature::from_slice(&sig).map_err(|e| e.to_string())?;
    VerifyingKey::from_bytes(&public)
        .and_then(|k| k.verify_strict(bytes, &signature))
        .map_err(|_| "Invalid WASM repository signature".into())
}

fn cache(dir: &Path, repo: &Repo) -> PathBuf {
    dir.join("repos").join(format!(
        "{}.signed",
        crate::runtime::digest(format!("{}:{}", repo.url, repo.key).as_bytes())
    ))
}

#[derive(Serialize, Deserialize)]
struct Signed {
    sequence: u64,
    signature: String,
    text: String,
}

pub(super) fn cached(dir: &Path, repo: &Repo) -> Result<Vec<Ext>, String> {
    let saved: Signed =
        serde_json::from_slice(&std::fs::read(cache(dir, repo)).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    verify(saved.text.as_bytes(), &saved.signature, &repo.key)?;
    parse(&saved.text, repo).map(|(_, exts)| exts)
}

pub(super) fn fetch(dir: &Path, repo: &Repo, text: String) -> Result<Vec<Ext>, String> {
    let signature = get(&format!("{}.sig", repo.url))?.into_string()?;
    verify(text.as_bytes(), &signature, &repo.key)?;
    let (sequence, list) = parse(&text, repo)?;
    save(
        dir,
        repo,
        Signed {
            sequence,
            signature,
            text,
        },
    )?;
    Ok(list)
}

fn save(dir: &Path, repo: &Repo, record: Signed) -> Result<(), String> {
    let path = cache(dir, repo);
    let _guard = SAVE.lock().unwrap();
    if path.exists() {
        let old: Signed = serde_json::from_slice(&std::fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        if record.sequence < old.sequence
            || (record.sequence == old.sequence && record.text != old.text)
        {
            return Err("WASM repository rollback or conflicting sequence".into());
        }
    }
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
    write_jar(&path, &bytes)
}

fn parse(text: &str, repo: &Repo) -> Result<(u64, Vec<Ext>), String> {
    let mut index: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if index["signingKey"] != repo.key {
        return Err("WASM repository key changed".into());
    }
    let sequence = index["sequence"]
        .as_u64()
        .ok_or("Missing repository sequence")?;
    let base = reqwest::Url::parse(&repo.url).map_err(|e| e.to_string())?;
    let entries = index["extensionList"]["extensions"]
        .as_array_mut()
        .ok_or("Missing extension list")?;
    for entry in entries {
        let Some(path) = entry["wasm"].as_str() else {
            continue;
        };
        let url = base.join(path).map_err(|e| e.to_string())?;
        if url.scheme() != "https" {
            return Err("Expected HTTPS WASM file".into());
        }
        entry["resources"]["jarUrl"] = url.to_string().into();
    }
    let mut list = parse_index(&index.to_string(), &repo.key)?;
    list.retain(|e| e.wasm.is_some());
    Ok((sequence, list))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    #[test]
    fn rollback_does_not_replace_latest_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repo {
            url: "https://example.org/index.json".into(),
            key: "key".into(),
            name: "Test".into(),
        };
        let save_at = |sequence, text: &str| {
            save(
                dir.path(),
                &repo,
                Signed {
                    sequence,
                    text: text.into(),
                    signature: String::new(),
                },
            )
        };
        save_at(3, "first").unwrap();
        save_at(3, "first").unwrap();
        assert!(save_at(2, "old").is_err());
        assert!(save_at(3, "conflict").is_err());
        save_at(4, "new").unwrap();
    }
    #[test]
    fn signature_covers_raw_bytes() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = STANDARD.encode(key.verifying_key().to_bytes());
        let sig = STANDARD.encode(key.sign(b"{}").to_bytes());
        verify(b"{}", &sig, &public).unwrap();
        assert!(verify(b"{} ", &sig, &public).is_err());
        assert!(verify(b"{}", &sig, &STANDARD.encode([8; 32])).is_err());
    }

    #[test]
    fn descriptor_and_large_ids_survive() {
        let repo = Repo {
            url: "https://example.org/store/index.json".into(),
            key: "key".into(),
            name: "Example".into(),
        };
        let text=serde_json::json!({"signingKey":"key","sequence":3,"extensionList":{"extensions":[{
            "packageName":"pkg.test","name":"Test","wasm":"wasm/component.wasm","sha256":"ab".repeat(32),
            "sources":[{"id":9007199254740993u64,"language":"en","name":"Example"}],"descriptor":{"sites":[1]}
        }]}}).to_string();
        let (_, list) = parse(&text, &repo).unwrap();
        assert_eq!(list[0].source_ids, ["9007199254740993"]);
        assert_eq!(
            list[0].jar_url,
            "https://example.org/store/wasm/component.wasm"
        );
        assert_eq!(
            list[0].wasm.as_ref().unwrap().descriptor,
            r#"{"sites":[1]}"#
        );
    }
}
