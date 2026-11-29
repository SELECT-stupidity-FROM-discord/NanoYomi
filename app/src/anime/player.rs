//! Watching an episode. The host resolves an episode to playable links through the source,
//! exactly like it resolves a chapter to pages, and this hands the best one to a local player.
//! Sites that check the player's fetches get checked once here, through the host, and the
//! resulting cookies and user agent are carried over so the player isn't blocked.

use super::store::{AnimeStore, Episode, Show};
use crate::{Source, call};
use serde_json::{Value, json};
use std::process::Command;
use std::sync::Arc;

#[cfg(target_os = "macos")]
pub const PLAYERS: &[(&str, &str)] = &[
    ("internal", "Built-in"),
    ("", "Auto"),
    ("mpv", "mpv"),
    ("iina", "IINA"),
    ("vlc", "VLC"),
    ("system", "System"),
    ("custom", "Custom"),
];

#[cfg(not(target_os = "macos"))]
pub const PLAYERS: &[(&str, &str)] = &[
    ("internal", "Built-in"),
    ("", "Auto"),
    ("mpv", "mpv"),
    ("vlc", "VLC"),
    ("system", "System"),
    ("custom", "Custom"),
];

/// What the built-in player needs to start an episode.
pub struct Playback {
    pub url: String,
    /// libmpv options, from the source's subtitle and audio tracks and its own mpv arguments.
    pub options: Vec<(String, String)>,
    /// The titles of the playable versions the source offered, like "1080p", and which one this is.
    pub qualities: Vec<String>,
    pub quality: usize,
}

pub enum Played {
    /// A player outside Nano has it.
    External,
    Internal(Playback),
}

/// The built-in player needs libmpv, and a video view this system can make.
pub fn internal_available() -> bool {
    cfg!(target_os = "macos") && super::mpv::available()
}

/// Resolves the episode's videos, notes that it was started, and starts a player.
/// `pick` chooses one of the playable versions by its place in the list, and is for switching quality while watching.
pub async fn play(source: &Source, show: &Show, episode: &Episode, store: &gpui::Entity<AnimeStore>, pick: Option<usize>, cx: &mut gpui::AsyncApp) -> Result<Played, String> {
    let videos = source.call(cx, "videos", json!({ "episode": episode })).await?;
    let list = videos.as_array().ok_or("the source replied with a broken video list")?;
    let is_playable = |v: &&Value| v["videoUrl"].as_str().is_some_and(|u| !u.is_empty() && u != "null");
    let playable: Vec<&Value> = list.iter().filter(is_playable).collect();
    let default = playable.iter().position(|v| v["preferred"].as_bool() == Some(true)).unwrap_or(0);
    let quality = pick.filter(|&i| i < playable.len()).unwrap_or(default);
    let video = *playable.get(quality).ok_or("This episode has no playable video right now.")?;
    let qualities: Vec<String> = playable.iter().enumerate().map(|(i, v)| v["quality"].as_str().filter(|q| !q.is_empty()).map_or_else(|| format!("Version {}", i + 1), str::to_string)).collect();
    let url = video["videoUrl"].as_str().unwrap_or_default().to_string();
    // Starting an episode counts as progress, so History picks it back up. Switching quality isn't a new start.
    if pick.is_none() {
        let (source_id, show_url) = (show.source.clone(), show.url.clone());
        store.update(cx, |s, cx| s.started(&source_id, &show_url, episode, cx));
    }
    let (player_pref, custom_player) = store.read_with(cx, |s, _| (s.prefs().player.clone(), s.prefs().custom_player.clone()));
    launch(video, &url, source.host.clone(), &player_pref, &custom_player, (qualities, quality), cx).await
}

