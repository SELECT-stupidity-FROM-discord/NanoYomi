//! A tiny local proxy for video streams. Some video CDNs only answer desktop clients that
//! come in the way a browser does: over IPv4, with a referer on the site's real host. The
//! player can't control that, so it plays a `127.0.0.1` URL and this proxy fetches the real
//! one, adding the headers and falling back to the site's `www.` referer when refused.
//!
//! The player URL carries everything in its path -- host, identity, then the real URL --
//! because a player resolves a manifest's relative segment links against the URL's path and
//! drops its query. With this shape the segments land on sibling paths that still know who
//! they are, and the proxy turns each back into the real address.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Mutex;

static PORT: AtomicU16 = AtomicU16::new(0);

/// Referers a host has accepted, after the extension's own was refused.
static WORKING_REFERERS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
static EXTRA_HEADERS: Mutex<Option<HashMap<String, Vec<(String, String)>>>> = Mutex::new(None);

pub fn set_extra_headers(target: &str, headers: Vec<(String, String)>) {
    let host = host_of(target);
    if host.is_empty() {
        return;
    }
    if let Ok(mut guard) = EXTRA_HEADERS.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        if headers.is_empty() {
            map.remove(&host);
        } else {
            map.insert(host, headers);
        }
    }
}

/// Starts the proxy once; later calls keep the same port.
pub fn start() -> u16 {
    let known = PORT.load(Ordering::Relaxed);
    if known != 0 {
        return known;
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind video proxy");
    let port = listener.local_addr().expect("video proxy port").port();
    PORT.store(port, Ordering::Relaxed);
    std::thread::Builder::new()
        .name("video-proxy".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || handle(stream));
            }
        })
        .expect("spawn video proxy");
    port
}

