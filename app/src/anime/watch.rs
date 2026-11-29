//! The built-in player: libmpv draws into an OpenGL view over this screen's video area.
//! Nano draws its own controls into that picture (see `controls`), keeps the episode's progress, and marks it watched.

use super::controls::{self, Action, Menu, MenuItem, MenuKind, Rect, State};
use super::mpv::{Event, Kind, Mpv, Render, Value};
use super::player::Playback;
use super::store::{AnimeStore, Episode, Show};
use super::surface::{GET_PROC, Surface};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, AppContext, Context, Entity, EventEmitter, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Point, ScrollEvent, SharedString, Styled, Task, Window, canvas, div, px, rgb,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SAVE_EVERY: Duration = Duration::from_secs(5);
/// How long the controls stay after a key press.
const FLASH: Duration = Duration::from_millis(2500);
/// The speeds the speed menu offers.
const SPEEDS: [f64; 7] = [0.5, 0.75, 1., 1.25, 1.5, 1.75, 2.];

pub enum WatchEvent {
    /// The viewer left, or the episode ended.
    Done,
    /// The viewer asked for the episode after this one, which is named by its address.
    Next(String),
    /// The viewer picked another version of this episode, by its place in the list.
    Quality(usize),
}

/// What a press on the seek bar or volume slider is dragging.
#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Seek,
    Volume,
}

pub struct Watch {
    // Declared before the surface: mpv has to be gone before the view it draws into.
    mpv: Arc<Mpv>,
    stop: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
    surface: Rc<Surface>,
    /// mpv's renderer, dropped while the GL context is current and before mpv itself.
    render: Option<Render>,
    redraw: mpsc::UnboundedSender<Event>,
    /// Where the video area starts in the window, for turning a mouse position into one in the video.
    origin: Rc<Cell<(f32, f32)>>,
    /// The video area's size, which the controls are drawn to.
    size: Rc<Cell<(f32, f32)>>,
    /// Set while a redraw is already queued, so a burst of frames doesn't pile up behind a slow one.
    pending: Arc<AtomicBool>,
    /// A frame was dropped because the window was hidden, so draw again when it's back.
    skipped: bool,
    /// True once playback has started. Until then the video view stays hidden and a loading screen shows.
    ready: bool,

    // What the controls show, and where they can be clicked.
    hover_top: bool,
    hover_bottom: bool,
    hover_seek: Option<f32>,
    flash_until: Option<Instant>,
    menu: Option<Menu>,
    drag: Option<Drag>,
    hits: Vec<(Rect, Action)>,
    shown: (bool, bool),
    drawn: (i32, i32),
    painted_at: Instant,
    paint_due: bool,
    last_move: Instant,
    last_seek: Instant,

    // The player's own state, as mpv reports it.
    position: f64,
    duration: f64,
    buffered: f64,
    paused: bool,
    volume: f64,
    muted: bool,
    speed: f64,

    source: String,
    show_url: String,
    title: SharedString,
    episode: Episode,
    has_next: bool,
    /// The versions of this episode the source offered, and which one is playing.
    qualities: Vec<String>,
    quality: usize,
    /// Subtitle and audio files for a version just switched to, added once it has loaded. True is a subtitle.
    pending_tracks: Vec<(bool, String)>,
    store: Entity<AnimeStore>,
    finished: bool,
    error: Option<SharedString>,
    /// When a message that should fade was shown. Errors from a failed start stay.
    error_at: Option<Instant>,
    fullscreen: bool,
    saved_at: Instant,
    focus: FocusHandle,
    _task: Task<()>,
    _tick: Task<()>,
}

impl EventEmitter<WatchEvent> for Watch {}