async fn launch(
    video: &Value,
    url: &str,
    host: Arc<crate::host::Host>,
    player_pref: &str,
    custom_player: &str,
    versions: (Vec<String>, usize),
    cx: &mut gpui::AsyncApp,
) -> Result<Played, String> {
    let mut user_agent = String::new();
    let mut referer = String::new();
    let mut header_cookie = String::new();
    let mut extra_headers: Vec<(String, String)> = vec![];
    if let Some(map) = video["headers"].as_object() {
        for (k, val) in map {
            let Some(v) = val.as_str() else { continue };
            if k.eq_ignore_ascii_case("user-agent") {
                user_agent = v.to_string();
            } else if k.eq_ignore_ascii_case("referer") {
                referer = v.to_string();
            } else if k.eq_ignore_ascii_case("cookie") {
                header_cookie = v.to_string();
            } else if !k.eq_ignore_ascii_case("host") {
                extra_headers.push((k.clone(), v.to_string()));
            }
        }
    }
    let is_http = url.starts_with("http://") || url.starts_with("https://");
    if is_http {
        if let Some(solved) = user_agent_for(url) {
            user_agent = solved;
        }
    }
    let host_cookies = if is_http {
        match call(&host, cx, "cookies", json!({ "url": url })).await {
            Ok(Value::Array(list)) => list
                .iter()
                .filter_map(|c| c.as_str().map(str::to_string))
                .collect::<Vec<_>>()
                .join("; "),
            _ => String::new(),
        }
    } else {
        String::new()
    };
    let cookies = match (header_cookie.is_empty(), host_cookies.is_empty()) {
        (true, true) => String::new(),
        (false, true) => header_cookie,
        (true, false) => host_cookies,
        (false, false) => format!("{header_cookie}; {host_cookies}"),
    };

    let playable = if super::torrent::is_torrent(url) {
        let raw = url.to_string();
        cx.background_executor().spawn(async move { super::torrent::stream_url(&raw) }).await?
    } else {
        super::proxy::set_extra_headers(url, extra_headers.clone());
        stream_target(url, &user_agent, &referer, &cookies)
    };

    let mut tracks = vec![];
    let mut subs = 0;
    for (kind, list) in [("sub-file", video["subtitleTracks"].as_array()), ("audio-file", video["audioTracks"].as_array())] {
        if let Some(list) = list {
            for track in list.iter().filter_map(|t| t["url"].as_str().filter(|u| !u.is_empty())) {
                if !extra_headers.is_empty() {
                    super::proxy::set_extra_headers(track, extra_headers.clone());
                }
                let through = stream_target(track, &user_agent, &referer, &cookies);
                tracks.push(format!("--{kind}={through}"));
                if kind == "sub-file" {
                    subs += 1;
                }
            }
        }
    }
    if subs > 0 {
        tracks.push("--sid=1".into());
    }
    if let Some(args) = video["mpvArgs"].as_array() {
        for pair in args {
            if let Some(arr) = pair.as_array() {
                if let (Some(k), Some(v)) = (arr.first().and_then(Value::as_str), arr.get(1).and_then(Value::as_str)) {
                    let key = k.trim_start_matches('-');
                    if !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                        if v.is_empty() {
                            tracks.push(format!("--{key}"));
                        } else {
                            tracks.push(format!("--{key}={v}"));
                        }
                    }
                }
            }
        }
    }

    if player_pref == "internal" {
        if internal_available() {
            let options = tracks
                .iter()
                .filter_map(|t| t.strip_prefix("--"))
                .map(|t| t.split_once('=').map_or_else(|| (t.to_string(), "yes".to_string()), |(k, v)| (k.to_string(), v.to_string())))
                .collect();
            return Ok(Played::Internal(Playback { url: playable, options, qualities: versions.0, quality: versions.1 }));
        }
        eprintln!("built-in player unavailable, using an external one: {}", super::mpv::unavailable_reason().unwrap_or_else(|| "this system has no video view yet".into()));
    }
    let player_pref = if player_pref == "internal" { "" } else { player_pref };
    let players = player_candidates(player_pref, custom_player, &playable, &tracks);
    for (bin, args) in &players {
        if spawn(bin, args.iter().map(|s| s.as_str()).collect()) {
            return Ok(Played::External);
        }
    }
    Err(missing_player_error(player_pref))
}

fn mpv_args(tracks: &[String], playable: &str) -> Vec<String> {
    tracks.iter().cloned().chain([playable.to_string()]).collect()
}

fn iina_args(tracks: &[String], playable: &str) -> Vec<String> {
    let mut args: Vec<String> = tracks
        .iter()
        .filter_map(|t| t.strip_prefix("--").map(|rest| format!("--mpv-{rest}")))
        .collect();
    args.push(playable.to_string());
    args
}

fn vlc_args(tracks: &[String], playable: &str) -> Vec<String> {
    let mut args = vec![playable.to_string()];
    for t in tracks {
        if let Some(sub) = t.strip_prefix("--sub-file=") {
            args.push(format!("--sub-file={sub}"));
        }
    }
    args
}