/// The URL a player plays instead of the real one. The identity parts are base64url and the
/// target's scheme loses its slashes entirely (`https:cdn…`), so that URL normalizers -- which
/// fold `//` to `/` and unescape `%xx` in paths -- can't damage them, and no part of the URL
/// can be mistaken for one of the path separators the proxy splits on. Empty parts (no
/// cookies, say) go out as `~`, since a player would collapse the double slash an empty part
/// leaves behind. The target keeps its slashes, so a player's relative segment links merge
/// onto it.
pub fn url(target: &str, user_agent: &str, referer: &str, cookies: &str) -> String {
    let port = start();
    let part = |s: &str| if s.is_empty() { "~".to_string() } else { b64url(s.as_bytes()) };
    format!(
        "http://127.0.0.1:{port}/{}/{}/{}/{}/{}",
        part(&host_of(target)),
        part(user_agent),
        part(referer),
        part(cookies),
        target.replacen("://", ":", 1),
    )
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url without padding: no `%`, no `/`, nothing a URL normalizer touches.
fn b64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = ((chunk[0] as u32) << 16) | (chunk.get(1).copied().unwrap_or(0) as u32) << 8 | chunk.get(2).copied().unwrap_or(0) as u32;
        out.push(B64[(n >> 18 & 63) as usize] as char);
        out.push(B64[(n >> 12 & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64[(n >> 6 & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(B64[(n & 63) as usize] as char);
        }
    }
    out
}

fn un_b64url(s: &str) -> Vec<u8> {
    let value = |c: u8| B64.iter().position(|b| *b == c).unwrap_or(0) as u32;
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    for chunk in s.as_bytes().chunks(4) {
        let n = chunk.iter().fold(0u32, |n, &c| n << 6 | value(c));
        let bits = chunk.len() * 6;
        for i in 0..bits / 8 {
            out.push((n >> (bits - 8 * (i + 1)) & 0xff) as u8);
        }
    }
    out
}

fn handle(mut client: std::net::TcpStream) {
    // One request per connection; players open plenty and simple is robust.
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match client.read(&mut byte) {
            Ok(0) => return,
            Ok(_) => {
                head.push(byte[0]);
                if head.ends_with(b"\r\n\r\n") {
                    break;
                }
                if head.len() > 64 * 1024 {
                    return;
                }
            }
            Err(_) => return,
        }
    }
    let head = String::from_utf8_lossy(&head);
    let mut lines = head.lines();
    let request = lines.next().unwrap_or_default().to_string();
    let method = request.split(' ').next().unwrap_or("GET").to_string();
    let target_query = request.split(' ').nth(1).unwrap_or("/");
    // The player's relative segment links drop the query, so the proxy's own queries only
    // carry which part of a converted playlist is wanted; the real URL lives in the path.
    let (path, proxy_query) = match target_query.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target_query, ""),
    };
    let Some((allowed_host, user_agent, base_referer, cookies, target)) = parse_path(path) else {
        eprintln!("video proxy: unrecognized player URL {path}");
        return;
    };
    if method != "GET" && method != "HEAD" {
        return;
    }
    // Only the host the player asked for is reachable, so nothing else can ride on this.
    if allowed_host != host_of(&target) {
        return;
    }
    // Range requests are what seeking is made of, and they pass through untouched.
    let range = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("range"))
        .map(|(_, v)| v.trim().to_string());
    let range = range.as_deref().unwrap_or("");

    let host = host_of(&target);
    if host != allowed_host {
        return;
    }
    let mut referer = WORKING_REFERERS
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().and_then(|m| m.get(&host).cloned()))
        .unwrap_or(base_referer.clone());

    for attempt in 0..8 {
        match fetch(&target, &user_agent, &referer, &cookies, range) {
            Ok((status, Some(mut res))) if status != 403 && status != 429 => {
                if status == 200 && referer != base_referer {
                    if let Ok(mut guard) = WORKING_REFERERS.lock() {
                        if let Some(map) = guard.as_mut() {
                            map.entry(host.clone()).or_insert(referer.clone());
                        }
                    }
                }
                if method == "HEAD" {
                    return;
                }
                // mpv's DASH demuxer only ever counts the segments it has loaded, so the
                // seekbar's total creeps along with playback. Segment-timeline manifests go
                // out as HLS instead, whose total the player knows immediately. mpv probes
                // every open with a Range header, so the conversion ignores it and serves
                // the whole playlist from zero.
                if (status == 200 || status == 206) && is_dash_manifest(&target, &res) {
                    let Ok(body) = res.body_mut().with_config().limit(32 * 1024 * 1024).read_to_vec() else { return };
                    let rep = proxy_query.split('&').find_map(|kv| kv.strip_prefix("rep=").and_then(|n| n.parse::<usize>().ok()));
                    let text = body_to_string(&body);
                    let playlist = match rep {
                        Some(rep) => hls_media_playlist(&text, rep),
                        None => hls_master_playlist(&text),
                    };
                    match playlist {
                        Some(list) => {
                            reply_bytes(&mut client, 200, "application/vnd.apple.mpegurl", list.as_bytes());
                            return;
                        }
                        None => {
                            reply_bytes(&mut client, status, &content_type(&res), &body);
                            return;
                        }
                    }
                }
                reply(&mut client, status, &mut res);
                return;
            }
            // The site paces bursts of segment fetches; wait it out rather than fail the track.
            Ok((429, _)) => std::thread::sleep(std::time::Duration::from_millis(250 * (attempt + 1))),
            Ok((403, _)) if attempt == 0 && !referer.is_empty() => {
                // The extension points at the bare domain; sites that serve on www insist on it.
                referer = www_referer(&referer);
            }
            Ok((status, _)) => {
                let _ = write!(client, "HTTP/1.1 {status} _\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                return;
            }
            Err(e) => {
                eprintln!("video proxy: {e}");
                let _ = write!(client, "HTTP/1.1 502 _\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                return;
            }
        }
    }
    let _ = write!(client, "HTTP/1.1 429 _\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
}

/// Splits the player's path back into the site, the identity headers and the real URL.
/// The four identity parts are base64url (no `/`, so the split is unambiguous), and the
/// target went out with its scheme folded to one slash -- [unfold] puts it back.
fn parse_path(path: &str) -> Option<(String, String, String, String, String)> {
    let mut parts = path.trim_start_matches('/').splitn(5, '/');
    // `~` marks a part that was empty, which a player would otherwise swallow as `//`.
    let text = |part: Option<&str>| -> Option<String> {
        match part? {
            "~" => Some(String::new()),
            s => String::from_utf8(un_b64url(s)).ok(),
        }
    };
    let host = text(parts.next())?;
    let user_agent = text(parts.next())?;
    let referer = text(parts.next())?;
    let cookies = text(parts.next())?;
    let target = unfold(decode(parts.next()?));
    Some((host, user_agent, referer, cookies, target))
}

/// Re-widens the scheme's `://`, which went out without its slashes so URL normalizers and the
/// proxy's own path splitting had nothing to trip over.
fn unfold(target: String) -> String {
    for scheme in ["https:", "http:"] {
        if let Some(rest) = target.strip_prefix(scheme).filter(|r| !r.starts_with("//")) {
            return format!("{scheme}//{rest}");
        }
    }
    target
}

fn fetch(target: &str, user_agent: &str, referer: &str, cookies: &str, range: &str) -> Result<(u16, Option<ureq::http::Response<ureq::Body>>), String> {
    let agent = agent();
    let mut req = agent.get(target);
    if !user_agent.is_empty() {
        req = req.header("user-agent", user_agent);
    }
    if !referer.is_empty() {
        req = req.header("referer", referer);
    }
    if !cookies.is_empty() {
        req = req.header("cookie", cookies);
    }
    if !range.is_empty() {
        req = req.header("range", range);
    }
    let extra = EXTRA_HEADERS
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().and_then(|m| m.get(&host_of(target)).cloned()));
    if let Some(extra) = extra {
        for (k, v) in extra {
            if !k.eq_ignore_ascii_case("user-agent")
                && !k.eq_ignore_ascii_case("referer")
                && !k.eq_ignore_ascii_case("cookie")
                && !k.eq_ignore_ascii_case("host")
                && !k.eq_ignore_ascii_case("range")
            {
                req = req.header(&k, &v);
            }
        }
    }
    // The body only exists for statuses a player can use; a refusal carries none.
    let res = match req.call() {
        Ok(res) => (res.status().as_u16(), Some(res)),
        Err(ureq::Error::StatusCode(code)) => (code, None),
        Err(e) => return Err(format!("{target}: {e}")),
    };
    Ok(res)
}

fn is_dash_manifest(target: &str, res: &ureq::http::Response<ureq::Body>) -> bool {
    let type_header = res.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
    let lower = target.to_ascii_lowercase();
    type_header.contains("dash") || lower.ends_with(".mpd")
}

fn content_type(res: &ureq::http::Response<ureq::Body>) -> String {
    res.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("application/octet-stream").to_string()
}

fn body_to_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn reply_bytes(client: &mut std::net::TcpStream, status: u16, content_type: &str, body: &[u8]) {
    let head = format!("HTTP/1.1 {status} _\r\nconnection: close\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\r\n", body.len());
    if client.write_all(head.as_bytes()).is_err() {
        return;
    }
    let _ = client.write_all(body);
}

/// One Representation of a segment-timeline MPD, in the shape this converter understands.
struct Track {
    id: String,
    mime: String,
    bandwidth: u64,
    timescale: u64,
    initialization: String,
    media: String,
    start_number: u64,
    /// Every segment's length in timescale units, in order.
    lengths: Vec<u64>,
}

/// Turns a segment-timeline MPD into an HLS master playlist, whose total the player knows
/// without loading anything. Only the simple shape -- one Period, SegmentTemplate with
/// $Number$ and a SegmentTimeline -- converts; anything else passes through untouched.
fn hls_master_playlist(mpd: &str) -> Option<String> {
    if !mpd.contains("<MPD") || mpd.matches("<Period").count() != 1 || !mpd.contains("<SegmentTimeline") {
        return None;
    }
    let tracks = representations(mpd)?;
    if tracks.is_empty() || tracks.iter().any(|t| t.lengths.is_empty() || t.initialization.is_empty()) {
        return None;
    }
    // Every track's templates must resolve, or the whole manifest passes through untouched.
    if tracks.iter().any(|t| template(&t.initialization, t, None).is_none() || template(&t.media, t, Some(t.start_number)).is_none()) {
        return None;
    }
    let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    let audio: Vec<usize> = tracks.iter().enumerate().filter(|(_, t)| t.mime.contains("audio")).map(|(i, _)| i).collect();
    for (n, i) in audio.iter().enumerate() {
        out.push_str(&format!(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"Audio{n}\",DEFAULT={},AUTOSELECT=YES,URI=\"?rep={i}\"\n",
            n == 0,
        ));
    }
    let mut videos: Vec<usize> = tracks.iter().enumerate().filter(|(_, t)| t.mime.contains("video")).map(|(i, _)| i).collect();
    if videos.is_empty() {
        videos = (0..tracks.len()).filter(|i| !audio.contains(i)).collect();
    }
    videos.sort_by_key(|i| std::cmp::Reverse(tracks[*i].bandwidth));
    for i in videos {
        let mut line = format!("#EXT-X-STREAM-INF:BANDWIDTH={}", tracks[i].bandwidth);
        if !audio.is_empty() {
            line.push_str(",AUDIO=\"aud\"");
        }
        out.push_str(&format!("{line}\n?rep={i}\n"));
    }
    if !out.contains("?rep=") {
        return None;
    }
    Some(out)
}

/// The media playlist for one Representation: init segment plus every media segment in order.
fn hls_media_playlist(mpd: &str, rep: usize) -> Option<String> {
    let tracks = representations(mpd)?;
    let track = tracks.get(rep)?;
    let mut out = format!(
        "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:{}\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n",
        track.lengths.iter().max().map_or(1, |d| d.div_ceil(track.timescale)),
        track.start_number,
    );
    let init = template(&track.initialization, track, None)?;
    out.push_str(&format!("#EXT-X-MAP:URI=\"{init}\"\n"));
    let mut number = track.start_number;
    for length in &track.lengths {
        let uri = template(&track.media, track, Some(number))?;
        out.push_str(&format!("#EXTINF:{:.3},\n{uri}\n", *length as f64 / track.timescale as f64));
        number += 1;
    }
    out.push_str("#EXT-X-ENDLIST\n");
    Some(out)
}

/// Substitutes the template's placeholders for one segment; None where it isn't a shape the
/// proxy can serve.
fn template(pattern: &str, track: &Track, number: Option<u64>) -> Option<String> {
    if pattern.contains("$Time") || pattern.contains("$$") {
        return None;
    }
    let mut out = pattern.replace("$RepresentationID$", &track.id);
    out = out.replace("$Bandwidth$", &track.bandwidth.to_string());
    while let Some(start) = out.find("$Number") {
        let end = out[start + 1..].find('$')? + start + 1;
        let raw = &out[start..=end];
        let width = raw
            .strip_suffix('$')
            .and_then(|s| s.strip_prefix("$Number%"))
            .and_then(|f| f.strip_suffix('d'))
            .and_then(|w| w.parse::<usize>().ok());
        let Some(number) = number else { return None };
        let text = match width {
            Some(w) => format!("{number:0w$}"),
            None => number.to_string(),
        };
        out.replace_range(start..=end, &text);
    }
    Some(out)
}

fn representations(mpd: &str) -> Option<Vec<Track>> {
    let mut tracks = vec![];
    let starts: Vec<usize> = mpd.match_indices("<Representation").map(|(i, _)| i).collect();
    for (n, start) in starts.iter().enumerate() {
        let stop = starts
            .get(n + 1)
            .copied()
            .unwrap_or_else(|| mpd.rfind("</Representation>").map_or(mpd.len(), |i| i + "</Representation>".len()));
        let block = &mpd[*start..stop];
        let tag_end = block.find('>')?;
        let tag = &block[..tag_end];
        let id = attr(tag, "id")?;
        let mime = attr(tag, "mimeType").unwrap_or_default();
        let bandwidth = attr(tag, "bandwidth").and_then(|b| b.parse().ok()).unwrap_or(0);
        let template_start = block.find("<SegmentTemplate")?;
        let template_tag = &block[template_start..template_start + block[template_start..].find('>')? + 1];
        let timescale = attr(template_tag, "timescale").and_then(|t| t.parse().ok())?;
        let initialization = attr(template_tag, "initialization").unwrap_or_default();
        let media = attr(template_tag, "media")?;
        let start_number = attr(template_tag, "startNumber").and_then(|s| s.parse().ok()).unwrap_or(1);
        let timeline = block[template_start..].find("<SegmentTimeline")? + template_start;
        let timeline_stop = block[timeline..].find("</SegmentTimeline>")? + timeline;
        let mut lengths = vec![];
        let timeline_body = &block[timeline..timeline_stop];
        for (at, _) in timeline_body.match_indices("<S ") {
            let end = timeline_body[at..].find("/>").map(|e| e + at + 2).unwrap_or(timeline_body.len());
            let s_tag = &timeline_body[at..end];
            let d = attr(s_tag, "d").and_then(|d| d.parse().ok())?;
            let r = attr(s_tag, "r").and_then(|r| r.parse::<u64>().ok()).unwrap_or(0);
            let _ = attr(s_tag, "t"); // segment times only matter for $Time$ templates, which bail later
            for _ in 0..=r {
                lengths.push(d);
            }
        }
        if lengths.is_empty() {
            let d = attr(template_tag, "duration").and_then(|d| d.parse().ok())?;
            lengths.push(d);
        }
        tracks.push(Track { id, mime, bandwidth, timescale, initialization, media, start_number, lengths });
    }
    Some(tracks)
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let pattern = format!("{name}=\"");
    let start = tag.find(&pattern)? + pattern.len();
    let stop = tag[start..].find('"')? + start;
    Some(tag[start..stop].to_string())
}

fn reply(client: &mut std::net::TcpStream, status: u16, res: &mut ureq::http::Response<ureq::Body>) {
    let head = format!("HTTP/1.1 {status} _\r\n{}", passthrough_headers(res));
    if client.write_all(head.as_bytes()).is_err() {
        return;
    }
    let mut reader = res.body_mut().as_reader();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if client.write_all(&buffer[..n]).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn passthrough_headers(res: &ureq::http::Response<ureq::Body>) -> String {
    let keep = ["content-type", "content-length", "content-range", "accept-ranges", "etag", "last-modified"];
    let mut out = String::from("connection: close\r\n");
    for (name, value) in res.headers() {
        if keep.contains(&name.as_str().to_ascii_lowercase().as_str()) {
            out.push_str(&format!("{}: {}\r\n", name.as_str(), value.to_str().unwrap_or("")));
        }
    }
    out.push_str("\r\n");
    out
}

/// An agent that only ever dials IPv4; the site's checks refuse IPv6 clients.
fn agent() -> ureq::Agent {
    use std::sync::OnceLock;
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT
        .get_or_init(|| {
            let config = ureq::config::Config::builder()
                .ip_family(ureq::config::IpFamily::Ipv4Only)
                .timeout_connect(Some(std::time::Duration::from_secs(30)))
                .build();
            ureq::Agent::new_with_config(config)
        })
        .clone()
}

fn www_referer(referer: &str) -> String {
    referer.replacen("://", "://www.", 1)
}

fn host_of(url: &str) -> String {
    url.split("://").nth(1).unwrap_or_default().split(['/', '?', ':']).next().unwrap_or_default().to_string()
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip() {
        for s in ["", "a", "ab", "abc", "abcd", "https://cdn.x:8443/a b?c", "日本語/URL", "Aniyomi/app (mobile)"] {
            assert_eq!(String::from_utf8(un_b64url(&b64url(s.as_bytes()))).unwrap(), s);
        }
    }

    #[test]
    fn player_urls_keep_their_context_through_a_relative_merge() {
        // No cookies, like a site whose check never ran: the empty part must survive too.
        let base = url("https://cdn.x/dir/manifest.mpd", "Aniyomi/app (mobile)", "https://x.example", "");
        let base_path = format!("/{}", base.split_once("127.0.0.1:").unwrap().1.split_once('/').unwrap().1);
        assert!(!base_path.contains("//"), "an empty part must not leave a collapsible //");
        // What a player does with the manifest's relative segment links, after its
        // normalizers have been over the URL.
        let merged = match base_path.replace("//", "/").rsplit_once('/') {
            Some((dir, _)) => format!("{dir}/stream_init0.m4s"),
            None => "/stream_init0.m4s".into(),
        };
        let (host, user_agent, referer, cookies, target) = parse_path(&merged).unwrap();
        assert_eq!(host, "cdn.x");
        assert_eq!(user_agent, "Aniyomi/app (mobile)");
        assert_eq!(referer, "https://x.example");
        assert_eq!(cookies, "");
        assert_eq!(target, "https://cdn.x/dir/stream_init0.m4s");
        // The manifest itself round-trips the same way.
        let (host, _, _, _, target) = parse_path(&base_path).unwrap();
        assert_eq!((host.as_str(), target.as_str()), ("cdn.x", "https://cdn.x/dir/manifest.mpd"));
    }

    #[test]
    fn www_fallback_inserts_the_prefix() {
        assert_eq!(www_referer("https://animeonsen.xyz"), "https://www.animeonsen.xyz");
    }

    #[test]
    fn host_comes_out_of_the_url() {
        assert_eq!(host_of("https://cdn.x:8443/a/b?c"), "cdn.x");
    }

    const SAMPLE_MPD: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT24M43.0S">
	<Period id="0" start="PT0.0S">
		<AdaptationSet id="0" contentType="video">
			<Representation id="0" mimeType="video/mp4" codecs="avc1.4d401f" bandwidth="728725" width="1280">
				<SegmentTemplate timescale="24000" initialization="stream_init$RepresentationID$.m4s" media="$RepresentationID$-seg_$Number%08d$.m4s" startNumber="1">
					<SegmentTimeline>
						<S t="0" d="120120" r="295" />
						<S d="38038" />
					</SegmentTimeline>
				</SegmentTemplate>
			</Representation>
		</AdaptationSet>
		<AdaptationSet id="1" contentType="audio">
			<Representation id="1" mimeType="audio/mp4" codecs="mp4a.40.2" bandwidth="96000">
				<SegmentTemplate timescale="44100" initialization="stream_init$RepresentationID$.m4s" media="$RepresentationID$-seg_$Number%08d$.m4s" startNumber="1">
					<SegmentTimeline>
						<S t="0" d="220530" r="297" />
					</SegmentTimeline>
				</SegmentTemplate>
			</Representation>
		</AdaptationSet>
	</Period>
</MPD>"#;

    #[test]
    fn the_master_lists_both_tracks_and_the_children_list_every_segment() {
        let master = hls_master_playlist(SAMPLE_MPD).unwrap();
        assert!(master.contains("#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"Audio0\",DEFAULT=true,AUTOSELECT=YES,URI=\"?rep=1\""));
        assert!(master.contains("#EXT-X-STREAM-INF:BANDWIDTH=728725,AUDIO=\"aud\"\n?rep=0\n"));
        let video = hls_media_playlist(SAMPLE_MPD, 0).unwrap();
        assert!(video.contains("#EXT-X-MAP:URI=\"stream_init0.m4s\""));
        assert!(video.contains("#EXTINF:5.005,\n0-seg_00000001.m4s"));
        assert!(video.contains("#EXTINF:1.585,\n0-seg_00000297.m4s"), "tail: {}", &video[video.len().saturating_sub(120)..]);
        assert!(video.contains("#EXT-X-ENDLIST"));
        assert!(!video.contains("stream_init1"));
        let audio = hls_media_playlist(SAMPLE_MPD, 1).unwrap();
        assert!(audio.contains("1-seg_00000001.m4s"));
        // The whole playlist sums to the manifest's own duration.
        let total: f64 = video
            .lines()
            .filter_map(|l| l.strip_prefix("#EXTINF:").and_then(|v| v.strip_suffix(',')).and_then(|v| v.parse::<f64>().ok()))
            .sum();
        assert!((total - 1483.065).abs() < 0.01, "total {total}");
    }

    #[test]
    fn manifests_the_proxy_cannot_convert_pass_through() {
        assert!(hls_master_playlist("<MPD><Period/><Period/></MPD>").is_none()); // multi-period
        assert!(hls_master_playlist("no mpd here").is_none());
        assert!(hls_master_playlist(&SAMPLE_MPD.replace("$Number%08d$", "$Time$")).is_none()); // $Time$ templates
    }


    #[test]
    #[ignore = "needs the network and mpv"]
    fn mpv_plays_the_stream() {
        let jar = "/Users/vydhyo/NanoAniyomiSupport/packaging/anime/build/repo/eu.kanade.tachiyomi.animeextension.all.animeonsen-14.7.jar";
        let out = std::process::Command::new("python3")
            .args(["anime_smoke_test.py", jar, "021937501adbb3dfebe278e3d048235e9058c10050ff6622ce3bcb5520524803", "/tmp/nano-anime-test"])
            .current_dir("../host")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let url = text
            .lines()
            .find(|l| l.starts_with("URL "))
            .unwrap_or_else(|| panic!("smoke said: {text} / {}", String::from_utf8_lossy(&out.stderr)))["URL ".len()..]
            .trim()
            .to_string();
        let playable = super::url(&url, "Aniyomi/app (mobile)", "https://animeonsen.xyz", "");
        let ipc = "/tmp/nano-mpv-ipc-test";
        let _ = std::fs::remove_file(ipc);
        let mut mpv = std::process::Command::new("mpv")
            .args(["--vo=null", "--ao=null", "--no-terminal", "--input-ipc-server", ipc, &playable])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn mpv");
        std::thread::sleep(std::time::Duration::from_secs(4));
        let mut stream = std::os::unix::net::UnixStream::connect(ipc).expect("connect to mpv ipc");
        use std::io::{Read as _, Write as _};
        stream.write_all(b"{ \"command\": [\"get_property\", \"duration\"] }\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let mut reply = String::new();
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let _ = stream.read_to_string(&mut reply);
        let _ = stream.write_all(b"{ \"command\": [\"quit\"] }\n");
        let _ = mpv.wait();
        let mut err = String::new();
        let _ = mpv.stderr.take().unwrap().read_to_string(&mut err);
        eprintln!("mpv said: {reply}\n{err}");
        // The duration mpv reports must be the manifest's own, not however much it buffered.
        let seconds: f64 = reply.split("\"data\":").nth(1).unwrap_or("0").trim_end_matches(",\"request_id\":0}").trim().parse().unwrap_or(0.);
        assert!(seconds > 600.0, "duration {seconds}, mpv said {reply}");
    }

    #[test]
    #[ignore = "needs the network"]
    fn serves_a_video_the_extension_headers_would_be_refused_for() {
        // AnimeOnsen's CDN refuses IPv6 and the bare-domain referer the extension sends;
        // through the proxy the manifest still arrives.
        let jar = "/Users/vydhyo/NanoAniyomiSupport/packaging/anime/build/repo/eu.kanade.tachiyomi.animeextension.all.animeonsen-14.7.jar";
        let out = std::process::Command::new("python3")
            .args(["anime_smoke_test.py", jar, "021937501adbb3dfebe278e3d048235e9058c10050ff6622ce3bcb5520524803", "/tmp/nano-anime-test"])
            .current_dir("../host")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let url = text
            .lines()
            .find(|l| l.starts_with("URL "))
            .unwrap_or_else(|| panic!("smoke said: {text} / {}", String::from_utf8_lossy(&out.stderr)))["URL ".len()..]
            .trim()
            .to_string();
        let playable = super::url(&url, "Aniyomi/app (mobile)", "https://animeonsen.xyz", "");
        let port: u16 = playable.split("127.0.0.1:").nth(1).unwrap().split('/').next().unwrap().parse().unwrap();
        let fetch = |path: &str, range: Option<&str>| -> (u16, Vec<u8>) {
            let mut sock = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let range_header = range.map(|r| format!("range: {r}\r\n")).unwrap_or_default();
            sock.write_all(format!("GET {path} HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n{range_header}\r\n").as_bytes()).unwrap();
            let mut raw = Vec::new();
            sock.read_to_end(&mut raw).unwrap();
            let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            let head = String::from_utf8_lossy(&raw[..split]).into_owned();
            (head.split(' ').nth(1).unwrap_or("0").parse().unwrap(), raw[split..].to_vec())
        };
        let base_path = playable.split_once("127.0.0.1:").unwrap().1;
        let base_path = format!("/{}", base_path.split_once('/').unwrap().1);
        // The manifest comes out as an HLS master, whose total duration the player knows
        // before a single segment loads -- ffmpeg's DASH demuxer only ever counts what it
        // has loaded, which made the seekbar's total creep along with playback.
        let (status, body) = fetch(&base_path, None);
        assert_eq!(status, 200);
        assert!(body.starts_with(b"#EXTM3U"), "got {:?}", &body[..60.min(body.len())]);
        let master = String::from_utf8_lossy(&body).into_owned();
        assert!(master.contains("URI=\"?rep=1\""), "audio track missing: {master}");
        // What mpv does next: load the video playlist, then resolve its init segment against
        // the playlist URL and fetch it.
        let (status, body) = fetch(&format!("{base_path}?rep=0"), None);
        assert_eq!(status, 200);
        let child = String::from_utf8_lossy(&body).into_owned();
        assert!(child.contains("#EXT-X-MAP:URI=\"stream_init0.m4s\""));
        assert!(child.contains("#EXT-X-ENDLIST"));
        let segment_path = match base_path.rsplit_once('/') {
            Some((dir, _)) => format!("{dir}/stream_init0.m4s"),
            None => "/stream_init0.m4s".into(),
        };
        let (status, body) = fetch(&segment_path, None);
        assert_eq!(status, 200, "init segment refused");
        assert!(body.len() > 512 && body.starts_with(&[0, 0, 0]), "init segment looks wrong: {} bytes {:?} {:?}", body.len(), &body[..8.min(body.len())], &body[body.len().saturating_sub(8)..]);
        // A range request, the way seeking works, comes back partial.
        let (status, body) = fetch(&segment_path, Some("bytes=0-99"));
        assert_eq!(status, 206);
        assert_eq!(body.len(), 100);
        // The first media segment too, since that is what failed last.
        let media_path = match base_path.rsplit_once('/') {
            Some((dir, _)) => format!("{dir}/0-seg_00000001.m4s"),
            None => "/0-seg_00000001.m4s".into(),
        };
        let (status, body) = fetch(&media_path, None);
        assert_eq!(status, 200, "media segment refused");
        assert!(body.starts_with(&[0, 0, 0, 0x18, b's', b't', b'y', b'p']), "media segment looks wrong: {:?}", &body[..8]);
        // The playlist's segments sum to a full episode; the exact value is the unit test's job.
        let total: f64 = child
            .lines()
            .filter_map(|l| l.strip_prefix("#EXTINF:").and_then(|v| v.strip_suffix(',')).and_then(|v| v.parse::<f64>().ok()))
            .sum();
        assert!(total > 600.0, "total {total}");
        // Subtitle files ride the proxy as well, with the same identity.
        if let Some(sub_url) = text.lines().find(|l| l.starts_with("SUB ")).map(|l| l["SUB ".len()..].trim().to_string()) {
            let sub_path = super::url(&sub_url, "Aniyomi/app (mobile)", "https://animeonsen.xyz", "");
            let sub_path = format!("/{}", sub_path.split_once("127.0.0.1:").unwrap().1.split_once('/').unwrap().1);
            let (status, body) = fetch(&sub_path, None);
            assert_eq!(status, 200, "subtitle refused");
            assert!(!body.is_empty(), "empty subtitle");
        }
    }
}