fn configure(mpv: &Mpv, playback: &Playback, resume: f64, title: &str) -> Result<(), String> {
    let base = [
        // Nano owns the window and the GL context, and mpv only renders into them.
        ("vo", "libmpv"),
        // Nano draws the controls. mpv's own would sit under them.
        ("osc", "no"),
        ("input-default-bindings", "yes"),
        ("input-vo-keyboard", "yes"),
        // A reader's own mpv.conf and a yt-dlp hook would only get in the way of a video that's already resolved.
        ("config", "no"),
        ("ytdl", "no"),
        ("terminal", "no"),
        ("msg-level", "all=warn"),
        ("keep-open", "yes"),
        ("hwdec", "auto-safe"),
        ("force-media-title", title),
    ];
    for (k, v) in base {
        mpv.option(k, v)?;
    }
    if resume > 5. {
        mpv.option("start", &format!("{resume}"))?;
    }
    for (k, v) in &playback.options {
        // An option libmpv doesn't know shouldn't stop the episode.
        if let Err(e) = mpv.option(k, v) {
            eprintln!("player option: {e}");
        }
    }
    mpv.start()?;
    let watched = [
        (1, "time-pos", Kind::Double),
        (2, "duration", Kind::Double),
        (3, "eof-reached", Kind::Flag),
        (4, "fullscreen", Kind::Flag),
        (5, "pause", Kind::Flag),
        (6, "volume", Kind::Double),
        (7, "mute", Kind::Flag),
        (8, "speed", Kind::Double),
        (9, "demuxer-cache-time", Kind::Double),
    ];
    for (id, name, kind) in watched {
        mpv.observe(id, name, kind)?;
    }
    Ok(())
}

impl Watch {
    /// Starts mpv first, so a failure comes back as an error instead of a half-made screen.
    pub fn open(playback: Playback, show: &Show, episode: &Episode, has_next: bool, store: Entity<AnimeStore>, window: &mut Window, cx: &mut gpui::App) -> Result<Entity<Self>, String> {
        let surface = Rc::new(Surface::new(window)?);
        surface.set_hidden(true);
        let mpv = Arc::new(Mpv::new()?);
        let resume = show.progress.as_ref().filter(|p| p.episode == episode.url && p.position > 0.).map_or(0., |p| p.position);
        let title = format!("{} · {}", show.title, episode.name);
        configure(&mpv, &playback, resume, &title)?;

        let (tx, mut rx) = mpsc::unbounded();
        surface.make_current();
        let pending = Arc::new(AtomicBool::new(false));
        let render = Render::new(&mpv, GET_PROC, {
            let (tx, pending) = (tx.clone(), pending.clone());
            move || {
                if !pending.swap(true, Ordering::AcqRel) {
                    let _ = tx.unbounded_send(Event::Redraw);
                }
            }
        })?;
        mpv.command(&["loadfile", &playback.url])?;
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let (mpv, stop, tx) = (mpv.clone(), stop.clone(), tx.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match mpv.wait(0.25) {
                        Event::Nothing | Event::Other => {}
                        Event::Shutdown => break,
                        ev => {
                            if tx.unbounded_send(ev).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
        };
        let (source, show_url, episode) = (show.source.clone(), show.url.clone(), episode.clone());
        let (qualities, quality) = (playback.qualities.clone(), playback.quality);
        Ok(cx.new(|cx| {
            let task = cx.spawn_in(window, async move |this, cx| {
                while let Some(ev) = rx.next().await {
                    if this.update_in(cx, |this: &mut Watch, window, cx| this.on_event(ev, window, cx)).is_err() {
                        break;
                    }
                }
            });
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            // Hides the controls when they've had their time, and catches up after a minimize.
            let tick = cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                if this.update(cx, |this: &mut Watch, _| this.tick()).is_err() {
                    break;
                }
            });
            Watch {
                mpv,
                stop,
                reader: Some(reader),
                surface,
                render: Some(render),
                redraw: tx,
                origin: Rc::new(Cell::new((0., 0.))),
                size: Rc::new(Cell::new((0., 0.))),
                pending,
                skipped: false,
                ready: false,
                hover_top: false,
                hover_bottom: false,
                hover_seek: None,
                flash_until: None,
                menu: None,
                drag: None,
                hits: vec![],
                shown: (false, false),
                drawn: (0, 0),
                painted_at: Instant::now(),
                paint_due: false,
                last_move: Instant::now(),
                last_seek: Instant::now(),
                position: resume,
                duration: 0.,
                buffered: 0.,
                paused: false,
                volume: 100.,
                muted: false,
                speed: 1.,
                source,
                show_url,
                title: title.into(),
                episode,
                has_next,
                qualities,
                quality,
                pending_tracks: vec![],
                store,
                finished: false,
                error: None,
                error_at: None,
                fullscreen: false,
                saved_at: Instant::now(),
                focus,
                _task: task,
                _tick: tick,
            }
        }))
    }

