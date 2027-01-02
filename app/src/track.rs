//! MyAnimeList, AniList, Kitsu, MangaUpdates and MangaBaka tracking, with Mihon's tracker ids, statuses and scores so phones read the entries as their own.

use crate::store::{Track, now_ms};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const MAL: i64 = 1;
pub const ANILIST: i64 = 2;
pub const KITSU: i64 = 3;
pub const MANGAUPDATES: i64 = 7;
pub const MANGABAKA: i64 = 11;
pub const TRACKERS: [i64; 5] = [MAL, ANILIST, KITSU, MANGAUPDATES, MANGABAKA];

const MAL_CLIENT: &str = "ec51dd01e909b73bd7873a2e62e742b4";
const ANILIST_CLIENT: &str = "57476";
// Public Native App on MangaBaka (PKCE S256, redirect URI: http://127.0.0.1:47621/mangabaka).
const MANGABAKA_CLIENT: &str = "ioEOMuVxzvSEXhXrjQLkVQnhXQsZymDd";
const MANGABAKA_OAUTH: &str = "https://mangabaka.org/auth/oauth2";
const MANGABAKA_API: &str = "https://api.mangabaka.org/v1";
const MANGABAKA_SCOPES: &str = "library.read library.write offline_access openid";
const USER_AGENT: &str = concat!(
    "Nano/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/SELECT-stupidity-FROM-discord/NanoYomi)"
);
// Kitsu's public app, the same one Mihon signs in with.
const KITSU_CLIENT: &str = "dd031b32d2f56c990b1425efe6c42ad847e7fe3ab46bf1299f05ecd856bdb7dd";
const KITSU_SECRET: &str = "54d7307928f63414defd96399fc31ba847961ceaecef3a5fd93144e960c0e151";
const KITSU_TOKEN: &str = "https://kitsu.app/api/oauth/token";
const KITSU_GRAPHQL: &str = "https://kitsu.app/api/graphql";
const MU: &str = "https://api.mangaupdates.com/v1";
const ANILIST_GRAPHQL: &str = "https://graphql.anilist.co";
/// Where both sites send you after sign-in. Registered with each, so don't change it.
const PORT: u16 = 47621;

/// Statuses MyAnimeList, AniList and Kitsu share, under Mihon's numbers. MangaUpdates numbers its lists differently, see the functions below.
pub const READING: i64 = 1;
pub const COMPLETED: i64 = 2;
pub const ON_HOLD: i64 = 3;
pub const DROPPED: i64 = 4;

#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Login {
    pub access: String,
    pub refresh: String,
    /// When `access` expires, in epoch ms. 0 means unknown (AniList tokens last a year).
    pub expires: i64,
    pub user: String,
    pub user_id: i64,
    /// Account-level rating preference fetched from the tracker (e.g. AniList's `POINT_100`, Kitsu's `advanced`, MangaBaka's `5`).
    pub score_format: String,
}

/// A search result to pick from.
#[derive(Clone, Debug)]
pub struct Found {
    pub id: i64,
    pub title: String,
    pub kind: String,
    pub year: String,
    pub chapters: i64,
    pub url: String,
    /// A small cover's address, empty when the site has none
    pub cover: String,
}

pub fn name(tracker: i64) -> &'static str {
    match tracker {
        MAL => "MyAnimeList",
        ANILIST => "AniList",
        KITSU => "Kitsu",
        MANGAUPDATES => "MangaUpdates",
        MANGABAKA => "MangaBaka",
        _ => "Tracker",
    }
}

pub fn configured(tracker: i64) -> bool {
    match tracker {
        MAL => !MAL_CLIENT.is_empty(),
        ANILIST => !ANILIST_CLIENT.is_empty(),
        MANGABAKA => !MANGABAKA_CLIENT.is_empty(),
        _ => true,
    }
}

/// Kitsu and MangaUpdates sign in with a username and password instead of the browser.
pub fn uses_password(tracker: i64) -> bool {
    matches!(tracker, KITSU | MANGAUPDATES)
}

/// MangaUpdates' reading list is 0, where the others use 0 for unset.
fn reading(tracker: i64) -> i64 {
    if tracker == MANGAUPDATES { 0 } else { READING }
}

fn plan(tracker: i64) -> i64 {
    match tracker {
        MAL => 6,
        MANGAUPDATES => 1,
        _ => 5,
    }
}

fn reread(tracker: i64) -> Option<i64> {
    match tracker {
        MAL => Some(7),
        ANILIST | MANGABAKA => Some(6),
        _ => None,
    }
}

pub fn statuses(tracker: i64) -> Vec<(i64, &'static str)> {
    let (on_hold, dropped) = if tracker == MANGAUPDATES {
        (4, 3)
    } else {
        (ON_HOLD, DROPPED)
    };
    let mut list = vec![
        (reading(tracker), "Reading"),
        (plan(tracker), "Plan to read"),
        (COMPLETED, "Completed"),
        (on_hold, "On hold"),
        (dropped, "Dropped"),
    ];
    list.extend(reread(tracker).map(|s| (s, "Rereading")));
    if tracker == MANGABAKA {
        list.push((7, "Considering"));
    }
    list
}

