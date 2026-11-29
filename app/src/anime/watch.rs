//! The built-in player: libmpv draws into an OpenGL view over this screen's video area, with mpv's own controls drawn in the picture.
//! Nano adds a bar above it, keeps the episode's progress, and marks it watched.

use super::mpv::{Event, Kind, Mpv, Render, Value};
use super::player::Playback;
use super::store::{AnimeStore, Episode, Show};
use super::surface::{GET_PROC, Surface};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    AppContext, Context, Entity, EventEmitter, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Point, ScrollEvent, SharedString, Styled, Task, Window, canvas, div, px, rgb,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SAVE_EVERY: Duration = Duration::from_secs(5);
/// How long the top bar stays after the mouse last moved.
const BAR_STAYS: Duration = Duration::from_millis(2500);
/// The top bar's height, and how far in its text starts so it clears the window's own buttons.
const BAR_H: f32 = 96.;
/// How many strips make up the fade.
const BANDS: i32 = 28;
const BAR_X: f32 = 92.;
/// The Back button's reach, in the same pixels.
const BACK_W: f32 = 130.;

/// ASS text for the top bar: a fading dark band, the Back button and the title. Sized in the player's own pixels.
fn bar_overlay(title: &str, w: f32, h: f32) -> String {
    let mut out = String::new();
    // Thin bands, dark at the top to clear at the bottom, since ASS has no gradient. Enough of them that no stripe shows.
    for i in 0..BANDS {
        let (y0, y1) = (BAR_H * i as f32 / BANDS as f32, BAR_H * (i + 1) as f32 / BANDS as f32);
        let alpha = 0x4A + ((0xFF - 0x4A) as f32 * (i as f32 / BANDS as f32).powf(0.75)) as i32;
        out += &format!("{{\\an7\\pos(0,0)\\bord0\\shad0\\1c&H000000&\\1a&H{alpha:02X}&\\p1}}m 0 {y0} l {w} {y0} {w} {y1} 0 {y1}{{\\p0}}\n");
    }
    // Braces and backslashes would be read as ASS tags.
    let clean: String = title.chars().map(|c| if matches!(c, '{' | '}' | '\\' | '\n') { ' ' } else { c }).collect();
    let text = BAR_X + 118.;
    out += &format!("{{\\an7\\pos({BAR_X},34)\\fs28\\bord0\\shad1\\1c&HFFFFFF&}}\u{2039}  Back\n");
    out += &format!("{{\\an7\\pos({text},34)\\fs28\\bord0\\shad1\\1c&HFFFFFF&\\1a&H30&\\clip({text},0,{},{h})}}{clean}", (w - 40.).max(text + 1.));
    out
}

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
    /// mpv's renderer, dropped while the GL context is current and before mpv itself.
    render: Option<Render>,
    redraw: mpsc::UnboundedSender<Event>,
    /// Where the video area starts in the window, for turning a mouse position into one in the video.
    origin: Rc<Cell<(f32, f32)>>,
    /// The video area's size, which the top bar is drawn to.
    size: Rc<Cell<(f32, f32)>>,
    /// Set while a redraw is already queued, so a burst of frames doesn't pile up behind a slow one.
    pending: Arc<AtomicBool>,
    /// A frame was dropped because the window was hidden, so draw again when it's back.
    skipped: bool,
    bar_shown: bool,
    /// The pointer is up in the bar's reach, where it stays until the pointer leaves.
    hover_top: bool,
    bar_drawn: (i32, i32),
    last_move: Instant,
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
    _tick: Task<()>,
}

impl EventEmitter<WatchEvent> for Watch {}

