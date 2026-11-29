//! The built-in player: libmpv draws into a native view under this screen's video area, with mpv's own controls on top.
//! Nano adds a bar above it, keeps the episode's progress, and marks it watched.

use super::mpv::{Event, Kind, Mpv, Value};
use super::player::Playback;
use super::store::{AnimeStore, Episode, Show};
use super::surface::Surface;
use crate::catalog::small_button;
use crate::{ACCENT_TEXT, LINE, MUTED, TEXT, u};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    AppContext, Context, Entity, EventEmitter, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, canvas, div, rgb,
};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SAVE_EVERY: Duration = Duration::from_secs(5);

pub enum WatchEvent {
    /// The viewer left, or the episode ended.
    Done,
}

pub struct Watch {
    // Declared before the surface: mpv has to be gone before the view it draws into.
    mpv: Arc<Mpv>,
    stop: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
    surface: Rc<Surface>,
    source: String,
    show_url: String,
    title: SharedString,
    episode: Episode,
    store: Entity<AnimeStore>,
    position: f64,
    duration: f64,
    finished: bool,
    error: Option<SharedString>,
    fullscreen: bool,
    saved_at: Instant,
    focus: FocusHandle,
    _task: Task<()>,
}

impl EventEmitter<WatchEvent> for Watch {}

fn start(mpv: &Mpv, surface: &Surface, playback: &Playback, resume: f64, title: &str) -> Result<(), String> {
    let wid = surface.wid().to_string();
    let base = [
        ("wid", wid.as_str()),
        // mpv's own on-screen controls, so seeking, tracks and speed work without rebuilding them here.
        ("osc", "yes"),
        ("input-default-bindings", "yes"),
        ("input-vo-keyboard", "yes"),
        ("cursor-autohide", "1500"),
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
    for (id, name, kind) in [(1, "time-pos", Kind::Double), (2, "duration", Kind::Double), (3, "eof-reached", Kind::Flag), (4, "fullscreen", Kind::Flag)] {
        mpv.observe(id, name, kind)?;
    }
    mpv.command(&["loadfile", &playback.url])
}

impl Watch {
    /// Starts mpv first, so a failure comes back as an error instead of a half-made screen.
    pub fn open(playback: Playback, show: &Show, episode: &Episode, store: Entity<AnimeStore>, window: &mut Window, cx: &mut gpui::App) -> Result<Entity<Self>, String> {
        let surface = Rc::new(Surface::new(window)?);
        let mpv = Arc::new(Mpv::new()?);
        let resume = show.progress.as_ref().filter(|p| p.episode == episode.url && p.position > 0.).map_or(0., |p| p.position);
        let title = format!("{} · {}", show.title, episode.name);
        start(&mpv, &surface, &playback, resume, &title)?;

        let (tx, mut rx) = mpsc::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let (mpv, stop) = (mpv.clone(), stop.clone());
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
            Watch {
                mpv,
                stop,
                reader: Some(reader),
                surface,
                source,
                show_url,
                title: title.into(),
                episode,
                store,
                position: resume,
                duration: 0.,
                finished: false,
                error: None,
                fullscreen: false,
                saved_at: Instant::now(),
                focus,
                _task: task,
            }
        }))
    }

    fn on_event(&mut self, ev: Event, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            Event::Property { name, value } => match (name.as_str(), value) {
                ("time-pos", Value::Double(t)) => {
                    self.position = t;
                    if self.saved_at.elapsed() >= SAVE_EVERY {
                        self.save(cx);
                    }
                }
                ("duration", Value::Double(d)) => self.duration = d,
                ("eof-reached", Value::Flag(true)) => {
                    self.finished = true;
                    self.finish(cx);
                }
                // mpv's own fullscreen button asks for it, and the window is what actually goes fullscreen.
                ("fullscreen", Value::Flag(true)) => {
                    let _ = self.mpv.set("fullscreen", "no");
                    self.toggle_fullscreen(window, cx);
                }
                _ => {}
            },
            Event::EndFile { error: true, .. } => {
                self.error = Some("The video wouldn't play. Try another episode or a different source.".into());
                cx.notify();
            }
            _ => {}
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.saved_at = Instant::now();
        let (source, url, episode, position, duration, finished) = (self.source.clone(), self.show_url.clone(), self.episode.clone(), self.position, self.duration, self.finished);
        self.store.update(cx, |s, cx| s.played(&source, &url, &episode, position, duration, finished, cx));
    }

    /// Saves where it got to and tells the app to close the screen.
    fn finish(&mut self, cx: &mut Context<Self>) {
        self.save(cx);
        cx.emit(WatchEvent::Done);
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
                if self.fullscreen {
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
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.mpv.command(&["quit"]);
        self.mpv.wake();
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

impl Render for Watch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let surface = self.surface.clone();
        let bar = (!self.fullscreen).then(|| {
            div()
                .flex_none()
                .h(u(56.))
                .px(u(20.))
                .flex()
                .items_center()
                .gap_3()
                .border_b_1()
                .border_color(rgb(LINE))
                .child(small_button("watch-back", "Back", false).on_click(cx.listener(|this, _, window, cx| this.leave(window, cx))))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(u(14.))
                        .text_color(rgb(if self.error.is_some() { ACCENT_TEXT } else { TEXT }))
                        .child(self.error.clone().unwrap_or_else(|| self.title.clone())),
                )
                .child(div().text_size(u(12.)).text_color(rgb(MUTED)).child("F for fullscreen"))
                .child(small_button("watch-full", "Fullscreen", false).on_click(cx.listener(|this, _, window, cx| this.toggle_fullscreen(window, cx))))
        });
        div()
            .id("anime-watch")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x000000))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.key(ev, window, cx)))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, window, cx| this.focus.focus(window, cx)))
            .children(bar)
            // The video sits in the native view, which follows this empty area.
            .child(
                canvas(
                    move |bounds, _, _| surface.set_bounds(f32::from(bounds.origin.x), f32::from(bounds.origin.y), f32::from(bounds.size.width), f32::from(bounds.size.height)),
                    |_, _, _, _| {},
                )
                .flex_1()
                .size_full(),
            )
    }
}