/// How a tracker lets the user pick a score, matching its site setting and Mihon's stored units.
#[derive(Clone, PartialEq, Debug)]
pub enum ScoreScale {
    /// A small set of discrete labels paired with their stored `Track.score` (index 0 is unrated).
    Chips(Vec<(&'static str, f32)>),
    /// A fine-grained numeric range rendered as a stepper + text input.
    Range {
        min: f32,
        max: f32,
        step: f32,
        /// Multiplier from the displayed value to the stored `Track.score`.
        factor: f32,
        decimals: u8,
    },
}

pub fn score_scale(tracker: i64, format: &str) -> ScoreScale {
    match tracker {
        MAL => ScoreScale::Chips(vec![
            ("–", 0.),
            ("1", 1.),
            ("2", 2.),
            ("3", 3.),
            ("4", 4.),
            ("5", 5.),
            ("6", 6.),
            ("7", 7.),
            ("8", 8.),
            ("9", 9.),
            ("10", 10.),
        ]),
        ANILIST => match format {
            "POINT_100" => ScoreScale::Range {
                min: 1.,
                max: 100.,
                step: 1.,
                factor: 1.,
                decimals: 0,
            },
            "POINT_10_DECIMAL" => ScoreScale::Range {
                min: 0.1,
                max: 10.,
                step: 0.1,
                factor: 10.,
                decimals: 1,
            },
            "POINT_5" => ScoreScale::Chips(vec![
                ("–", 0.),
                ("1 ★", 10.),
                ("2 ★", 30.),
                ("3 ★", 50.),
                ("4 ★", 70.),
                ("5 ★", 90.),
            ]),
            "POINT_3" => ScoreScale::Chips(vec![("–", 0.), ("😦", 35.), ("😐", 60.), ("😊", 85.)]),
            _ => ScoreScale::Chips(vec![
                ("–", 0.),
                ("1", 10.),
                ("2", 20.),
                ("3", 30.),
                ("4", 40.),
                ("5", 50.),
                ("6", 60.),
                ("7", 70.),
                ("8", 80.),
                ("9", 90.),
                ("10", 100.),
            ]),
        },
        KITSU => match format.to_ascii_lowercase().as_str() {
            "simple" => ScoreScale::Chips(vec![
                ("–", 0.),
                ("😡", 2.),
                ("😐", 8.),
                ("😊", 14.),
                ("😀", 20.),
            ]),
            "advanced" => ScoreScale::Range {
                min: 1.,
                max: 10.,
                step: 0.5,
                factor: 2.,
                decimals: 1,
            },
            _ => ScoreScale::Chips(vec![
                ("–", 0.),
                ("0.5 ★", 2.),
                ("1 ★", 4.),
                ("1.5 ★", 6.),
                ("2 ★", 8.),
                ("2.5 ★", 10.),
                ("3 ★", 12.),
                ("3.5 ★", 14.),
                ("4 ★", 16.),
                ("4.5 ★", 18.),
                ("5 ★", 20.),
            ]),
        },
        MANGAUPDATES => ScoreScale::Range {
            min: 1.,
            max: 10.,
            step: 0.1,
            factor: 1.,
            decimals: 1,
        },
        MANGABAKA => match format {
            "1" => ScoreScale::Range {
                min: 1.,
                max: 100.,
                step: 1.,
                factor: 1.,
                decimals: 0,
            },
            "5" => ScoreScale::Range {
                min: 5.,
                max: 100.,
                step: 5.,
                factor: 1.,
                decimals: 0,
            },
            "20" => ScoreScale::Chips(vec![
                ("–", 0.),
                ("20", 20.),
                ("40", 40.),
                ("60", 60.),
                ("80", 80.),
                ("100", 100.),
            ]),
            "25" => ScoreScale::Chips(vec![
                ("–", 0.),
                ("25", 25.),
                ("50", 50.),
                ("75", 75.),
                ("100", 100.),
            ]),
            _ => ScoreScale::Chips(vec![
                ("–", 0.),
                ("10", 10.),
                ("20", 20.),
                ("30", 30.),
                ("40", 40.),
                ("50", 50.),
                ("60", 60.),
                ("70", 70.),
                ("80", 80.),
                ("90", 90.),
                ("100", 100.),
            ]),
        },
        _ => ScoreScale::Chips(vec![
            ("–", 0.),
            ("1", 1.),
            ("2", 2.),
            ("3", 3.),
            ("4", 4.),
            ("5", 5.),
            ("6", 6.),
            ("7", 7.),
            ("8", 8.),
            ("9", 9.),
            ("10", 10.),
        ]),
    }
}

impl ScoreScale {
    /// Index of the active chip for a stored `Track.score`, matching Mihon's bucket boundaries.
    pub fn selected_chip(&self, tracker: i64, stored: f32) -> usize {
        let ScoreScale::Chips(opts) = self else {
            return 0;
        };
        if stored <= 0. {
            return 0;
        }
        if tracker == ANILIST {
            let s = stored.round() as i64;
            return match opts.len() {
                4 => {
                    if s <= 35 {
                        1
                    } else if s <= 60 {
                        2
                    } else {
                        3
                    }
                }
                6 => ((s + 10) / 20).clamp(1, 5) as usize,
                _ => (stored / 10.).round().clamp(1., (opts.len() - 1) as f32) as usize,
            };
        }
        if tracker == KITSU {
            let s = stored.round();
            return opts.iter().rposition(|&(_, v)| v <= s).unwrap_or(0);
        }
        opts.iter()
            .enumerate()
            .skip(1)
            .min_by(|(_, a), (_, b)| (a.1 - stored).abs().total_cmp(&(b.1 - stored).abs()))
            .map_or(0, |(i, _)| i)
    }

    /// Formats a stored score for the range input, or `""` when unrated.
    pub fn format_range(&self, stored: f32) -> String {
        let ScoreScale::Range {
            factor, decimals, ..
        } = *self
        else {
            return String::new();
        };
        if stored <= 0. {
            return String::new();
        }
        let disp = (stored as f64) / (factor as f64);
        format!("{disp:.prec$}", prec = decimals as usize)
    }

    /// Parses user input for a range scale, clamping and snapping to the nearest valid step.
    /// Empty, `"-"`, `"–"`, or `<= 0` clears the score to `0.`. Returns `None` on invalid text.
    pub fn parse_range(&self, text: &str) -> Option<f32> {
        let ScoreScale::Range {
            min,
            max,
            step,
            factor,
            decimals,
        } = *self
        else {
            return None;
        };
        let s = text.trim();
        if s.is_empty() || s == "-" || s == "–" {
            return Some(0.);
        }
        let v: f64 = s.parse().ok()?;
        if !v.is_finite() {
            return None;
        }
        if v <= 0. {
            return Some(0.);
        }
        let (min, max, step, factor) = (min as f64, max as f64, step as f64, factor as f64);
        let steps = ((v.clamp(min, max) - min) / step).round();
        let snapped = (min + steps * step).clamp(min, max);
        Some(round_stored(snapped * factor, factor, decimals))
    }

    /// Moves a range score by one step (`dir = 1` or `-1`). Stepping up from unrated starts at `min`; stepping below `min` clears to `0.`.
    pub fn step_range(&self, stored: f32, dir: i32) -> f32 {
        let ScoreScale::Range {
            min,
            max,
            step,
            factor,
            decimals,
        } = *self
        else {
            return stored;
        };
        let (min, max, step, factor) = (min as f64, max as f64, step as f64, factor as f64);
        if stored <= 0. {
            return if dir > 0 {
                round_stored(min * factor, factor, decimals)
            } else {
                0.
            };
        }
        let cur = (((stored as f64) / factor - min) / step).round();
        let next = cur + dir as f64;
        if next < 0. {
            return 0.;
        }
        let snapped = (min + next * step).clamp(min, max);
        round_stored(snapped * factor, factor, decimals)
    }
}

fn round_stored(raw: f64, factor: f64, decimals: u8) -> f32 {
    let out = if factor > 1. || decimals == 0 {
        raw.round()
    } else {
        let p = 10f64.powi(decimals as i32);
        (raw * p).round() / p
    };
    out as f32
}

/// Moves a track up to chapter `number` the way Mihon does after reading. Never moves it back.
pub fn advance(t: &mut Track, number: f32, now: i64) -> bool {
    if number <= t.last_read {
        return false;
    }
    t.last_read = number;
    if t.status == 0 || t.status == plan(t.tracker) || (t.tracker == MANGABAKA && t.status == 7) {
        t.status = reading(t.tracker);
    }
    if t.status == reading(t.tracker) && t.started == 0 {
        t.started = now;
    }
    if t.total > 0 && number as i64 >= t.total && t.status != COMPLETED {
        t.status = COMPLETED;
        if t.finished == 0 {
            t.finished = now;
        }
    }
    true
}

// Signing in

fn random_hex(bytes: usize) -> Result<String, String> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The site's own search page for a title, which needs no sign-in
pub fn search_url(tracker: i64, title: &str) -> String {
    let page = match tracker {
        MAL => "https://myanimelist.net/manga.php?q=",
        ANILIST => "https://anilist.co/search/manga?search=",
        KITSU => "https://kitsu.app/manga?text=",
        MANGABAKA => "https://mangabaka.org/search?q=",
        _ => "https://www.mangaupdates.com/site/search/result?search=",
    };
    // MyAnimeList refuses queries over 64 characters
    let title: String = title
        .chars()
        .take(if tracker == MAL { 64 } else { usize::MAX })
        .collect();
    format!("{page}{}", encode(&title))
}

/// The one-colour logo, and the site's own colours for hover
pub fn icons(tracker: i64) -> (&'static str, &'static str) {
    match tracker {
        MAL => (
            "icons/tracker-myanimelist.svg",
            "icons/tracker-myanimelist-color.svg",
        ),
        ANILIST => (
            "icons/tracker-anilist.svg",
            "icons/tracker-anilist-color.svg",
        ),
        KITSU => ("icons/tracker-kitsu.svg", "icons/tracker-kitsu-color.svg"),
        MANGABAKA => (
            "icons/tracker-mangabaka.png",
            "icons/tracker-mangabaka-color.png",
        ),
        _ => (
            "icons/tracker-mangaupdates.svg",
            "icons/tracker-mangaupdates-color.svg",
        ),
    }
}

#[cfg(test)]
#[test]
fn search_pages_take_an_encoded_title() {
    assert_eq!(
        search_url(ANILIST, "A & B?"),
        "https://anilist.co/search/manga?search=A%20%26%20B%3F"
    );
    assert!(search_url(MAL, &"a".repeat(90)).ends_with(&format!("q={}", "a".repeat(64))));
}

fn redirect(tracker: i64) -> String {
    match tracker {
        MAL => format!("http://localhost:{PORT}/mal"),
        MANGABAKA => format!("http://127.0.0.1:{PORT}/mangabaka"),
        _ => format!("http://localhost:{PORT}/anilist"),
    }
}

/// Where to send the browser. Pass the result's state and verifier to `finish_login`.
pub fn login_url(tracker: i64) -> Result<(String, String, String), String> {
    let (state, verifier) = (random_hex(16)?, random_hex(48)?);
    let url = if tracker == MAL {
        // PKCE "plain", the only kind MyAnimeList takes.
        format!(
            "https://myanimelist.net/v1/oauth2/authorize?response_type=code&client_id={MAL_CLIENT}&code_challenge={verifier}&code_challenge_method=plain&state={state}&redirect_uri={}",
            encode(&redirect(MAL))
        )
    } else if tracker == MANGABAKA {
        let challenge = pkce_s256(&verifier);
        format!(
            "{MANGABAKA_OAUTH}/authorize?response_type=code&client_id={MANGABAKA_CLIENT}&code_challenge={challenge}&code_challenge_method=S256&scope={}&state={state}&redirect_uri={}",
            encode(MANGABAKA_SCOPES),
            encode(&redirect(MANGABAKA))
        )
    } else {
        format!(
            "https://anilist.co/api/v2/oauth/authorize?client_id={ANILIST_CLIENT}&response_type=token"
        )
    };
    Ok((url, state, verifier))
}

/// Blocks until the browser comes back, then swaps what it brought for a login.
pub fn finish_login(tracker: i64, state: &str, verifier: &str) -> Result<Login, String> {
    let params = wait_for_redirect(tracker)?;
    let get = |k: &str| {
        params
            .iter()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    if !get("error").is_empty() {
        return Err(if get("error") == "access_denied" {
            "Signing in was cancelled.".into()
        } else {
            format!("{} said: {}", name(tracker), get("error"))
        });
    }
    if tracker == MAL {
        if get("state") != state {
            return Err("The sign-in reply didn't match. Try again.".into());
        }
        let v = form(
            "https://myanimelist.net/v1/oauth2/token",
            &[
                ("client_id", MAL_CLIENT),
                ("grant_type", "authorization_code"),
                ("code", &get("code")),
                ("code_verifier", verifier),
                ("redirect_uri", &redirect(MAL)),
            ],
        )?;
        let mut login = tokens(&v)?;
        let me = mal_get(&login, "https://api.myanimelist.net/v2/users/@me", &[])?;
        login.user = me["name"].as_str().unwrap_or_default().to_string();
        login.user_id = me["id"].as_i64().unwrap_or(0);
        Ok(login)
    } else if tracker == MANGABAKA {
        if get("state") != state {
            return Err("The sign-in reply didn't match. Try again.".into());
        }
        let v = form(
            &format!("{MANGABAKA_OAUTH}/token"),
            &[
                ("client_id", MANGABAKA_CLIENT),
                ("grant_type", "authorization_code"),
                ("code", &get("code")),
                ("code_verifier", verifier),
                ("code_challenge_method", "S256"),
                ("redirect_uri", &redirect(MANGABAKA)),
                ("scope", MANGABAKA_SCOPES),
            ],
        )?;
        let mut login = tokens(&v)?;
        let me = mb_get(Some(&login), &format!("{MANGABAKA_API}/my/profile"), &[])?;
        let d = &me["data"];
        login.user = d["nickname"]
            .as_str()
            .or_else(|| d["preferred_username"].as_str())
            .or_else(|| d["id"].as_str())
            .unwrap_or_default()
            .to_string();
        login.score_format = d["rating_steps"]
            .as_i64()
            .map(|n| n.to_string())
            .unwrap_or_default();
        Ok(login)
    } else {
        let mut login = Login {
            access: get("access_token"),
            ..Login::default()
        };
        if login.access.is_empty() {
            return Err("AniList sent no token. Try again.".into());
        }
        let me = graphql(
            ANILIST_GRAPHQL,
            &login,
            "query { Viewer { id name mediaListOptions { scoreFormat } } }",
            json!({}),
        )?;
        login.user = me["Viewer"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        login.user_id = me["Viewer"]["id"].as_i64().unwrap_or(0);
        login.score_format = me["Viewer"]["mediaListOptions"]["scoreFormat"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        Ok(login)
    }
}

/// Serves the redirect page for up to five minutes, on both loopback addresses since "localhost" can mean either.
fn wait_for_redirect(tracker: i64) -> Result<Vec<(String, String)>, String> {
    let listeners: Vec<TcpListener> = ["127.0.0.1", "[::1]"]
        .iter()
        .filter_map(|h| TcpListener::bind(format!("{h}:{PORT}")).ok())
        .collect();
    if listeners.is_empty() {
        return Err(format!(
            "Port {PORT} is busy, so the sign-in can't finish. Close whatever is using it and try again."
        ));
    }
    for l in &listeners {
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
    }
    let deadline = Instant::now() + Duration::from_secs(300);
    while Instant::now() < deadline {
        for l in &listeners {
            let Ok((stream, _)) = l.accept() else {
                continue;
            };
            if let Some(params) = answer(stream, tracker) {
                return Ok(params);
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err("Signing in timed out.".into())
}

/// Answers one browser request. AniList's token sits after a #, which servers never see, so the first visit bounces it back as a query.
fn answer(mut stream: TcpStream, tracker: i64) -> Option<Vec<(String, String)>> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut buf = vec![0u8; 8192];
    let n = stream.read(&mut buf).ok()?;
    let head = String::from_utf8_lossy(&buf[..n]);
    let target = head.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let page = |body: &str| {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let done = "<!doctype html><title>Nano</title><body style=\"font:16px system-ui;padding:40px\">Signed in. You can close this tab and go back to Nano.</body>";
    if tracker == ANILIST && path == "/anilist" {
        let hop = "<!doctype html><title>Nano</title><script>location.replace('/anilist/token?' + location.hash.slice(1))</script>";
        let _ = stream.write_all(page(hop).as_bytes());
        return None;
    }
    let wanted = match tracker {
        MAL => "/mal",
        MANGABAKA => "/mangabaka",
        _ => "/anilist/token",
    };
    if path != wanted {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return None;
    }
    let cancelled = "<!doctype html><title>Nano</title><body style=\"font:16px system-ui;padding:40px\">Not signed in. You can close this tab and try again from Nano.</body>";
    let _ = stream.write_all(
        page(if query.contains("error=") {
            cancelled
        } else {
            done
        })
        .as_bytes(),
    );
    // Not percent-decoded. The tokens and codes these sites send don't need it.
    Some(
        query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

/// Signs in to Kitsu or MangaUpdates with what was typed in Settings.
pub fn password_login(tracker: i64, user: &str, password: &str) -> Result<Login, String> {
    let refused = |e: ureq::Error| match e {
        ureq::Error::StatusCode(400 | 401) if tracker == KITSU => {
            "Kitsu didn't accept that email and password.".to_string()
        }
        ureq::Error::StatusCode(400 | 401) => format!(
            "{} didn't accept that username and password.",
            name(tracker)
        ),
        e => e.to_string(),
    };
    if tracker == KITSU {
        let fields = [
            ("grant_type", "password"),
            ("username", user),
            ("password", password),
            ("client_id", KITSU_CLIENT),
            ("client_secret", KITSU_SECRET),
        ];
        let res = agent()
            .post(KITSU_TOKEN)
            .send_form(fields)
            .map_err(refused)?;
        let mut login = tokens(&read(Ok(res))?)?;
        let me = graphql(
            KITSU_GRAPHQL,
            &login,
            "query { currentAccount { id ratingSystem profile { name } } }",
            json!({}),
        )?;
        login.user = me["currentAccount"]["profile"]["name"]
            .as_str()
            .unwrap_or(user)
            .to_string();
        login.user_id = me["currentAccount"]["id"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        login.score_format = me["currentAccount"]["ratingSystem"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase();
        Ok(login)
    } else {
        let body = json!({ "username": user, "password": password }).to_string();
        let res = agent()
            .put(format!("{MU}/account/login"))
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(refused)?;
        let v = read(Ok(res))?;
        let mut login = Login {
            access: v["context"]["session_token"]
                .as_str()
                .ok_or("MangaUpdates sent no session")?
                .to_string(),
            ..Login::default()
        };
        login.user_id = v["context"]["uid"].as_i64().unwrap_or(0);
        login.user = call(&login, "GET", &format!("{MU}/account/profile"), None)?["username"]
            .as_str()
            .unwrap_or(user)
            .to_string();
        Ok(login)
    }
}

fn tokens(v: &Value) -> Result<Login, String> {
    let access = v["access_token"]
        .as_str()
        .ok_or("No token in the reply")?
        .to_string();
    let expires = match v["expires_in"].as_i64() {
        Some(s) if s > 0 => now_ms() + s * 1000,
        _ => v["expires_at"].as_i64().unwrap_or(0) * 1000,
    };
    Ok(Login {
        access,
        refresh: v["refresh_token"].as_str().unwrap_or_default().to_string(),
        expires,
        ..Login::default()
    })
}

/// Refreshes a token that's about to expire, serialized per tracker so rotating refresh tokens (MangaBaka) are never reused concurrently.
pub fn refresh(tracker: i64, login: &mut Login) -> Result<bool, String> {
    if !matches!(tracker, MAL | KITSU | MANGABAKA)
        || login.expires == 0
        || login.expires > now_ms() + 60_000
    {
        return Ok(false);
    }
    static CACHE: OnceLock<Mutex<HashMap<i64, (String, Login)>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((old, fresh)) = cache.get(&tracker)
        && !login.refresh.is_empty()
        && *old == login.refresh
    {
        login.access = fresh.access.clone();
        login.refresh = fresh.refresh.clone();
        login.expires = fresh.expires;
        return Ok(true);
    }
    let old_refresh = login.refresh.clone();
    let v = match tracker {
        MAL => form(
            "https://myanimelist.net/v1/oauth2/token",
            &[
                ("client_id", MAL_CLIENT),
                ("grant_type", "refresh_token"),
                ("refresh_token", &login.refresh),
            ],
        ),
        MANGABAKA => form(
            &format!("{MANGABAKA_OAUTH}/token"),
            &[
                ("client_id", MANGABAKA_CLIENT),
                ("grant_type", "refresh_token"),
                ("refresh_token", &login.refresh),
                ("redirect_uri", &redirect(MANGABAKA)),
            ],
        ),
        _ => form(
            KITSU_TOKEN,
            &[
                ("client_id", KITSU_CLIENT),
                ("client_secret", KITSU_SECRET),
                ("grant_type", "refresh_token"),
                ("refresh_token", &login.refresh),
            ],
        ),
    }
    .map_err(|_| {
        format!(
            "{} signed you out. Sign in again in Settings.",
            name(tracker)
        )
    })?;
    let fresh = tokens(&v)?;
    login.access = fresh.access;
    if !fresh.refresh.is_empty() {
        login.refresh = fresh.refresh;
    }
    login.expires = fresh.expires;
    if !old_refresh.is_empty() {
        cache.insert(tracker, (old_refresh, login.clone()));
    }
    Ok(true)
}

/// Runs `f` with a fresh sign-in, and hands back any new tokens even when `f` fails
pub fn signed_in<T>(
    tracker: i64,
    mut login: Login,
    f: impl FnOnce(&Login) -> Result<T, String>,
) -> (Option<Login>, Result<T, String>) {
    match refresh(tracker, &mut login) {
        Err(e) => (None, Err(e)),
        Ok(refreshed) => {
            let out = f(&login);
            (refreshed.then_some(login), out)
        }
    }
}

/// Best-effort revocation when signing out.
pub fn revoke(tracker: i64, login: &Login) {
    if tracker == MANGABAKA && !login.refresh.is_empty() && !MANGABAKA_CLIENT.is_empty() {
        let _ = form(
            &format!("{MANGABAKA_OAUTH}/revoke"),
            &[
                ("token", &login.refresh),
                ("token_type_hint", "refresh_token"),
                ("client_id", MANGABAKA_CLIENT),
            ],
        );
    }
}

/// Fetches the user's current rating-scale preference from trackers that support configurable scales.
pub fn fetch_score_format(tracker: i64, login: &Login) -> Result<String, String> {
    match tracker {
        ANILIST => {
            let me = graphql(
                ANILIST_GRAPHQL,
                login,
                "query { Viewer { mediaListOptions { scoreFormat } } }",
                json!({}),
            )?;
            Ok(me["Viewer"]["mediaListOptions"]["scoreFormat"]
                .as_str()
                .unwrap_or_default()
                .to_string())
        }
        KITSU => {
            let me = graphql(
                KITSU_GRAPHQL,
                login,
                "query { currentAccount { ratingSystem } }",
                json!({}),
            )?;
            Ok(me["currentAccount"]["ratingSystem"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase())
        }
        MANGABAKA => {
            let me = mb_get(Some(login), &format!("{MANGABAKA_API}/my/profile"), &[])?;
            Ok(me["data"]["rating_steps"]
                .as_i64()
                .map(|n| n.to_string())
                .unwrap_or_default())
        }
        _ => Ok(String::new()),
    }
}

fn pkce_s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

// HTTP

fn read(res: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Value, String> {
    let mut res = res.map_err(|e| match e {
        ureq::Error::StatusCode(401) => "Signed out. Sign in again in Settings.".to_string(),
        ureq::Error::StatusCode(429) => "Too many requests. Try again in a minute.".to_string(),
        e => e.to_string(),
    })?;
    let text = res.body_mut().read_to_string().map_err(|e| e.to_string())?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .build(),
    )
}

fn form(url: &str, fields: &[(&str, &str)]) -> Result<Value, String> {
    read(agent().post(url).send_form(fields.iter().copied()))
}

fn mal_get(login: &Login, url: &str, query: &[(&str, &str)]) -> Result<Value, String> {
    read(
        agent()
            .get(url)
            .header("Authorization", format!("Bearer {}", login.access))
            .query_pairs(query.iter().copied())
            .call(),
    )
}

/// A JSON request with the sign-in's token.
fn call(login: &Login, method: &str, url: &str, body: Option<Value>) -> Result<Value, String> {
    let auth = format!("Bearer {}", login.access);
    read(match method {
        "GET" => agent().get(url).header("Authorization", &auth).call(),
        "DELETE" => agent().delete(url).header("Authorization", &auth).call(),
        _ => if method == "PUT" {
            agent().put(url)
        } else {
            agent().post(url)
        }
        .header("Authorization", &auth)
        .header("Content-Type", "application/json")
        .send(body.unwrap_or_default().to_string()),
    })
}

fn graphql(endpoint: &str, login: &Login, query: &str, variables: Value) -> Result<Value, String> {
    let body = json!({ "query": query, "variables": variables }).to_string();
    let v = read(
        agent()
            .post(endpoint)
            .header("Authorization", format!("Bearer {}", login.access))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .send(body),
    )?;
    if let Some(e) = v["errors"].as_array().and_then(|a| a.first()) {
        return Err(e["message"]
            .as_str()
            .unwrap_or("The tracker refused that")
            .to_string());
    }
    Ok(v["data"].clone())
}

// Search, link and update

pub fn search(tracker: i64, login: &Login, query: &str) -> Result<Vec<Found>, String> {
    match tracker {
        KITSU => return kitsu_search(login, query),
        MANGAUPDATES => return mu_search(login, query),
        MANGABAKA => return mb_search(query),
        _ => {}
    }
    if tracker == MAL {
        // MyAnimeList refuses queries over 64 characters.
        let q: String = query.chars().take(64).collect();
        let v = mal_get(
            login,
            "https://api.myanimelist.net/v2/manga",
            &[
                ("q", &q),
                ("limit", "30"),
                ("nsfw", "true"),
                (
                    "fields",
                    "id,title,num_chapters,media_type,start_date,main_picture",
                ),
            ],
        )?;
        Ok(v["data"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|d| &d["node"])
            .filter(|n| !n["media_type"].as_str().unwrap_or("").contains("novel"))
            .map(|n| {
                let id = n["id"].as_i64().unwrap_or(0);
                Found {
                    id,
                    title: n["title"].as_str().unwrap_or_default().to_string(),
                    kind: n["media_type"]
                        .as_str()
                        .unwrap_or_default()
                        .replace('_', " "),
                    year: n["start_date"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(4)
                        .collect(),
                    chapters: n["num_chapters"].as_i64().unwrap_or(0),
                    url: format!("https://myanimelist.net/manga/{id}"),
                    cover: n["main_picture"]["medium"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                }
            })
            .collect())
    } else {
        let v = graphql(
            ANILIST_GRAPHQL,
            login,
            "query ($q: String) { Page(perPage: 30) { media(search: $q, type: MANGA, format_not_in: [NOVEL]) { id title { userPreferred } format chapters startDate { year } siteUrl coverImage { medium } } } }",
            json!({ "q": query }),
        )?;
        Ok(v["Page"]["media"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|m| Found {
                id: m["id"].as_i64().unwrap_or(0),
                title: m["title"]["userPreferred"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                kind: m["format"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase()
                    .replace('_', " "),
                year: m["startDate"]["year"]
                    .as_i64()
                    .map(|y| y.to_string())
                    .unwrap_or_default(),
                chapters: m["chapters"].as_i64().unwrap_or(0),
                url: m["siteUrl"].as_str().unwrap_or_default().to_string(),
                cover: m["coverImage"]["medium"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            })
            .collect())
    }
}

/// Links a series to `found`, keeping your entry there or adding one, and catches it up to `read`.
pub fn bind(tracker: i64, login: &Login, found: &Found, read: f32) -> Result<Track, String> {
    let mut t = Track {
        tracker,
        media_id: found.id,
        url: found.url.clone(),
        title: found.title.clone(),
        total: found.chapters,
        ..Track::default()
    };
    let listed = entry(login, &mut t)?.is_some();
    if !listed {
        t.status = plan(tracker);
    }
    if advance(&mut t, read, now_ms()) || !listed {
        send(login, &mut t, listed)?;
    }
    Ok(t)
}

fn entry(login: &Login, t: &mut Track) -> Result<Option<()>, String> {
    match t.tracker {
        KITSU => return kitsu_entry(login, t),
        MANGAUPDATES => return mu_entry(login, t),
        MANGABAKA => return mb_entry(login, t),
        _ => {}
    }
    let listed = if t.tracker == MAL {
        let v = mal_get(
            login,
            &format!("https://api.myanimelist.net/v2/manga/{}", t.media_id),
            &[(
                "fields",
                "num_chapters,my_list_status{start_date,finish_date}",
            )],
        )?;
        let s = &v["my_list_status"];
        s.is_object().then(|| {
            t.status = if s["is_rereading"].as_bool() == Some(true) {
                7
            } else {
                mal_status_from(s["status"].as_str().unwrap_or(""))
            };
            t.last_read = s["num_chapters_read"].as_f64().unwrap_or(0.) as f32;
            t.score = s["score"].as_f64().unwrap_or(0.) as f32;
            t.started = s["start_date"].as_str().map_or(0, ms_of);
            t.finished = s["finish_date"].as_str().map_or(0, ms_of);
        })
    } else {
        let v = graphql(
            ANILIST_GRAPHQL,
            login,
            "query ($u: Int, $m: Int) { Page { mediaList(userId: $u, type: MANGA, mediaId: $m) { id status scoreRaw: score(format: POINT_100) progress private startedAt { year month day } completedAt { year month day } } } }",
            json!({ "u": login.user_id, "m": t.media_id }),
        )?;
        v["Page"]["mediaList"]
            .as_array()
            .and_then(|a| a.first())
            .map(|e| {
                t.library_id = e["id"].as_i64().unwrap_or(0);
                t.status = anilist_status_from(e["status"].as_str().unwrap_or(""));
                t.last_read = e["progress"].as_f64().unwrap_or(0.) as f32;
                t.score = e["scoreRaw"].as_f64().unwrap_or(0.) as f32;
                t.private = e["private"].as_bool().unwrap_or(false);
                t.started = fuzzy_ms(&e["startedAt"]);
                t.finished = fuzzy_ms(&e["completedAt"]);
            })
    };
    Ok(listed)
}

pub type Change = Box<dyn FnOnce(&mut Track) + Send>;

/// Applies `changes` to the site's entry, not the local one.
pub fn update(login: &Login, local: Track, changes: Vec<Change>) -> Result<Track, String> {
    reconcile(
        local,
        changes,
        |t| entry(login, t),
        |t, listed| send(login, t, listed),
    )
}

fn reconcile(
    mut t: Track,
    changes: Vec<Change>,
    entry: impl FnOnce(&mut Track) -> Result<Option<()>, String>,
    send: impl FnOnce(&mut Track, bool) -> Result<(), String>,
) -> Result<Track, String> {
    let listed = entry(&mut t)?.is_some();
    if changes.is_empty() {
        return Ok(t);
    }
    let before = t.clone();
    for change in changes {
        change(&mut t);
    }
    if !listed || t != before {
        send(&mut t, listed)?;
    }
    Ok(t)
}

/// Moves `t` up to an earlier read, keeping its dates.
pub fn catch_up(t: &mut Track, read: &Track) {
    let before = (t.started, t.finished);
    if !advance(t, read.last_read, now_ms()) {
        return;
    }
    if t.started != before.0 && read.started != 0 {
        t.started = read.started;
    }
    if t.finished != before.1 && read.finished != 0 {
        t.finished = read.finished;
    }
}

/// Copies what changed between `before` and `after`.
pub fn repeat_edit(t: &mut Track, before: &Track, after: &Track) {
    if after.status != before.status {
        t.status = after.status;
    }
    if after.last_read != before.last_read {
        t.last_read = after.last_read;
    }
    if after.score != before.score {
        t.score = after.score;
    }
}

/// Some sites need the entry added first.
fn send(login: &Login, t: &mut Track, listed: bool) -> Result<(), String> {
    if !listed {
        match t.tracker {
            MANGABAKA => return mb_add(login, t),
            MANGAUPDATES => {
                call(
                    login,
                    "POST",
                    &format!("{MU}/lists/series"),
                    Some(json!([{ "series": { "id": t.media_id }, "list_id": t.status }])),
                )?;
            }
            _ => t.library_id = 0,
        }
    }
    push(login, t)
}

/// Sends a track's status, progress, score and dates.
fn push(login: &Login, t: &mut Track) -> Result<(), String> {
    match t.tracker {
        KITSU => return kitsu_push(login, t),
        MANGAUPDATES => return mu_push(login, t),
        MANGABAKA => return mb_push(login, t),
        _ => {}
    }
    let date = |ms: i64| {
        if ms == 0 {
            String::new()
        } else {
            crate::manga::ymd(ms)
        }
    };
    if t.tracker == MAL {
        let (started, finished) = (date(t.started), date(t.finished));
        let status = mal_status_to(t.status);
        let rereading = (t.status == 7).to_string();
        let (score, chapters) = (
            (t.score.round() as i64).to_string(),
            (t.last_read as i64).to_string(),
        );
        let mut fields = vec![
            ("status", status),
            ("is_rereading", rereading.as_str()),
            ("score", score.as_str()),
            ("num_chapters_read", chapters.as_str()),
        ];
        if !started.is_empty() {
            fields.push(("start_date", &started));
        }
        if !finished.is_empty() {
            fields.push(("finish_date", &finished));
        }
        let url = format!(
            "https://api.myanimelist.net/v2/manga/{}/my_list_status",
            t.media_id
        );
        let res = agent()
            .put(&url)
            .header("Authorization", format!("Bearer {}", login.access))
            .send_form(fields);
        read(res).map(|_| ())
    } else {
        let fuzzy = |ms: i64| {
            if ms == 0 {
                return json!({ "year": null, "month": null, "day": null });
            }
            let d = date(ms);
            let n = |r: std::ops::Range<usize>| d[r].parse::<i64>().ok();
            json!({ "year": n(0..4), "month": n(5..7), "day": n(8..10) })
        };
        let v = graphql(
            ANILIST_GRAPHQL,
            login,
            "mutation ($m: Int, $p: Int, $s: MediaListStatus, $private: Boolean, $score: Int, $start: FuzzyDateInput, $end: FuzzyDateInput) { SaveMediaListEntry(mediaId: $m, progress: $p, status: $s, private: $private, scoreRaw: $score, startedAt: $start, completedAt: $end) { id } }",
            json!({
                "m": t.media_id, "p": t.last_read as i64, "s": anilist_status_to(t.status), "private": t.private,
                "score": t.score.round() as i64, "start": fuzzy(t.started), "end": fuzzy(t.finished),
            }),
        )?;
        t.library_id = v["SaveMediaListEntry"]["id"]
            .as_i64()
            .unwrap_or(t.library_id);
        Ok(())
    }
}

// Kitsu

const KITSU_STATUSES: [(i64, &str); 5] = [
    (READING, "CURRENT"),
    (5, "PLANNED"),
    (COMPLETED, "COMPLETED"),
    (ON_HOLD, "ON_HOLD"),
    (DROPPED, "DROPPED"),
];

fn kitsu_search(login: &Login, query: &str) -> Result<Vec<Found>, String> {
    let v = graphql(
        KITSU_GRAPHQL,
        login,
        "query ($q: String!) { searchMangaByTitle(title: $q, first: 20) { nodes { id titles { preferred } chapterCount subtype startDate slug posterImage { views(names: \"small\") { url } original { url } } } } }",
        json!({ "q": query }),
    )?;
    Ok(v["searchMangaByTitle"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["subtype"] != "NOVEL")
        .map(|m| Found {
            id: m["id"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
            title: m["titles"]["preferred"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            kind: m["subtype"].as_str().unwrap_or_default().to_lowercase(),
            year: m["startDate"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(4)
                .collect(),
            chapters: m["chapterCount"].as_i64().unwrap_or(0),
            url: format!(
                "https://kitsu.app/manga/{}",
                m["slug"].as_str().unwrap_or_default()
            ),
            cover: m["posterImage"]["views"][0]["url"]
                .as_str()
                .or(m["posterImage"]["original"]["url"].as_str())
                .unwrap_or_default()
                .to_string(),
        })
        .collect())
}

/// Fills `t` from your Kitsu entry, if there is one.
fn kitsu_entry(login: &Login, t: &mut Track) -> Result<Option<()>, String> {
    let v = graphql(
        KITSU_GRAPHQL,
        login,
        "query ($id: ID!) { findMangaById(id: $id) { myLibraryEntry { id private progress rating status startedAt finishedAt } } }",
        json!({ "id": t.media_id.to_string() }),
    )?;
    let e = &v["findMangaById"]["myLibraryEntry"];
    let iso = |v: &Value| v.as_str().map_or(0, |s| ms_of(&s[..s.len().min(10)]));
    Ok(e.is_object().then(|| {
        t.library_id = e["id"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
        t.status = KITSU_STATUSES
            .iter()
            .find(|(_, s)| e["status"] == *s)
            .map_or(5, |(n, _)| *n);
        t.last_read = e["progress"].as_f64().unwrap_or(0.) as f32;
        t.score = e["rating"].as_f64().unwrap_or(0.) as f32;
        t.private = e["private"].as_bool().unwrap_or(false);
        t.started = iso(&e["startedAt"]);
        t.finished = iso(&e["finishedAt"]);
    }))
}

/// Adds the entry first if Kitsu doesn't have it, since adding takes no dates.
fn kitsu_push(login: &Login, t: &mut Track) -> Result<(), String> {
    let status = KITSU_STATUSES
        .iter()
        .find(|(n, _)| *n == t.status)
        .map_or("CURRENT", |(_, s)| *s);
    // Kitsu rates 2 to 20, and null clears it.
    let rating = (t.score >= 2.).then(|| t.score.round() as i64);
    let fail = |v: &Value, op: &str| {
        v["libraryEntry"][op]["errors"][0]["message"]
            .as_str()
            .map(|m| Err(m.to_string()))
    };
    if t.library_id == 0 {
        let v = graphql(
            KITSU_GRAPHQL,
            login,
            "mutation ($m: ID!, $s: LibraryEntryStatusEnum!, $p: Int!, $private: Boolean!, $r: Int) { libraryEntry { create(input: { mediaId: $m, mediaType: MANGA, status: $s, progress: $p, private: $private, rating: $r }) { errors { message } libraryEntry { id } } } }",
            json!({ "m": t.media_id.to_string(), "s": status, "p": t.last_read as i64, "private": t.private, "r": rating }),
        )?;
        fail(&v, "create").unwrap_or(Ok(()))?;
        t.library_id = v["libraryEntry"]["create"]["libraryEntry"]["id"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or("Kitsu didn't add it")?;
    }
    let iso = |ms: i64| {
        if ms == 0 {
            Value::Null
        } else {
            json!(format!("{}T00:00:00Z", crate::manga::ymd(ms)))
        }
    };
    let v = graphql(
        KITSU_GRAPHQL,
        login,
        "mutation ($id: ID!, $s: LibraryEntryStatusEnum!, $p: Int!, $private: Boolean!, $r: Int, $start: ISO8601DateTime, $end: ISO8601DateTime) { libraryEntry { update(input: { id: $id, status: $s, progress: $p, private: $private, rating: $r, startedAt: $start, finishedAt: $end }) { errors { message } } } }",
        json!({ "id": t.library_id.to_string(), "s": status, "p": t.last_read as i64, "private": t.private, "r": rating, "start": iso(t.started), "end": iso(t.finished) }),
    )?;
    fail(&v, "update").unwrap_or(Ok(()))
}

// MangaUpdates

fn mu_search(login: &Login, query: &str) -> Result<Vec<Found>, String> {
    let v = call(
        login,
        "POST",
        &format!("{MU}/series/search"),
        Some(json!({ "search": query, "filter_types": ["drama cd", "novel"] })),
    )?;
    Ok(v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| &r["record"])
        .map(|r| Found {
            id: r["series_id"].as_i64().unwrap_or(0),
            title: unescape(r["title"].as_str().unwrap_or_default()),
            kind: r["type"].as_str().unwrap_or_default().to_lowercase(),
            year: r["year"].as_str().unwrap_or_default().to_string(),
            // MangaUpdates has no chapter total, like in Mihon.
            chapters: 0,
            url: r["url"].as_str().unwrap_or_default().to_string(),
            cover: r["image"]["url"]["thumb"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        })
        .collect())
}

/// None when it isn't listed, not when a request fails.
fn mu_get(login: &Login, url: &str) -> Result<Option<Value>, String> {
    let res = agent()
        .get(url)
        .header("Authorization", format!("Bearer {}", login.access))
        .call();
    match res {
        Err(ureq::Error::StatusCode(c)) if c < 500 && c != 401 && c != 429 => Ok(None),
        other => read(other).map(Some),
    }
}

fn mu_entry(login: &Login, t: &mut Track) -> Result<Option<()>, String> {
    let Some(v) = mu_get(login, &format!("{MU}/lists/series/{}", t.media_id))? else {
        return Ok(None);
    };
    let rating = mu_get(login, &format!("{MU}/series/{}/rating", t.media_id))?;
    t.status = v["list_id"].as_i64().unwrap_or(0);
    t.last_read = v["status"]["chapter"].as_f64().unwrap_or(0.) as f32;
    t.score = rating.and_then(|r| r["rating"].as_f64()).unwrap_or(0.) as f32;
    Ok(Some(()))
}

fn mu_push(login: &Login, t: &mut Track) -> Result<(), String> {
    let entry = json!([{ "series": { "id": t.media_id }, "list_id": t.status, "status": { "chapter": t.last_read as i64 } }]);
    call(
        login,
        "POST",
        &format!("{MU}/lists/series/update"),
        Some(entry),
    )?;
    let url = format!("{MU}/series/{}/rating", t.media_id);
    if t.score > 0. {
        let rating = ((t.score as f64) * 10.).round() / 10.;
        call(login, "PUT", &url, Some(json!({ "rating": rating })))?;
    } else {
        // Fails when there was no rating, which is fine.
        let _ = call(login, "DELETE", &url, None);
    }
    Ok(())
}

/// MangaUpdates titles come HTML-escaped.
fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

// MangaBaka

const MB_STATUSES: [(i64, &str); 7] = [
    (READING, "reading"),
    (COMPLETED, "completed"),
    (ON_HOLD, "paused"),
    (DROPPED, "dropped"),
    (5, "plan_to_read"),
    (6, "rereading"),
    (7, "considering"),
];

fn mb_status_from(s: &str) -> i64 {
    MB_STATUSES
        .iter()
        .find(|(_, name)| *name == s)
        .map_or(5, |(id, _)| *id)
}

fn mb_status_to(s: i64) -> &'static str {
    MB_STATUSES
        .iter()
        .find(|(id, _)| *id == s)
        .map_or("reading", |(_, name)| *name)
}

fn mb_get(login: Option<&Login>, url: &str, query: &[(&str, &str)]) -> Result<Value, String> {
    let mut req = agent()
        .get(url)
        .header("User-Agent", USER_AGENT)
        .query_pairs(query.iter().copied());
    if let Some(l) = login {
        req = req.header("Authorization", format!("Bearer {}", l.access));
    }
    read(req.call())
}

fn mb_found(m: &Value) -> Found {
    let id = m["id"].as_i64().unwrap_or(0);
    let chapters = m["total_chapters"]
        .as_i64()
        .or_else(|| m["total_chapters"].as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0);
    Found {
        id,
        title: m["title"].as_str().unwrap_or_default().to_string(),
        kind: m["type"].as_str().unwrap_or_default().replace('_', " "),
        year: m["published"]["start_date"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(4)
            .collect(),
        chapters,
        url: m["canonical_url"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("https://mangabaka.org/{id}")),
        cover: m["cover"]["x250"]["x1"]
            .as_str()
            .or(m["cover"]["x150"]["x1"].as_str())
            .unwrap_or_default()
            .to_string(),
    }
}

fn mb_search(query: &str) -> Result<Vec<Found>, String> {
    if let Some(id) = query
        .strip_prefix("id:")
        .and_then(|s| s.trim().parse::<i64>().ok())
    {
        let res = agent()
            .get(&format!("{MANGABAKA_API}/series/{id}"))
            .header("User-Agent", USER_AGENT)
            .call();
        return match res {
            Err(ureq::Error::StatusCode(404)) => Ok(vec![]),
            other => {
                let v = read(other)?;
                Ok(v["data"]
                    .is_object()
                    .then(|| mb_found(&v["data"]))
                    .into_iter()
                    .collect())
            }
        };
    }
    let v = mb_get(
        None,
        &format!("{MANGABAKA_API}/series/search"),
        &[("q", query), ("type_not", "novel"), ("limit", "30")],
    )?;
    Ok(v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .map(mb_found)
        .collect())
}

/// Fills `t` from your MangaBaka library, if there is an entry.
fn mb_entry(login: &Login, t: &mut Track) -> Result<Option<()>, String> {
    let res = agent()
        .get(&format!("{MANGABAKA_API}/my/library/{}", t.media_id))
        .header("User-Agent", USER_AGENT)
        .header("Authorization", format!("Bearer {}", login.access))
        .call();
    let v = match res {
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        other => read(other)?,
    };
    let e = &v["data"];
    let iso = |v: &Value| v.as_str().map_or(0, |s| ms_of(&s[..s.len().min(10)]));
    Ok(e.is_object().then(|| {
        t.status = mb_status_from(e["state"].as_str().unwrap_or(""));
        t.last_read = e["progress_chapter"].as_f64().unwrap_or(0.) as f32;
        t.score = e["rating"].as_f64().unwrap_or(0.) as f32;
        t.private = e["is_private"].as_bool().unwrap_or(false);
        t.started = iso(&e["start_date"]);
        t.finished = iso(&e["finish_date"]);
    }))
}

fn mb_body(t: &Track, include_nulls: bool) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("state".into(), json!(mb_status_to(t.status)));
    map.insert("is_private".into(), json!(t.private));
    if t.last_read > 0. {
        // Round to 2 decimals to avoid f32 representation noise like 12.100000381469727.
        let ch = ((t.last_read as f64) * 100.).round() / 100.;
        map.insert("progress_chapter".into(), json!(ch));
    } else if include_nulls {
        map.insert("progress_chapter".into(), Value::Null);
    }
    if t.score > 0. {
        map.insert(
            "rating".into(),
            json!((t.score.round() as i64).clamp(0, 100)),
        );
    } else if include_nulls {
        map.insert("rating".into(), Value::Null);
    }
    if t.started > 0 {
        map.insert("start_date".into(), json!(crate::manga::ymd(t.started)));
    } else if include_nulls {
        map.insert("start_date".into(), Value::Null);
    }
    if t.finished > 0 {
        map.insert("finish_date".into(), json!(crate::manga::ymd(t.finished)));
    } else if include_nulls {
        map.insert("finish_date".into(), Value::Null);
    }
    Value::Object(map)
}

fn mb_add(login: &Login, t: &Track) -> Result<(), String> {
    let url = format!("{MANGABAKA_API}/my/library/{}", t.media_id);
    let body = mb_body(t, false).to_string();
    let res = agent()
        .post(&url)
        .header("User-Agent", USER_AGENT)
        .header("Authorization", format!("Bearer {}", login.access))
        .header("Content-Type", "application/json")
        .send(body);
    read(res).map(|_| ())
}

fn mb_push(login: &Login, t: &mut Track) -> Result<(), String> {
    let url = format!("{MANGABAKA_API}/my/library/{}", t.media_id);
    let body = mb_body(t, true).to_string();
    let res = agent()
        .put(&url)
        .header("User-Agent", USER_AGENT)
        .header("Authorization", format!("Bearer {}", login.access))
        .header("Content-Type", "application/json")
        .send(body);
    match res {
        Err(ureq::Error::StatusCode(404)) => mb_add(login, t),
        other => read(other).map(|_| ()),
    }
}

fn mal_status_from(s: &str) -> i64 {
    match s {
        "reading" => READING,
        "completed" => COMPLETED,
        "on_hold" => ON_HOLD,
        "dropped" => DROPPED,
        _ => plan(MAL),
    }
}

fn mal_status_to(s: i64) -> &'static str {
    match s {
        COMPLETED => "completed",
        ON_HOLD => "on_hold",
        DROPPED => "dropped",
        6 => "plan_to_read",
        _ => "reading",
    }
}

fn anilist_status_from(s: &str) -> i64 {
    match s {
        "CURRENT" => READING,
        "COMPLETED" => COMPLETED,
        "PAUSED" => ON_HOLD,
        "DROPPED" => DROPPED,
        "REPEATING" => 6,
        _ => 5,
    }
}

fn anilist_status_to(s: i64) -> &'static str {
    match s {
        COMPLETED => "COMPLETED",
        ON_HOLD => "PAUSED",
        DROPPED => "DROPPED",
        5 => "PLANNING",
        6 => "REPEATING",
        _ => "CURRENT",
    }
}

/// Days since 1970 for a civil date (Howard Hinnant's days_from_civil).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// "2024-05-01", "2024-05" or "2024" to epoch ms.
fn ms_of(s: &str) -> i64 {
    let mut parts = s.split('-').map(|p| p.parse::<i64>().ok());
    match (
        parts.next().flatten(),
        parts.next().flatten().unwrap_or(1),
        parts.next().flatten().unwrap_or(1),
    ) {
        (Some(y), m, d) => days(y, m, d) * 86_400_000,
        _ => 0,
    }
}

fn fuzzy_ms(v: &Value) -> i64 {
    match v["year"].as_i64() {
        Some(y) => {
            days(
                y,
                v["month"].as_i64().unwrap_or(1),
                v["day"].as_i64().unwrap_or(1),
            ) * 86_400_000
        }
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip() {
        assert_eq!(ms_of("2000-02-29"), 951_782_400_000);
        assert_eq!(crate::manga::ymd(ms_of("2025-11-17")), "2025-11-17");
        assert_eq!(
            fuzzy_ms(&json!({ "year": 2025, "month": 11, "day": 17 })),
            ms_of("2025-11-17")
        );
        assert_eq!(fuzzy_ms(&json!({ "year": null })), 0);
    }

    /// What Nano keeps, and what it sent.
    fn against(
        site: Option<Track>,
        local: Track,
        changes: Vec<Change>,
    ) -> (Track, Option<(Track, bool)>) {
        let mut sent = None;
        let kept = reconcile(
            local,
            changes,
            |t| Ok(site.map(|s| *t = s)),
            |t, listed| {
                sent = Some((t.clone(), listed));
                Ok(())
            },
        );
        (kept.unwrap(), sent)
    }

    fn baka(last_read: f32, score: f32) -> Track {
        Track {
            tracker: MANGABAKA,
            media_id: 5,
            status: READING,
            started: 1,
            last_read,
            score,
            ..Track::default()
        }
    }

    fn read_to(number: f32) -> Change {
        Box::new(move |t| {
            advance(t, number, 9);
        })
    }

    #[test]
    fn changes_keep_what_is_newer_on_the_site() {
        let (site, old) = (baka(50., 80.), baka(10., 0.));
        let (kept, sent) = against(Some(site.clone()), old.clone(), vec![]);
        assert_eq!((kept, sent), (site.clone(), None), "opening only reads");

        let (kept, sent) = against(Some(site.clone()), baka(11., 0.), vec![read_to(11.)]);
        assert_eq!((kept, sent), (site.clone(), None), "never moved back");

        let (kept, sent) = against(Some(site.clone()), baka(51., 0.), vec![read_to(51.)]);
        assert_eq!(kept, baka(51., 80.));
        assert_eq!(sent, Some((kept, true)));

        let rated = baka(10., 90.);
        let (before, after) = (old, rated.clone());
        let edit: Change = Box::new(move |t| repeat_edit(t, &before, &after));
        let (kept, _) = against(Some(site), rated, vec![edit]);
        assert_eq!(kept, baka(50., 90.), "a new score leaves the chapters");
    }

    #[test]
    fn chapters_read_offline_catch_the_site_up_later() {
        let read = Track {
            status: COMPLETED,
            total: 12,
            finished: 7,
            ..baka(12., 0.)
        };
        let later = |site: Track| {
            let read = read.clone();
            against(
                Some(Track { total: 12, ..site }),
                read.clone(),
                vec![Box::new(move |t| catch_up(t, &read))],
            )
        };
        let (kept, sent) = later(baka(10., 80.));
        assert_eq!(
            (kept.last_read, kept.score, kept.status),
            (12., 80., COMPLETED)
        );
        assert_eq!(
            (kept.started, kept.finished),
            (1, 7),
            "the dates it was read"
        );
        assert!(sent.is_some());

        let (kept, sent) = later(baka(20., 80.));
        assert_eq!((kept.last_read, sent), (20., None), "the site moved on");
    }

    #[test]
    fn a_missing_entry_is_only_added_by_a_change() {
        let local = baka(11., 0.);
        let (kept, sent) = against(None, local.clone(), vec![]);
        assert_eq!((kept, sent), (local.clone(), None));
        let (_, sent) = against(None, local.clone(), vec![read_to(11.)]);
        assert_eq!(sent, Some((local, false)));
    }

    #[test]
    fn nothing_is_sent_when_the_site_cannot_be_read() {
        let result = reconcile(
            baka(11., 0.),
            vec![read_to(11.)],
            |_| Err("offline".into()),
            |_, _| panic!("sent old info"),
        );
        assert_eq!(result, Err("offline".into()));
    }

    #[test]
    fn reading_moves_tracks_like_mihon() {
        let mut t = Track {
            tracker: MAL,
            status: 6,
            total: 10,
            ..Track::default()
        };
        assert!(advance(&mut t, 3., 100));
        assert_eq!((t.status, t.last_read, t.started), (READING, 3., 100));
        assert!(!advance(&mut t, 2., 200), "never moves back");
        assert!(advance(&mut t, 10., 300));
        assert_eq!((t.status, t.finished), (COMPLETED, 300));
        assert_eq!(
            score_scale(ANILIST, "POINT_10").selected_chip(ANILIST, 80.),
            8
        );
        assert_eq!(score_scale(KITSU, "regular").selected_chip(KITSU, 14.), 7);
    }

    #[test]
    fn mangaupdates_counts_lists_from_zero() {
        // Wish list is 1 and reading is 0 there.
        let mut t = Track {
            tracker: MANGAUPDATES,
            status: 1,
            ..Track::default()
        };
        assert!(advance(&mut t, 2., 100));
        assert_eq!((t.status, t.started), (0, 100));
        assert_eq!(statuses(MANGAUPDATES).len(), 5, "no rereading");
        assert_eq!(
            unescape("Kaguya-sama: Love Is War &amp; &quot;More&quot;"),
            "Kaguya-sama: Love Is War & \"More\""
        );
    }

    #[test]
    fn pkce_s256_matches_rfc_7636() {
        // RFC 7636 Appendix B test vector.
        assert_eq!(
            pkce_s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn mangabaka_statuses_scores_and_payloads() {
        assert!(configured(MANGABAKA));
        assert_eq!(statuses(MANGABAKA).len(), 7);
        for (id, name) in MB_STATUSES {
            assert_eq!(mb_status_from(name), id);
            assert_eq!(mb_status_to(id), name);
        }

        let mut t = Track {
            tracker: MANGABAKA,
            status: 7,
            total: 10,
            ..Track::default()
        };
        assert!(advance(&mut t, 2.5, 100));
        assert_eq!((t.status, t.last_read, t.started), (READING, 2.5, 100));
        t.score = 90.;
        assert_eq!(
            score_scale(MANGABAKA, "10").selected_chip(MANGABAKA, t.score),
            9
        );

        let create = mb_body(
            &Track {
                tracker: MANGABAKA,
                status: 5,
                ..Track::default()
            },
            false,
        );
        assert_eq!(
            create,
            json!({ "state": "plan_to_read", "is_private": false })
        );

        let update = mb_body(
            &Track {
                tracker: MANGABAKA,
                status: 5,
                ..Track::default()
            },
            true,
        );
        assert_eq!(update["rating"], Value::Null);
        assert_eq!(update["progress_chapter"], Value::Null);
        assert_eq!(update["start_date"], Value::Null);
        assert_eq!(update["finish_date"], Value::Null);

        let populated = mb_body(&t, true);
        assert_eq!(populated["state"], "reading");
        assert_eq!(populated["progress_chapter"], 2.5);
        assert_eq!(populated["rating"], 90);

        let found = mb_found(&json!({
            "id": 377,
            "title": "ONE PIECE",
            "type": "manga",
            "total_chapters": "1200",
            "published": { "start_date": "1997-07-22" },
            "canonical_url": "https://mangabaka.org/manga/377/ONE-PIECE"
        }));
        assert_eq!(
            (
                found.id,
                found.chapters,
                found.year.as_str(),
                found.url.as_str()
            ),
            (
                377,
                1200,
                "1997",
                "https://mangabaka.org/manga/377/ONE-PIECE"
            )
        );

        let (url, state, verifier) = login_url(MANGABAKA).unwrap();
        assert!(url.starts_with("https://mangabaka.org/auth/oauth2/authorize?"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&format!("code_challenge={}", pkce_s256(&verifier))));
        assert!(url.contains(&format!("state={state}")));
        assert!(url.contains(&encode(&redirect(MANGABAKA))));
    }

    #[test]
    fn score_scales_match_each_tracker_and_preference() {
        // MyAnimeList: fixed 0..=10 integer chips.
        let mal = score_scale(MAL, "");
        assert!(matches!(&mal, ScoreScale::Chips(o) if o.len() == 11 && o[10] == ("10", 10.)));
        assert_eq!(mal.selected_chip(MAL, 0.), 0);
        assert_eq!(mal.selected_chip(MAL, 8.), 8);

        // AniList: POINT_100, POINT_10_DECIMAL, POINT_10, POINT_5, POINT_3.
        let al100 = score_scale(ANILIST, "POINT_100");
        assert_eq!(al100.format_range(0.), "");
        assert_eq!(al100.format_range(87.), "87");
        assert_eq!(al100.parse_range("87"), Some(87.));
        assert_eq!(al100.parse_range("150"), Some(100.));
        assert_eq!(al100.parse_range(""), Some(0.));
        assert_eq!(al100.parse_range("0"), Some(0.));
        assert_eq!(al100.parse_range("nope"), None);
        assert_eq!(al100.step_range(0., 1), 1.);
        assert_eq!(al100.step_range(1., -1), 0.);
        assert_eq!(al100.step_range(100., 1), 100.);

        let al10d = score_scale(ANILIST, "POINT_10_DECIMAL");
        assert_eq!(al10d.format_range(85.), "8.5");
        assert_eq!(al10d.format_range(1.), "0.1");
        assert_eq!(al10d.parse_range("8.5"), Some(85.));
        assert_eq!(al10d.parse_range("8.56"), Some(86.));
        assert_eq!(al10d.parse_range("0.0"), Some(0.));
        assert_eq!(al10d.step_range(0., 1), 1.);
        assert_eq!(al10d.step_range(85., 1), 86.);
        assert_eq!(al10d.step_range(1., -1), 0.);

        let al5 = score_scale(ANILIST, "POINT_5");
        assert_eq!(al5.selected_chip(ANILIST, 0.), 0);
        assert_eq!(al5.selected_chip(ANILIST, 1.), 1);
        assert_eq!(al5.selected_chip(ANILIST, 29.), 1);
        assert_eq!(al5.selected_chip(ANILIST, 30.), 2);
        assert_eq!(al5.selected_chip(ANILIST, 50.), 3);
        assert_eq!(al5.selected_chip(ANILIST, 70.), 4);
        assert_eq!(al5.selected_chip(ANILIST, 90.), 5);
        assert_eq!(al5.selected_chip(ANILIST, 100.), 5);

        let al3 = score_scale(ANILIST, "POINT_3");
        assert_eq!(al3.selected_chip(ANILIST, 0.), 0);
        assert_eq!(al3.selected_chip(ANILIST, 35.), 1);
        assert_eq!(al3.selected_chip(ANILIST, 36.), 2);
        assert_eq!(al3.selected_chip(ANILIST, 60.), 2);
        assert_eq!(al3.selected_chip(ANILIST, 61.), 3);

        let al10 = score_scale(ANILIST, "");
        assert_eq!(al10.selected_chip(ANILIST, 0.), 0);
        assert_eq!(al10.selected_chip(ANILIST, 5.), 1);
        assert_eq!(al10.selected_chip(ANILIST, 80.), 8);

        // Kitsu: simple (round-down), regular (half-star round-down), advanced (0.5 steps on 1..10, stored 2..20).
        let ks = score_scale(KITSU, "SIMPLE");
        assert_eq!(ks.selected_chip(KITSU, 0.), 0);
        assert_eq!(ks.selected_chip(KITSU, 1.), 0);
        assert_eq!(ks.selected_chip(KITSU, 7.), 1);
        assert_eq!(ks.selected_chip(KITSU, 8.), 2);
        assert_eq!(ks.selected_chip(KITSU, 13.), 2);
        assert_eq!(ks.selected_chip(KITSU, 14.), 3);
        assert_eq!(ks.selected_chip(KITSU, 20.), 4);

        let kr = score_scale(KITSU, "regular");
        assert_eq!(kr.selected_chip(KITSU, 0.), 0);
        assert_eq!(kr.selected_chip(KITSU, 2.), 1);
        assert_eq!(kr.selected_chip(KITSU, 3.), 1);
        assert_eq!(kr.selected_chip(KITSU, 15.), 7);
        assert_eq!(kr.selected_chip(KITSU, 20.), 10);

        let ka = score_scale(KITSU, "advanced");
        assert_eq!(ka.format_range(15.), "7.5");
        assert_eq!(ka.parse_range("7.5"), Some(15.));
        assert_eq!(ka.parse_range("7.3"), Some(15.));
        assert_eq!(ka.parse_range("7.2"), Some(14.));
        assert_eq!(ka.parse_range("0.5"), Some(2.));
        assert_eq!(ka.step_range(0., 1), 2.);
        assert_eq!(ka.step_range(2., -1), 0.);
        assert_eq!(ka.step_range(14., 1), 15.);
        assert_eq!(ka.step_range(20., 1), 20.);

        // MangaUpdates: 1.0..=10.0 in 0.1 steps.
        let mu = score_scale(MANGAUPDATES, "");
        assert_eq!(mu.format_range(8.6), "8.6");
        assert_eq!(mu.parse_range("8.64"), Some(8.6));
        assert_eq!(mu.parse_range("8.66"), Some(8.7));
        assert_eq!(mu.parse_range("0.4"), Some(1.0));
        assert_eq!(mu.step_range(0., 1), 1.0);
        assert_eq!(mu.step_range(1.0, -1), 0.);
        assert_eq!(mu.step_range(8.6, 1), 8.7);

        // MangaBaka: rating_steps 1, 5, 10, 20, 25.
        let mb1 = score_scale(MANGABAKA, "1");
        assert_eq!(mb1.parse_range("73"), Some(73.));
        let mb5 = score_scale(MANGABAKA, "5");
        assert_eq!(mb5.parse_range("83"), Some(85.));
        assert_eq!(mb5.parse_range("82"), Some(80.));
        assert_eq!(mb5.step_range(0., 1), 5.);
        assert_eq!(mb5.step_range(5., -1), 0.);
        assert_eq!(mb5.step_range(80., 1), 85.);
        let mb20 = score_scale(MANGABAKA, "20");
        assert!(matches!(&mb20, ScoreScale::Chips(o) if o.len() == 6));
        assert_eq!(mb20.selected_chip(MANGABAKA, 55.), 3);
        let mb25 = score_scale(MANGABAKA, "25");
        assert!(matches!(&mb25, ScoreScale::Chips(o) if o.len() == 5));
        assert_eq!(mb25.selected_chip(MANGABAKA, 75.), 3);
    }
}
