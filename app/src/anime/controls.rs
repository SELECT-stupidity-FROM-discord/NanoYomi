//! Nano's player controls, drawn as an ASS overlay into mpv's picture.
//! This is only layout: the player's state goes in, and the overlay text and the clickable areas come out.
//! Everything is in the video area's own pixels, the same ones the mouse is measured in.

use crate::{ACCENT, ACCENT_TEXT, LINE, MUTED, SURFACE, TEXT};

/// How far down the top bar reaches, and how far up the bottom controls do.
pub const TOP_H: f32 = 96.;
pub const BOTTOM_H: f32 = 176.;
/// The top bar's text starts here, to clear the window's own buttons.
pub const BACK_X: f32 = 92.;
const PAD: f32 = 36.;
/// How many strips make up a fade.
const BANDS: i32 = 28;
const FONT: f32 = 24.;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MenuKind {
    Subtitles,
    Audio,
    Speed,
    Quality,
}

#[derive(Clone, PartialEq, Debug)]
pub struct MenuItem {
    pub label: String,
    /// What gets set on mpv when it's picked.
    pub value: String,
    pub selected: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Menu {
    pub kind: MenuKind,
    pub items: Vec<MenuItem>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Action {
    Back,
    PlayPause,
    Next,
    Mute,
    SeekBar,
    VolumeBar,
    Fullscreen,
    OpenMenu(MenuKind),
    Pick(MenuKind, String),
    /// A menu's own panel, which takes the click without doing anything.
    Nothing,
}

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    /// Where `x` falls along the rectangle's width, from 0 to 1.
    pub fn along(&self, x: f32) -> f32 {
        ((x - self.x0) / (self.x1 - self.x0).max(1.)).clamp(0., 1.)
    }
}

pub struct State {
    pub title: String,
    pub top: bool,
    pub bottom: bool,
    pub position: f64,
    pub duration: f64,
    pub buffered: f64,
    pub paused: bool,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub has_next: bool,
    /// The source offered more than one version of the episode.
    pub qualities: bool,
    /// Where along the seek bar the pointer is, while it's over it.
    pub hover: Option<f32>,
    pub dragging: bool,
    pub menu: Option<Menu>,
}

pub struct Layout {
    pub ass: String,
    /// Later entries sit on top, so look from the end.
    pub hits: Vec<(Rect, Action)>,
}

/// ASS wants blue, green, red.
fn bgr(c: u32) -> String {
    format!("{:02X}{:02X}{:02X}", c & 0xFF, (c >> 8) & 0xFF, (c >> 16) & 0xFF)
}

fn clock(seconds: f64) -> String {
    let s = seconds.max(0.) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

fn speed_label(speed: f64) -> String {
    if (speed - speed.round()).abs() < 0.005 { format!("{}x", speed.round() as i32) } else { format!("{speed:.2}").trim_end_matches('0').to_string() + "x" }
}

/// A guess at how wide some text is, for the click area around it.
fn text_w(s: &str, size: f32) -> f32 {
    s.chars().count() as f32 * size * 0.56
}

#[derive(Default)]
struct Ass {
    out: String,
}

impl Ass {
    fn poly(&mut self, points: &[(f32, f32)], color: u32, alpha: u8) {
        let mut path = String::new();
        for (i, (x, y)) in points.iter().enumerate() {
            path += &format!("{} {x:.1} {y:.1} ", if i == 0 { "m" } else if i == 1 { "l" } else { "" });
        }
        self.out += &format!("{{\\an7\\pos(0,0)\\bord0\\shad0\\1c&H{}&\\1a&H{alpha:02X}&\\p1}}{}{{\\p0}}\n", bgr(color), path.trim_end());
    }

    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: u32, alpha: u8) {
        self.poly(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)], color, alpha);
    }

    /// A rectangle with rounded corners, and optionally a thin outline.
    fn rrect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, color: u32, alpha: u8, outline: Option<u32>) {
        let r = r.min((x1 - x0) / 2.).min((y1 - y0) / 2.);
        let k = r * (1. - 0.5523);
        let path = format!(
            "m {:.1} {:.1} l {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1} l {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1} l {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1} l {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1}",
            x0 + r, y0, x1 - r, y0, x1 - k, y0, x1, y0 + k, x1, y0 + r,
            x1, y1 - r, x1, y1 - k, x1 - k, y1, x1 - r, y1,
            x0 + r, y1, x0 + k, y1, x0, y1 - k, x0, y1 - r,
            x0, y0 + r, x0, y0 + k, x0 + k, y0, x0 + r, y0,
        );
        let border = outline.map_or("\\bord0".to_string(), |c| format!("\\bord1\\3c&H{}&\\3a&H50&", bgr(c)));
        self.out += &format!("{{\\an7\\pos(0,0)\\shad0{border}\\1c&H{}&\\1a&H{alpha:02X}&\\p1}}{path}{{\\p0}}\n", bgr(color));
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, color: u32) {
        let k = r * 0.5523;
        self.out += &format!(
            "{{\\an7\\pos(0,0)\\bord0\\shad0\\1c&H{}&\\p1}}m {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1}{{\\p0}}\n",
            bgr(color),
            cx + r, cy, cx + r, cy + k, cx + k, cy + r, cx, cy + r,
            cx - k, cy + r, cx - r, cy + k, cx - r, cy,
            cx - r, cy - k, cx - k, cy - r, cx, cy - r,
            cx + k, cy - r, cx + r, cy - k, cx + r, cy,
        );
    }

    /// `anchor` is the ASS alignment: 4 is left middle, 5 centre, 6 right middle.
    fn text(&mut self, x: f32, y: f32, anchor: u8, size: f32, color: u32, alpha: u8, s: &str) {
        // Braces and backslashes would be read as ASS tags.
        let clean: String = s.chars().map(|c| if matches!(c, '{' | '}' | '\\' | '\n') { ' ' } else { c }).collect();
        self.out += &format!("{{\\an{anchor}\\pos({x:.1},{y:.1})\\fs{size}\\bord0\\shad1\\1c&H{}&\\1a&H{alpha:02X}&}}{clean}\n", bgr(color));
    }

    /// A dark band that fades out, from `y0` to `y1`. `dark_first` puts the dark end at `y0`.
    fn fade(&mut self, w: f32, y0: f32, y1: f32, dark_first: bool) {
        for i in 0..BANDS {
            let t = i as f32 / BANDS as f32;
            let (a, b) = (y0 + (y1 - y0) * t, y0 + (y1 - y0) * (i + 1) as f32 / BANDS as f32);
            let depth = if dark_first { t } else { 1. - t };
            let alpha = 0x4A + ((0xFF - 0x4A) as f32 * depth.powf(0.75)) as i32;
            self.rect(0., a, w, b, 0x000000, alpha as u8);
        }
    }
}