fn configure(mpv: &Mpv, playback: &Playback, resume: f64, title: &str) -> Result<(), String> {
    let base = [
        // Nano owns the window and the GL context, and mpv only renders into them.
        ("vo", "libmpv"),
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
    Ok(())
}

impl Watch {
    /// Starts mpv first, so a failure comes back as an error instead of a half-made screen.
    pub fn open(playback: Playback, show: &Show, episode: &Episode, store: Entity<AnimeStore>, window: &mut Window, cx: &mut gpui::App) -> Result<Entity<Self>, String> {
        let surface = Rc::new(Surface::new(window)?);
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
            // The top bar goes away when the mouse has been still for a moment.
            let tick = cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(400)).await;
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
                bar_shown: false,
                hover_top: false,
                bar_drawn: (0, 0),
                last_move: Instant::now(),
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
                _tick: tick,
            }
        }))
    }

    fn on_event(&mut self, ev: Event, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            Event::Redraw => self.draw(),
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
                self.show_bar();
                cx.notify();
            }
            _ => {}
        }
    }

    /// Draws mpv's latest frame, and its controls, into the video view.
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
        // The bar is drawn to the video's size, so it follows a resize.
        let (lw, lh) = self.size.get();
        if self.bar_shown && (lw as i32, lh as i32) != self.bar_drawn {
            self.paint_bar();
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

    fn bar_title(&self) -> String {
        self.error.as_ref().map_or_else(|| self.title.to_string(), |e| e.to_string())
    }

    /// Draws the top bar into the picture, to the size the video area is now.
    fn paint_bar(&mut self) {
        let (w, h) = self.size.get();
        if w <= 0. || h <= 0. {
            return;
        }
        self.bar_drawn = (w as i32, h as i32);
        let _ = self.mpv.command(&["osd-overlay", "1", "ass-events", &bar_overlay(&self.bar_title(), w, h), &format!("{}", w as i32), &format!("{}", h as i32)]);
    }

    fn show_bar(&mut self) {
        self.last_move = Instant::now();
        self.bar_shown = true;
        self.paint_bar();
    }

    fn hide_bar(&mut self) {
        self.bar_shown = false;
        let _ = self.mpv.command(&["osd-overlay", "1", "none", ""]);
    }

    /// Hides the bar once the mouse has rested, unless it's telling you something went wrong. Also redraws after a minimize.
    fn tick(&mut self) {
        if self.skipped && self.surface.visible() {
            self.skipped = false;
            if !self.pending.swap(true, Ordering::AcqRel) {
                let _ = self.redraw.unbounded_send(Event::Redraw);
            }
        }
        if self.bar_shown && self.error.is_none() && !self.hover_top && self.last_move.elapsed() > BAR_STAYS {
            self.hide_bar();
        }
    }

    /// True for a click on the bar's Back button, with the bar showing.
    fn on_back(&self, p: Point<Pixels>) -> bool {
        let (ox, oy) = self.origin.get();
        let (x, y) = (f32::from(p.x) - ox, f32::from(p.y) - oy);
        self.bar_shown && y < BAR_H && x > BAR_X - 12. && x < BAR_X + BACK_W
    }

    /// A position in the window as mpv wants it: real pixels from the video's top-left.
    fn in_video(&self, p: Point<Pixels>) -> (String, String) {
        let (ox, oy) = self.origin.get();
        let s = self.surface.scale();
        let at = |v: Pixels, o: f32| (((f32::from(v) - o) * s).max(0.) as i32).to_string();
        (at(p.x, ox), at(p.y, oy))
    }

    fn mouse(&self, p: Point<Pixels>) {
        let (x, y) = self.in_video(p);
        let _ = self.mpv.command(&["mouse", &x, &y]);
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
        // The whole window is the video. Its top bar is drawn into the picture and shows while the mouse moves.
        div()
            .id("anime-watch")
            .size_full()
            .bg(rgb(0x000000))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.key(ev, window, cx)))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, _| {
                this.mouse(ev.position);
                // The bar belongs to the top edge: it comes when the pointer reaches it and goes when the pointer leaves.
                let y = f32::from(ev.position.y) - this.origin.get().1;
                this.hover_top = y < BAR_H;
                if this.hover_top {
                    if this.bar_shown {
                        this.last_move = Instant::now();
                    } else {
                        this.show_bar();
                    }
                } else if this.bar_shown && this.error.is_none() && y > BAR_H + 24. {
                    this.hide_bar();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.focus.focus(window, cx);
                if this.on_back(ev.position) {
                    this.leave(window, cx);
                    return;
                }
                this.mouse(ev.position);
                let _ = this.mpv.command(&["keydown", "MBTN_LEFT"]);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, _, _| {
                this.mouse(ev.position);
                let _ = this.mpv.command(&["keyup", "MBTN_LEFT"]);
            }))
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, _| {
                let up = ev.delta.pixel_delta(px(1.)).y > px(0.);
                let _ = this.mpv.command(&["keypress", if up { "WHEEL_UP" } else { "WHEEL_DOWN" }]);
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_text_cant_inject_ass_tags() {
        let ass = bar_overlay("Show {\\an9} · Episode 1", 1280., 720.);
        // The fade's bands, the Back button and the title, and the title's own braces and backslash are gone.
        assert_eq!(ass.lines().count(), BANDS as usize + 2);
        let title = ass.lines().last().unwrap().rsplit_once('}').unwrap().1;
        assert_eq!(title, "Show   an9  · Episode 1");
    }
}
