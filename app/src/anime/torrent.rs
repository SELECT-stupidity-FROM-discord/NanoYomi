use librqbit::http_api::{HttpApi, HttpApiOptions};
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, Api, Session, SessionOptions};
use librqbit_dualstack_sockets::{BindOpts, TcpListener};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

struct TorrentEngine {
    rt: tokio::runtime::Runtime,
    session: Arc<Session>,
    port: u16,
}

static ENGINE: OnceLock<Result<TorrentEngine, String>> = OnceLock::new();

pub fn is_torrent(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("magnet:")
        || lower
            .split('?')
            .next()
            .is_some_and(|path| path.ends_with(".torrent"))
}

pub fn stream_url(raw: &str) -> Result<String, String> {
    let engine = ENGINE
        .get_or_init(start_engine)
        .as_ref()
        .map_err(|e| e.clone())?;
    let (clean, requested_index) = parse_magnet_index(raw);
    let session = engine.session.clone();
    let port = engine.port;

    engine.rt.block_on(async move {
        let opts = AddTorrentOptions {
            overwrite: true,
            ..Default::default()
        };
        let added = tokio::time::timeout(
            Duration::from_secs(60),
            session.add_torrent(AddTorrent::from_url(&clean), Some(opts)),
        )
        .await
        .map_err(|_| "Timed out waiting for torrent metadata".to_string())?
        .map_err(|e| format!("Failed to load torrent: {e}"))?;

        let (id, handle) = match added {
            AddTorrentResponse::Added(id, handle) | AddTorrentResponse::AlreadyManaged(id, handle) => (id, handle),
            AddTorrentResponse::ListOnly(_) => return Err("Torrent was not started".into()),
        };

        let file_id = handle
            .with_metadata(|meta| pick_file(&meta.file_infos, requested_index))
            .map_err(|e| format!("Torrent metadata unavailable: {e}"))?
            .ok_or_else(|| "Torrent contains no files".to_string())?;

        let only = HashSet::from([file_id]);
        let _ = session.update_only_files(&handle, &only).await;
        Ok(format!("http://127.0.0.1:{port}/torrents/{id}/stream/{file_id}"))
    })
}

fn start_engine() -> Result<TorrentEngine, String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| format!("Failed to start torrent runtime: {e}"))?;

    let dir = crate::data_dir().join("torrents");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create torrent dir: {e}"))?;

    let (session, port) = rt.block_on(async move {
        let opts = SessionOptions {
            persistence: None,
            fastresume: false,
            ..Default::default()
        };
        let session = Session::new_with_opts(dir, opts)
            .await
            .map_err(|e| format!("Failed to start torrent session: {e}"))?;

        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let listener = TcpListener::bind_tcp(addr, BindOpts::default())
            .map_err(|e| format!("Failed to bind torrent HTTP server: {e}"))?;
        let port = listener.bind_addr().port();

        let api = Api::new(session.clone(), None, None);
        let http_api = HttpApi::new(
            api,
            Some(HttpApiOptions {
                read_only: true,
                ..Default::default()
            }),
        );
        tokio::spawn(async move {
            let _ = http_api.make_http_api_and_run(listener, None).await;
        });
        Ok::<_, String>((session, port))
    })?;

    Ok(TorrentEngine { rt, session, port })
}

fn parse_magnet_index(raw: &str) -> (String, Option<usize>) {
    if !raw.to_ascii_lowercase().starts_with("magnet:") {
        return (raw.to_string(), None);
    }
    let Some((prefix, query)) = raw.split_once('?') else {
        return (raw.to_string(), None);
    };
    let mut index = None;
    let mut kept = Vec::new();
    for part in query.split('&') {
        if let Some((k, v)) = part.split_once('=') {
            if k.eq_ignore_ascii_case("index") {
                if let Ok(n) = v.parse::<usize>() {
                    index = Some(n);
                }
                continue;
            }
            if k.eq_ignore_ascii_case("tr") && v.is_empty() {
                continue;
            }
        } else if part.is_empty() {
            continue;
        }
        kept.push(part);
    }
    (format!("{prefix}?{}", kept.join("&")), index)
}

fn pick_file(files: &[librqbit::file_info::FileInfo], requested: Option<usize>) -> Option<usize> {
    if let Some(i) = requested {
        if i < files.len() {
            return Some(i);
        }
    }
    let is_video = |f: &librqbit::file_info::FileInfo| {
        f.relative_filename
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "mkv" | "mp4" | "webm" | "avi" | "mov" | "m4v" | "ts" | "m2ts" | "flv"
                )
            })
    };
    files
        .iter()
        .enumerate()
        .filter(|(_, f)| is_video(f))
        .max_by_key(|(_, f)| f.len)
        .or_else(|| files.iter().enumerate().max_by_key(|(_, f)| f.len))
        .map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_magnet_index_and_drops_empty_trackers() {
        let raw = "magnet:?xt=urn:btih:abc&tr=&tr=udp://a:80&tr=&index=3";
        let (clean, idx) = parse_magnet_index(raw);
        assert_eq!(idx, Some(3));
        assert_eq!(clean, "magnet:?xt=urn:btih:abc&tr=udp://a:80");
    }

    #[test]
    fn detects_magnet_and_torrent_urls() {
        assert!(is_torrent("magnet:?xt=urn:btih:123"));
        assert!(is_torrent("https://nyaa.si/download/123.torrent"));
        assert!(!is_torrent("https://cdn.example.com/video.m3u8"));
    }
}