fn split_command(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn iina_app_installed() -> bool {
    std::path::Path::new("/Applications/IINA.app").exists()
        || std::env::home_dir().is_some_and(|h| h.join("Applications/IINA.app").exists())
}

fn player_candidates(pref: &str, custom: &str, playable: &str, tracks: &[String]) -> Vec<(String, Vec<String>)> {
    let mpv_candidates = || -> Vec<(String, Vec<String>)> {
        let args = mpv_args(tracks, playable);
        if cfg!(target_os = "macos") {
            vec![
                ("mpv".into(), args.clone()),
                ("/Applications/mpv.app/Contents/MacOS/mpv".into(), args),
            ]
        } else if cfg!(target_os = "windows") {
            vec![("mpv.exe".into(), args)]
        } else {
            vec![("mpv".into(), args)]
        }
    };
    let vlc_candidates = || -> Vec<(String, Vec<String>)> {
        let args = vlc_args(tracks, playable);
        if cfg!(target_os = "macos") {
            vec![
                ("/Applications/VLC.app/Contents/MacOS/VLC".into(), args.clone()),
                ("vlc".into(), args),
            ]
        } else if cfg!(target_os = "windows") {
            vec![
                ("vlc.exe".into(), args.clone()),
                (r"C:\Program Files\VideoLAN\VLC\vlc.exe".into(), args),
            ]
        } else {
            vec![("vlc".into(), args)]
        }
    };
    let iina_candidates = || -> Vec<(String, Vec<String>)> {
        let args = iina_args(tracks, playable);
        let mut list = vec![
            ("iina".into(), args.clone()),
            ("/Applications/IINA.app/Contents/MacOS/iina-cli".into(), args),
        ];
        if iina_app_installed() {
            list.push(("open".into(), vec!["-a".into(), "IINA".into(), playable.to_string()]));
        }
        list
    };
    let system_candidate = || -> (String, Vec<String>) {
        if cfg!(target_os = "macos") {
            ("open".into(), vec![playable.to_string()])
        } else if cfg!(target_os = "windows") {
            ("cmd".into(), vec!["/c".into(), "start".into(), "".into(), playable.to_string()])
        } else {
            ("xdg-open".into(), vec![playable.to_string()])
        }
    };

    match pref {
        "mpv" => mpv_candidates(),
        "iina" => iina_candidates(),
        "vlc" => vlc_candidates(),
        "system" => vec![system_candidate()],
        "custom" => {
            let parts = split_command(custom);
            if let Some((bin, rest)) = parts.split_first() {
                let mut replaced = false;
                let mut args: Vec<String> = rest
                    .iter()
                    .map(|a| {
                        if a.contains("{url}") {
                            replaced = true;
                            a.replace("{url}", playable)
                        } else {
                            a.clone()
                        }
                    })
                    .collect();
                if !replaced {
                    args.push(playable.to_string());
                }
                vec![(bin.clone(), args)]
            } else {
                vec![]
            }
        }
        _ => {
            let mut list = mpv_candidates();
            if cfg!(target_os = "macos") {
                list.extend(iina_candidates());
            }
            list.extend(vlc_candidates());
            list.push(system_candidate());
            list
        }
    }
}

fn missing_player_error(pref: &str) -> String {
    match pref {
        "mpv" => "mpv isn't installed or on PATH. Pick another player in Settings.".into(),
        "iina" => "IINA isn't installed. Pick another player in Settings.".into(),
        "vlc" => "VLC isn't installed. Pick another player in Settings.".into(),
        "custom" => "Custom player command is empty or not found. Check Settings → Anime.".into(),
        _ => "Install mpv (or IINA on macOS) to watch episodes".into(),
    }
}

fn stream_target(url: &str, user_agent: &str, referer: &str, cookies: &str) -> String {
    if let Some(path) = url.strip_prefix("file://") {
        return path.to_string();
    }
    if url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:") {
        return url.to_string();
    }
    super::proxy::url(url, user_agent, referer, cookies)
}