/// Builds the overlay for a video area `w` by `h` pixels.
pub fn layout(s: &State, w: f32, h: f32) -> Layout {
    let mut a = Ass::default();
    let mut hits: Vec<(Rect, Action)> = vec![];
    if s.top {
        a.fade(w, 0., TOP_H, true);
        a.text(BACK_X, 40., 4, FONT + 2., TEXT, 0, "\u{2039}  Back");
        a.text(BACK_X + 118., 40., 4, FONT + 2., TEXT, 0x30, &s.title);
        hits.push((Rect { x0: BACK_X - 12., y0: 0., x1: BACK_X + 118., y1: TOP_H }, Action::Back));
    }
    if !s.bottom {
        return Layout { ass: a.out.trim_end().to_string(), hits };
    }
    a.fade(w, h - BOTTOM_H, h, false);

    // The seek bar.
    let (sx0, sx1, sy) = (PAD, w - PAD, h - 100.);
    let thick = if s.hover.is_some() || s.dragging { 3.5 } else { 2.5 };
    let at = |frac: f64| sx0 + (sx1 - sx0) * frac.clamp(0., 1.) as f32;
    let frac = |t: f64| if s.duration > 0. { t / s.duration } else { 0. };
    a.rect(sx0, sy - thick, sx1, sy + thick, 0xFFFFFF, 0xA8);
    a.rect(sx0, sy - thick, at(frac(s.buffered)), sy + thick, 0xFFFFFF, 0x80);
    a.rect(sx0, sy - thick, at(frac(s.position)), sy + thick, ACCENT, 0);
    if s.hover.is_some() || s.dragging {
        a.circle(at(frac(s.position)), sy, 8., ACCENT);
    }
    hits.push((Rect { x0: sx0 - 8., y0: sy - 18., x1: sx1 + 8., y1: sy + 18. }, Action::SeekBar));
    if let (Some(f), true) = (s.hover, s.duration > 0.) {
        let x = (sx0 + (sx1 - sx0) * f).clamp(sx0 + 30., sx1 - 30.);
        a.rrect(x - 32., sy - 46., x + 32., sy - 18., 8., SURFACE, 0x20, None);
        a.text(x, sy - 31., 5, FONT - 3., TEXT, 0, &clock(s.duration * f as f64));
    }

    // The row of buttons.
    let cy = h - 52.;
    let mut x = PAD + 14.;
    // A button's click area is a square around its centre.
    let tap = |hits: &mut Vec<(Rect, Action)>, cx: f32, action: Action| hits.push((Rect { x0: cx - 22., y0: cy - 24., x1: cx + 22., y1: cy + 24. }, action));
    if s.paused {
        a.poly(&[(x - 7., cy - 11.), (x + 11., cy), (x - 7., cy + 11.)], TEXT, 0);
    } else {
        a.rect(x - 9., cy - 11., x - 3., cy + 11., TEXT, 0);
        a.rect(x + 3., cy - 11., x + 9., cy + 11., TEXT, 0);
    }
    tap(&mut hits, x, Action::PlayPause);
    x += 54.;
    if s.has_next {
        a.poly(&[(x - 9., cy - 9.), (x + 5., cy), (x - 9., cy + 9.)], TEXT, 0);
        a.rect(x + 7., cy - 9., x + 10., cy + 9., TEXT, 0);
        tap(&mut hits, x, Action::Next);
        x += 54.;
    }
    // The speaker, with waves when it's making sound and a cross when it isn't.
    let tone = if s.muted { MUTED } else { TEXT };
    a.poly(&[(x - 10., cy - 4.), (x - 5., cy - 4.), (x + 1., cy - 10.), (x + 1., cy + 10.), (x - 5., cy + 4.), (x - 10., cy + 4.)], tone, 0);
    if s.muted {
        a.poly(&[(x + 5., cy - 5.), (x + 8., cy - 8.), (x + 15., cy + 5.), (x + 12., cy + 8.)], tone, 0);
        a.poly(&[(x + 12., cy - 8.), (x + 15., cy - 5.), (x + 8., cy + 8.), (x + 5., cy + 5.)], tone, 0);
    } else {
        a.rect(x + 5., cy - 4., x + 7., cy + 4., tone, 0);
        a.rect(x + 10., cy - 8., x + 12., cy + 8., tone, 0x60);
    }
    tap(&mut hits, x, Action::Mute);
    x += 26.;
    let vol = if s.muted { 0. } else { (s.volume / 100.).clamp(0., 1.) as f32 };
    let (vx0, vx1) = (x, x + 84.);
    a.rect(vx0, cy - 2., vx1, cy + 2., 0xFFFFFF, 0xA8);
    a.rect(vx0, cy - 2., vx0 + (vx1 - vx0) * vol, cy + 2., TEXT, 0);
    a.circle(vx0 + (vx1 - vx0) * vol, cy, 5.5, TEXT);
    hits.push((Rect { x0: vx0 - 8., y0: cy - 16., x1: vx1 + 8., y1: cy + 16. }, Action::VolumeBar));
    x = vx1 + 28.;
    a.text(x, cy, 4, FONT - 2., TEXT, 0x20, &format!("{} / {}", clock(s.position), clock(s.duration)));

    // The buttons on the right, laid out from the edge in.
    let mut rx = w - PAD;
    // Four corner brackets make the fullscreen mark.
    for (cx, cyy, sx, sy2) in [(rx - 28., cy - 12., 1., 1.), (rx - 4., cy - 12., -1., 1.), (rx - 28., cy + 12., 1., -1.), (rx - 4., cy + 12., -1., -1.)] {
        a.rect(cx.min(cx + 10. * sx), cyy.min(cyy + 2.5 * sy2), cx.max(cx + 10. * sx), cyy.max(cyy + 2.5 * sy2), TEXT, 0);
        a.rect(cx.min(cx + 2.5 * sx), cyy.min(cyy + 10. * sy2), cx.max(cx + 2.5 * sx), cyy.max(cyy + 10. * sy2), TEXT, 0);
    }
    hits.push((Rect { x0: rx - 36., y0: cy - 24., x1: rx + 4., y1: cy + 24. }, Action::Fullscreen));
    rx -= 56.;
    let open = s.menu.as_ref().map(|m| m.kind);
    let mut anchors: Vec<(MenuKind, f32)> = vec![];
    let mut buttons = vec![(MenuKind::Speed, speed_label(s.speed)), (MenuKind::Audio, "Audio".to_string()), (MenuKind::Subtitles, "CC".to_string())];
    if s.qualities {
        buttons.push((MenuKind::Quality, "Quality".to_string()));
    }
    for (kind, label) in buttons {
        let tw = text_w(&label, FONT - 2.) + 12.;
        let on = open == Some(kind);
        a.text(rx, cy, 6, FONT - 2., if on { ACCENT_TEXT } else { TEXT }, 0x10, &label);
        hits.push((Rect { x0: rx - tw, y0: cy - 24., x1: rx + 8., y1: cy + 24. }, Action::OpenMenu(kind)));
        anchors.push((kind, rx));
        rx -= tw + 22.;
    }

    // A menu opens above its button.
    if let Some(menu) = &s.menu {
        let right = anchors.iter().find(|(k, _)| *k == menu.kind).map_or(w - PAD, |(_, x)| *x + 8.);
        let (title, row) = (match menu.kind { MenuKind::Subtitles => "SUBTITLES", MenuKind::Audio => "AUDIO", MenuKind::Speed => "SPEED", MenuKind::Quality => "QUALITY" }, 34.);
        let shown: Vec<&MenuItem> = menu.items.iter().take(10).collect();
        // Wide enough for the longest name, since sources name versions at length.
        let widest = shown.iter().map(|i| text_w(&i.label, FONT - 3.)).fold(0., f32::max);
        let (mw, mh) = ((widest + 84.).clamp(250., w - PAD * 2.), 44. + row * shown.len() as f32 + 8.);
        // Above the seek bar, so the bar stays in view.
        let (x1, y1) = (right.min(w - PAD / 2.), sy - 30.);
        let (x0, y0) = (x1 - mw, y1 - mh);
        a.rrect(x0, y0, x1, y1, 16., SURFACE, 0x10, Some(LINE));
        hits.push((Rect { x0, y0, x1, y1 }, Action::Nothing));
        a.text(x0 + 18., y0 + 22., 4, FONT - 8., MUTED, 0, title);
        for (i, item) in shown.iter().enumerate() {
            let ry = y0 + 44. + row * i as f32;
            let color = if item.selected { ACCENT_TEXT } else { TEXT };
            if item.selected {
                a.rrect(x0 + 8., ry + 2., x1 - 8., ry + row - 2., 9., ACCENT, 0xD0, None);
            }
            a.text(x0 + 18., ry + row / 2., 4, FONT - 3., color, 0, &format!("{}{}", if item.selected { "\u{25CF}  " } else { "     " }, item.label));
            hits.push((Rect { x0, y0: ry, x1, y1: ry + row }, Action::Pick(menu.kind, item.value.clone())));
        }
    }
    Layout { ass: a.out.trim_end().to_string(), hits }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        State { title: "Show · Episode 1".into(), top: true, bottom: true, position: 61., duration: 1440., buffered: 300., paused: false, volume: 100., muted: false, speed: 1., has_next: true, qualities: true, hover: None, dragging: false, menu: None }
    }

    fn hit(l: &Layout, x: f32, y: f32) -> Option<Action> {
        l.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, a)| a.clone())
    }

    #[test]
    fn nothing_shows_when_nothing_is_asked_for() {
        let l = layout(&State { top: false, bottom: false, ..state() }, 1280., 720.);
        assert!(l.ass.is_empty() && l.hits.is_empty());
    }

    #[test]
    fn controls_land_where_they_are_drawn() {
        let l = layout(&state(), 1280., 720.);
        assert_eq!(hit(&l, BACK_X + 20., 30.), Some(Action::Back));
        assert_eq!(hit(&l, 640., 720. - 100.), Some(Action::SeekBar));
        assert_eq!(hit(&l, PAD + 14., 720. - 52.), Some(Action::PlayPause));
        assert_eq!(hit(&l, PAD + 14. + 54., 720. - 52.), Some(Action::Next));
        assert_eq!(hit(&l, 1280. - PAD - 8., 720. - 52.), Some(Action::Fullscreen));
        assert_eq!(hit(&l, 640., 300.), None);
    }

    #[test]
    fn the_quality_button_is_there_only_when_there_is_a_choice() {
        let opens = |l: &Layout| l.hits.iter().any(|(_, a)| *a == Action::OpenMenu(MenuKind::Quality));
        assert!(opens(&layout(&state(), 1280., 720.)));
        assert!(!opens(&layout(&State { qualities: false, ..state() }, 1280., 720.)));
    }

    #[test]
    fn the_seek_bar_maps_a_position_to_a_fraction() {
        let l = layout(&state(), 1000., 600.);
        let (r, _) = l.hits.iter().find(|(_, a)| *a == Action::SeekBar).unwrap();
        assert!((r.along(500.) - 0.5).abs() < 0.02);
        assert_eq!(r.along(-50.), 0.);
    }

    #[test]
    fn an_open_menu_covers_the_bar_and_picks_its_rows() {
        let menu = Menu { kind: MenuKind::Speed, items: vec![MenuItem { label: "1x".into(), value: "1".into(), selected: true }, MenuItem { label: "2x".into(), value: "2".into(), selected: false }] };
        let l = layout(&State { menu: Some(menu), ..state() }, 1280., 720.);
        let picks: Vec<_> = l.hits.iter().filter_map(|(_, a)| if let Action::Pick(_, v) = a { Some(v.clone()) } else { None }).collect();
        assert_eq!(picks, ["1", "2"]);
        // A row is above the buttons, so a click there is a pick and not whatever is underneath.
        let (r, _) = l.hits.iter().find(|(_, a)| matches!(a, Action::Pick(_, v) if v == "2")).unwrap();
        assert_eq!(hit(&l, (r.x0 + r.x1) / 2., (r.y0 + r.y1) / 2.), Some(Action::Pick(MenuKind::Speed, "2".into())));
    }

    #[test]
    fn times_and_speeds_read_naturally() {
        assert_eq!((clock(61.), clock(3725.), clock(0.)), ("1:01".into(), "1:02:05".into(), "0:00".into()));
        assert_eq!((speed_label(1.), speed_label(1.5), speed_label(0.75)), ("1x".to_string(), "1.5x".to_string(), "0.75x".to_string()));
    }

    #[test]
    fn titles_cant_inject_ass_tags() {
        let l = layout(&State { title: "Show {\\an9} · Episode 1".into(), ..state() }, 1280., 720.);
        assert!(l.ass.contains("Show   an9  · Episode 1"));
    }
}