    fn on_event(&mut self, ev: Event, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            Event::Redraw => self.draw(),
            Event::Property { name, value } => match (name.as_str(), value) {
                ("time-pos", Value::Double(t)) => {
                    if !self.ready {
                        // The first tick means there is a picture, so the video view can come out from behind the loading screen.
                        self.ready = true;
                        self.surface.set_hidden(false);
                        if !self.pending.swap(true, Ordering::AcqRel) {
                            let _ = self.redraw.unbounded_send(Event::Redraw);
                        }
                        cx.notify();
                    }
                    self.position = t;
                    if self.saved_at.elapsed() >= SAVE_EVERY {
                        self.save(cx);
                    }
                    self.paint(false);
                }
                ("duration", Value::Double(d)) => self.duration = d,
                ("demuxer-cache-time", Value::Double(t)) => self.buffered = t,
                ("pause", Value::Flag(p)) => {
                    self.paused = p;
                    self.paint(false);
                }
                ("volume", Value::Double(v)) => {
                    self.volume = v;
                    self.paint(false);
                }
                ("mute", Value::Flag(m)) => {
                    self.muted = m;
                    self.paint(false);
                }
                ("speed", Value::Double(s)) => {
                    self.speed = s;
                    self.paint(false);
                }
                ("eof-reached", Value::Flag(true)) => {
                    self.finished = true;
                    self.finish(cx);
                }
                // A key bound to fullscreen asks for it, and the window is what actually goes fullscreen.
                ("fullscreen", Value::Flag(true)) => {
                    let _ = self.mpv.set("fullscreen", "no");
                    self.toggle_fullscreen(window, cx);
                }
                _ => {}
            },
            Event::FileLoaded => {
                for (is_sub, url) in std::mem::take(&mut self.pending_tracks) {
                    let _ = self.mpv.command(&[if is_sub { "sub-add" } else { "audio-add" }, &url, "select"]);
                }
            }
            Event::EndFile { error: true, .. } => {
                self.error = Some("The video wouldn't play. Try another episode or a different source.".into());
                self.paint(true);
                cx.notify();
            }
            _ => {}
        }
    }

    /// Draws mpv's latest frame, and the controls in it, into the video view.
    fn draw(&mut self) {
        self.pending.store(false, Ordering::Release);
        if self.render.is_none() {
            return;
        }
        self.surface.make_current();
        // A minimized window can't be drawn to without stalling, so frames are taken and dropped until it's back.
        if !self.surface.visible() {
            if let Some(render) = &self.render {
                render.frame_ready();
                render.skip();
            }
            self.skipped = true;
            return;
        }
        // The controls are drawn to the video's size, so they follow a resize.
        let (lw, lh) = self.size.get();
        if (self.shown.0 || self.shown.1) && (lw as i32, lh as i32) != self.drawn {
            self.paint(true);
        }
        let (w, h) = self.surface.pixels();
        if w > 0 && h > 0 {
            if let Some(render) = &self.render {
                render.frame_ready();
                render.draw(0, w, h);
                self.surface.flush();
                render.swapped();
            }
        }
    }

    fn flashing(&self) -> bool {
        self.flash_until.is_some_and(|t| t > Instant::now())
    }

    /// Shows the controls for a moment, as feedback for a key press.
    fn flash(&mut self) {
        self.flash_until = Some(Instant::now() + FLASH);
        self.paint(true);
    }

    /// Puts the controls in the picture, or takes them out, to match what the pointer and the player are doing.
    fn paint(&mut self, force: bool) {
        let (w, h) = self.size.get();
        if w <= 0. || h <= 0. {
            return;
        }
        let top = self.hover_top || self.error.is_some();
        let bottom = self.hover_bottom || self.flashing() || self.menu.is_some() || self.drag.is_some();
        if !top && !bottom {
            if self.shown != (false, false) {
                self.shown = (false, false);
                self.hits.clear();
                let _ = self.mpv.command(&["osd-overlay", "1", "none", ""]);
            }
            return;
        }
        // Frames and progress ticks arrive faster than anyone needs the controls redrawn.
        let gap = if self.drag.is_some() || self.hover_seek.is_some() { 40 } else { 200 };
        if !force && self.shown == (top, bottom) && self.drawn == (w as i32, h as i32) && self.painted_at.elapsed() < Duration::from_millis(gap) {
            self.paint_due = true;
            return;
        }
        let state = State {
            title: self.error.as_ref().map_or_else(|| self.title.to_string(), |e| e.to_string()),
            top,
            bottom,
            position: self.position,
            duration: self.duration,
            buffered: self.buffered,
            paused: self.paused,
            volume: self.volume,
            muted: self.muted,
            speed: self.speed,
            has_next: self.has_next,
            qualities: self.qualities.len() > 1,
            hover: self.hover_seek,
            dragging: self.drag == Some(Drag::Seek),
            menu: self.menu.clone(),
        };
        let layout = controls::layout(&state, w, h);
        if let Err(e) = self.mpv.command(&["osd-overlay", "1", "ass-events", &layout.ass, &format!("{}", w as i32), &format!("{}", h as i32)]) {
            eprintln!("player controls: {e}");
        }
        self.hits = layout.hits;
        self.shown = (top, bottom);
        self.drawn = (w as i32, h as i32);
        self.painted_at = Instant::now();
        self.paint_due = false;
    }

    /// Catches up on a redraw that was held back, drops stale hover, and redraws after a minimize.
    fn tick(&mut self) {
        if self.skipped && self.surface.visible() {
            self.skipped = false;
            if !self.pending.swap(true, Ordering::AcqRel) {
                let _ = self.redraw.unbounded_send(Event::Redraw);
            }
        }
        // No movement for a while means the pointer has probably left the window without saying so.
        if self.menu.is_none() && self.drag.is_none() && self.last_move.elapsed() > Duration::from_secs(4) {
            self.hover_top = false;
            self.hover_bottom = false;
            self.hover_seek = None;
        }
        if self.error_at.is_some_and(|t| t.elapsed() > Duration::from_secs(6)) {
            self.error = None;
            self.error_at = None;
            self.paint(true);
        }
        if self.paint_due || self.shown.1 || self.shown.0 {
            self.paint(false);
        }
    }

    /// A position in the window, in the video area's own pixels.
    fn rel(&self, p: Point<Pixels>) -> (f32, f32) {
        let (ox, oy) = self.origin.get();
        (f32::from(p.x) - ox, f32::from(p.y) - oy)
    }

    /// The control under a point, the topmost first.
    fn hit(&self, x: f32, y: f32) -> Option<(Rect, Action)> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).cloned()
    }

    /// A position as mpv wants it for its own mouse handling: real pixels from the video's top-left.
    fn in_video(&self, x: f32, y: f32) -> (String, String) {
        let s = self.surface.scale();
        (((x * s).max(0.) as i32).to_string(), ((y * s).max(0.) as i32).to_string())
    }

    fn seek_to(&mut self, fraction: f32, exact: bool) {
        if self.duration <= 0. {
            return;
        }
        let secs = format!("{:.2}", self.duration * fraction as f64);
        let mode = if exact { "absolute+exact" } else { "absolute+keyframes" };
        let _ = self.mpv.command(&["seek", &secs, mode]);
        // Show where it's going before mpv has caught up.
        self.position = self.duration * fraction as f64;
        self.last_seek = Instant::now();
    }

    fn set_volume(&mut self, fraction: f32) {
        let v = (fraction * 100.).round();
        let _ = self.mpv.set("volume", &format!("{v}"));
        if self.muted {
            let _ = self.mpv.set("mute", "no");
        }
        self.volume = v as f64;
    }

    /// The audio or subtitle tracks the file has, as menu rows.
    fn tracks(&self, kind: MenuKind) -> Vec<MenuItem> {
        let wanted = if kind == MenuKind::Subtitles { "sub" } else { "audio" };
        let n: usize = self.mpv.get("track-list/count").and_then(|c| c.parse().ok()).unwrap_or(0);
        let mut items = vec![];
        let mut any = false;
        for i in 0..n {
            let get = |field: &str| self.mpv.get(&format!("track-list/{i}/{field}")).filter(|v| !v.is_empty());
            if get("type").as_deref() != Some(wanted) {
                continue;
            }
            let (id, title, lang) = (get("id").unwrap_or_default(), get("title"), get("lang"));
            let selected = get("selected").as_deref() == Some("yes");
            any |= selected;
            let label = match (lang, title) {
                (Some(l), Some(t)) => format!("{}  ·  {t}", l.to_uppercase()),
                (Some(l), None) => l.to_uppercase(),
                (None, Some(t)) => t,
                (None, None) => format!("Track {id}"),
            };
            items.push(MenuItem { label, value: id, selected });
        }
        if kind == MenuKind::Subtitles {
            items.insert(0, MenuItem { label: "Off".into(), value: "no".into(), selected: !any });
        } else if items.is_empty() {
            items.push(MenuItem { label: "No other audio".into(), value: "auto".into(), selected: true });
        }
        items
    }

    fn open_menu(&mut self, kind: MenuKind) {
        if self.menu.as_ref().is_some_and(|m| m.kind == kind) {
            self.menu = None;
        } else {
            let items = match kind {
                MenuKind::Quality => self.qualities.iter().enumerate().map(|(i, q)| MenuItem { label: q.clone(), value: i.to_string(), selected: i == self.quality }).collect(),
                MenuKind::Speed => SPEEDS.iter().map(|&v| MenuItem { label: format!("{v}x"), value: format!("{v}"), selected: (self.speed - v).abs() < 0.01 }).collect(),
                _ => self.tracks(kind),
            };
            self.menu = Some(Menu { kind, items });
        }
        self.paint(true);
    }

    /// Does what a control does when it's clicked.
    fn act(&mut self, action: Action, rect: Rect, x: f32, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Action::Back => self.leave(window, cx),
            Action::PlayPause => {
                let _ = self.mpv.command(&["cycle", "pause"]);
            }
            Action::Mute => {
                let _ = self.mpv.command(&["cycle", "mute"]);
            }
            Action::Next => self.next(cx),
            Action::Fullscreen => self.toggle_fullscreen(window, cx),
            Action::SeekBar => {
                self.drag = Some(Drag::Seek);
                self.seek_to(rect.along(x), false);
            }
            Action::VolumeBar => {
                self.drag = Some(Drag::Volume);
                self.set_volume(rect.along(x));
            }
            Action::OpenMenu(kind) => self.open_menu(kind),
            Action::Pick(MenuKind::Quality, value) => {
                if let Ok(i) = value.parse::<usize>() {
                    if i != self.quality {
                        self.quality = i;
                        cx.emit(WatchEvent::Quality(i));
                    }
                }
                self.menu = None;
            }
            Action::Pick(kind, value) => {
                let property = match kind {
                    MenuKind::Subtitles => "sid",
                    MenuKind::Audio => "aid",
                    MenuKind::Speed | MenuKind::Quality => "speed",
                };
                let _ = self.mpv.set(property, &value);
                self.menu = None;
            }
            Action::Nothing => {}
        }
        self.paint(true);
    }

    fn mouse_moved(&mut self, p: Point<Pixels>) {
        if !self.ready {
            return;
        }
        let (x, y) = self.rel(p);
        let (_, h) = self.size.get();
        if std::env::var_os("NANO_DEBUG_PLAYER").is_some() {
            eprintln!("player pointer: x={x:.0} y={y:.0} size={:?} top={} bottom={}", self.size.get(), y < controls::TOP_H, y > h - controls::BOTTOM_H);
        }
        let (mx, my) = self.in_video(x, y);
        let _ = self.mpv.command(&["mouse", &mx, &my]);
        self.last_move = Instant::now();
        self.hover_top = y < controls::TOP_H;
        self.hover_bottom = y > h - controls::BOTTOM_H;
        let over = self.hit(x, y);
        self.hover_seek = match &over {
            Some((r, Action::SeekBar)) => Some(r.along(x)),
            _ => None,
        };
        match (self.drag, over) {
            (Some(Drag::Seek), _) => {
                if let Some((r, _)) = self.hits.iter().find(|(_, a)| *a == Action::SeekBar).cloned() {
                    self.hover_seek = Some(r.along(x));
                    if self.last_seek.elapsed() > Duration::from_millis(120) {
                        self.seek_to(r.along(x), false);
                    }
                }
            }
            (Some(Drag::Volume), _) => {
                if let Some((r, _)) = self.hits.iter().find(|(_, a)| *a == Action::VolumeBar).cloned() {
                    self.set_volume(r.along(x));
                }
            }
            _ => {}
        }
        self.paint(false);
    }

    fn mouse_pressed(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        if !self.ready {
            return;
        }
        let (x, y) = self.rel(ev.position);
        match self.hit(x, y) {
            Some((rect, action)) => self.act(action, rect, x, window, cx),
            None if self.menu.is_some() => {
                // A click anywhere else puts the menu away.
                self.menu = None;
                self.paint(true);
            }
            None if ev.click_count >= 2 => self.toggle_fullscreen(window, cx),
            None => {
                let _ = self.mpv.command(&["cycle", "pause"]);
            }
        }
    }

    fn mouse_released(&mut self, ev: &MouseUpEvent) {
        let (x, _) = self.rel(ev.position);
        if self.drag == Some(Drag::Seek) {
            // The drag was quick and rough. Land exactly where it was let go.
            if let Some((r, _)) = self.hits.iter().find(|(_, a)| *a == Action::SeekBar).cloned() {
                self.seek_to(r.along(x), true);
            }
        }
        self.drag = None;
        self.paint(true);
    }

    /// The address of the episode being watched, so the app can ask for another version of it.
    pub fn episode_url(&self) -> String {
        self.episode.url.clone()
    }

    /// Plays another version of the same episode from where this one has got to.
    pub fn switch(&mut self, playback: Playback, cx: &mut Context<Self>) {
        self.error = None;
        self.error_at = None;
        self.finished = false;
        self.qualities = playback.qualities;
        self.quality = playback.quality;
        self.pending_tracks.clear();
        for (k, v) in playback.options {
            match k.as_str() {
                "sub-file" => self.pending_tracks.push((true, v)),
                "audio-file" => self.pending_tracks.push((false, v)),
                // Picked when the file has loaded, along with the tracks it was added for.
                "sid" | "aid" => {}
                _ => {
                    let _ = self.mpv.set(&k, &v);
                }
            }
        }
        let start = format!("start={:.2}", self.position);
        let args: Vec<&str> = if self.position > 5. { vec!["loadfile", &playback.url, "replace", "-1", &start] } else { vec!["loadfile", &playback.url, "replace"] };
        if let Err(e) = self.mpv.command(&args) {
            self.error = Some(format!("Couldn't switch version: {e}").into());
            self.error_at = Some(Instant::now());
        }
        self.flash();
        cx.notify();
    }

    /// Shows why a switch didn't happen, over the video that's still playing.
    pub fn fail(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message.into());
        self.error_at = Some(Instant::now());
        self.paint(true);
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.saved_at = Instant::now();
        // Leaving before playback started has nothing to report, and would wipe the progress that was there.
        if self.duration <= 0. {
            return;
        }
        let (source, url, episode, position, duration, finished) = (self.source.clone(), self.show_url.clone(), self.episode.clone(), self.position, self.duration, self.finished);
        self.store.update(cx, |s, cx| s.played(&source, &url, &episode, position, duration, finished, cx));
    }

    /// Saves where it got to and tells the app to close the screen.
    fn finish(&mut self, cx: &mut Context<Self>) {
        self.save(cx);
        cx.emit(WatchEvent::Done);
    }

    fn next(&mut self, cx: &mut Context<Self>) {
        self.save(cx);
        cx.emit(WatchEvent::Next(self.episode.url.clone()));
    }

    fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.toggle_fullscreen();
        self.fullscreen = !self.fullscreen;
        cx.notify();
    }

    /// Leaves fullscreen first, so the window isn't left that way behind the library.
    pub fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.fullscreen {
            window.toggle_fullscreen();
            self.fullscreen = false;
        }
        self.finish(cx);
    }

    fn key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if k.modifiers.platform || k.modifiers.control {
            return;
        }
        match k.key.as_str() {
            "escape" => {
                if self.menu.is_some() {
                    self.menu = None;
                    self.paint(true);
                } else if self.fullscreen {
                    self.toggle_fullscreen(window, cx);
                } else {
                    self.leave(window, cx);
                }
            }
            "f" => self.toggle_fullscreen(window, cx),
            key => {
                // mpv names a few keys differently from GPUI.
                let name = match key {
                    "pageup" => "PGUP",
                    "pagedown" => "PGDWN",
                    "backspace" => "BS",
                    "space" => "SPACE",
                    "enter" => "ENTER",
                    "left" => "LEFT",
                    "right" => "RIGHT",
                    "up" => "UP",
                    "down" => "DOWN",
                    "home" => "HOME",
                    "end" => "END",
                    _ => k.key_char.as_deref().unwrap_or(key),
                };
                let _ = self.mpv.command(&["keypress", name]);
                self.flash();
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The renderer goes first, with its GL context current, or mpv can't shut down.
        self.surface.make_current();
        self.render = None;
        let _ = self.mpv.command(&["quit"]);
        self.mpv.wake();
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

impl gpui::Render for Watch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (surface, origin, size, redraw, pending) = (self.surface.clone(), self.origin.clone(), self.size.clone(), self.redraw.clone(), self.pending.clone());
        // The whole window is the video, and the controls are drawn into the picture.
        div()
            .id("anime-watch")
            .size_full()
            .bg(rgb(0x000000))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.key(ev, window, cx)))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, _| this.mouse_moved(ev.position)))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, window, cx| this.mouse_pressed(ev, window, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, _, _| this.mouse_released(ev)))
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, _| {
                let up = ev.delta.pixel_delta(px(1.)).y > px(0.);
                let _ = this.mpv.command(&["keypress", if up { "WHEEL_UP" } else { "WHEEL_DOWN" }]);
                this.flash();
            }))
            // The video is drawn into a view over this area. The view passes the mouse through, so it arrives here.
            .child(
                canvas(
                    move |bounds, _, _| {
                        let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                        origin.set((x, y));
                        size.set((f32::from(bounds.size.width), f32::from(bounds.size.height)));
                        if surface.set_bounds(x, y, f32::from(bounds.size.width), f32::from(bounds.size.height)) && !pending.swap(true, Ordering::AcqRel) {
                            let _ = redraw.unbounded_send(Event::Redraw);
                        }
                    },
                    |_, _, _, _| {},
                )
                .size_full(),
            )
            // Until playback starts the video view is hidden, and this is what shows in its place.
            .when(!self.ready, |d| {
                let error = self.error.clone();
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .bg(rgb(crate::BG))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(crate::u(18.))
                        .text_color(rgb(crate::TEXT))
                        .when_some(error.clone(), |d, e| d.child(div().max_w(crate::u(520.)).text_center().text_color(rgb(crate::MUTED)).child(e)))
                        .when(error.is_none(), |d| {
                            d.child(
                                gpui::svg()
                                    .path("icons/spinner.svg")
                                    .flex_none()
                                    .size(crate::u(44.))
                                    .text_color(rgb(crate::ACCENT))
                                    .with_animation("watch-spinner", Animation::new(Duration::from_millis(900)).repeat(), |s, t| s.with_transformation(gpui::Transformation::rotate(gpui::radians(t * std::f32::consts::TAU)))),
                            )
                            .child(div().text_color(rgb(crate::MUTED)).child("Loading source…"))
                        })
                        .child(
                            div()
                                .absolute()
                                .top(crate::u(26.))
                                .left(crate::u(controls::BACK_X))
                                .text_color(rgb(crate::BODY))
                                .child("\u{2039}  Back")
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.leave(window, cx);
                                })),
                        ),
                )
            })
    }
}