/// The user agent that passed this site's check, as the host recorded it. Matches the site and
/// its parents, the way the host picks one for its own requests.
fn user_agent_for(url: &str) -> Option<String> {
    let mut host = url.split("://").nth(1)?.split(['/']).next()?.to_string();
    let text = std::fs::read_to_string(crate::data_dir().join("anime").join("host").join("useragents.txt")).ok()?;
    loop {
        for line in text.lines() {
            if let Some((site, ua)) = line.split_once('\t') {
                if site == host && !ua.is_empty() {
                    return Some(ua.trim().to_string());
                }
            }
        }
        host = host.split_once('.')?.1.to_string();
        if !host.contains('.') {
            return None;
        }
    }
}

/// Starts a player detached, so it outlives Nano. True when the binary exists.
fn spawn(bin: &str, args: Vec<&str>) -> bool {
    let Ok(resolved) = which(bin) else {
        return false;
    };
    match Command::new(resolved).args(args).spawn() {
        Ok(_) => true,
        Err(e) => {
            eprintln!("player: {e}");
            false
        }
    }
}

/// PATH lookup without adding a dependency for one call.
fn which(bin: &str) -> Result<std::path::PathBuf, ()> {
    let p = std::path::PathBuf::from(bin);
    if p.is_file() {
        return Ok(p);
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    #[cfg(target_os = "macos")]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let candidate = std::path::Path::new(dir).join(bin);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_custom_command_with_quotes() {
        assert_eq!(
            split_command(r#""/Applications/My Player.app/bin/play" --flag 'a b' --fast"#),
            vec!["/Applications/My Player.app/bin/play", "--flag", "a b", "--fast"]
        );
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn translates_tracks_for_iina_and_vlc() {
        let tracks = vec![
            "--sub-file=http://127.0.0.1:9/sub.vtt".to_string(),
            "--audio-file=http://127.0.0.1:9/aud.m4a".to_string(),
            "--sid=1".to_string(),
        ];
        assert_eq!(
            iina_args(&tracks, "http://127.0.0.1:9/v.m3u8"),
            vec![
                "--mpv-sub-file=http://127.0.0.1:9/sub.vtt",
                "--mpv-audio-file=http://127.0.0.1:9/aud.m4a",
                "--mpv-sid=1",
                "http://127.0.0.1:9/v.m3u8",
            ]
        );
        assert_eq!(
            vlc_args(&tracks, "http://127.0.0.1:9/v.m3u8"),
            vec![
                "http://127.0.0.1:9/v.m3u8",
                "--sub-file=http://127.0.0.1:9/sub.vtt",
            ]
        );
    }

    #[test]
    fn builds_candidates_per_preference() {
        let tracks = vec!["--sub-file=sub.vtt".to_string()];
        let mpv = player_candidates("mpv", "", "http://x/v.mp4", &tracks);
        assert!(mpv.iter().all(|(b, _)| b.contains("mpv")));
        assert_eq!(mpv[0].1, vec!["--sub-file=sub.vtt", "http://x/v.mp4"]);

        let vlc = player_candidates("vlc", "", "http://x/v.mp4", &tracks);
        assert!(vlc.iter().any(|(b, _)| b.to_ascii_lowercase().contains("vlc")));

        let iina = player_candidates("iina", "", "http://x/v.mp4", &tracks);
        assert_eq!(iina[0].0, "iina");
        assert_eq!(iina[0].1, vec!["--mpv-sub-file=sub.vtt", "http://x/v.mp4"]);

        let sys = player_candidates("system", "", "http://x/v.mp4", &tracks);
        assert_eq!(sys.len(), 1);
        assert_eq!(sys[0].1.last().map(String::as_str), Some("http://x/v.mp4"));

        let custom = player_candidates("custom", "mpv --fs", "http://x/v.mp4", &tracks);
        assert_eq!(custom, vec![("mpv".into(), vec!["--fs".into(), "http://x/v.mp4".into()])]);

        let custom_placeholder = player_candidates("custom", "open -a Custom {url} --extra", "http://x/v.mp4", &tracks);
        assert_eq!(
            custom_placeholder,
            vec![("open".into(), vec!["-a".into(), "Custom".into(), "http://x/v.mp4".into(), "--extra".into()])]
        );

        let empty_custom = player_candidates("custom", "   ", "http://x/v.mp4", &tracks);
        assert!(empty_custom.is_empty());

        let auto = player_candidates("", "", "http://x/v.mp4", &tracks);
        assert!(auto.len() >= 3);
        assert!(auto[0].0.contains("mpv"));
    }
}
