//! Anime settings: the player, the episode list, and the extension host's memory. None of it is shared with manga.

use super::PAD;
use super::player::PLAYERS;
use super::store::{AnimeStore, Prefs};
use crate::catalog::small_button;
use crate::input::{InputEvent, TextInput};
use crate::{ACCENT_TEXT, FAINT, MUTED, RULE, heading, u};
use gpui::{Context, Entity, FontWeight, IntoElement, ParentElement, Render, Styled, Subscription, Window, div, prelude::FluentBuilder, rgb, InteractiveElement, StatefulInteractiveElement, AppContext};

pub struct Settings {
    store: Entity<AnimeStore>,
    custom: Entity<TextInput>,
    launch_heap: u32,
    _subs: Vec<Subscription>,
}

impl Settings {
    pub fn new(store: Entity<AnimeStore>, cx: &mut Context<Self>) -> Self {
        let custom = cx.new(|cx| {
            let mut i = TextInput::new("Command, like mpv --fs {url}", cx);
            i.icon = false;
            i.text = store.read(cx).prefs().custom_player.clone();
            i
        });
        let launch_heap = store.read(cx).prefs().host_heap_mb.unwrap_or_else(crate::host::auto_heap_mb);
        let subs = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&custom, |this, input, _: &InputEvent, cx| {
                let text = input.read(cx).text.clone();
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.custom_player = text));
            }),
        ];
        Settings { store, custom, launch_heap, _subs: subs }
    }
}

fn label(text: &'static str) -> impl IntoElement {
    div().pt(u(24.)).pb(u(10.)).font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(FAINT)).child(text)
}

/// A title and note on the left, controls on the right.
fn row(title: &'static str, note: &'static str, controls: gpui::Div) -> gpui::Div {
    div()
        .w_full()
        .py(u(14.))
        .border_b_1()
        .border_color(rgb(RULE))
        .flex()
        .items_center()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(u(4.))
                .child(div().text_size(u(15.)).font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_size(u(13.)).text_color(rgb(MUTED)).child(note)),
        )
        .child(controls.flex_none().flex().flex_wrap().justify_end().items_center().gap(u(6.)))
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let prefs: Prefs = self.store.read(cx).prefs().clone();
        let store = self.store.clone();
        let players = PLAYERS.iter().map(|(id, name)| {
            let store = store.clone();
            let id = id.to_string();
            small_button(("anime-player", PLAYERS.iter().position(|(i, _)| *i == id).unwrap_or(0)), "", prefs.player == id)
                .child(*name)
                .on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.player = id.clone())))
        });
        let player = row("Video player", "Built-in plays inside Nano. The others open an app outside it, and Auto tries mpv first, then the others it finds.", div().children(players));
        let note = (prefs.player == "internal" && !super::player::internal_available()).then(|| {
            let why = super::mpv::unavailable_reason().unwrap_or_else(|| "This system doesn't have a built-in video view yet.".into());
            div().w_full().py(u(10.)).text_size(u(13.)).text_color(rgb(ACCENT_TEXT)).child(format!("The built-in player isn't available, so an external one is used instead. {why}"))
        });
        let custom = (prefs.player == "custom").then(|| {
            div().w_full().py(u(12.)).border_b_1().border_color(rgb(RULE)).child(div().pb(u(6.)).text_size(u(13.)).text_color(rgb(MUTED)).child("Use {url} where the video address goes. Without it the address is added at the end.")).child(self.custom.clone())
        });
        let order = prefs.oldest_first;
        let sort_store = store.clone();
        let episodes = row(
            "Episode order",
            "Which end of a show's episode list comes first.",
            div()
                .child(small_button("anime-newest", "Newest first", !order).on_click({
                    let s = sort_store.clone();
                    move |_, _, cx| s.update(cx, |s, cx| s.edit_prefs(cx, |p| p.oldest_first = false))
                }))
                .child(small_button("anime-oldest", "Oldest first", order).on_click(move |_, _, cx| sort_store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.oldest_first = true)))),
        );

        let auto = crate::host::auto_heap_mb();
        let effective = prefs.host_heap_mb.unwrap_or(auto);
        let restart = self.launch_heap != effective;
        let heap_store = store.clone();
        let heap_choice = move |id: usize, label: String, value: Option<u32>| {
            let store = heap_store.clone();
            small_button(("anime-heap", id), "", prefs.host_heap_mb == value).child(label).on_click(move |_, _, cx| store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.host_heap_mb = value)))
        };
        let chips: Vec<_> = std::iter::once(heap_choice(0, format!("Auto · {auto} MB"), None)).chain(crate::host::HEAP_CHOICES_MB.map(|mb| heap_choice(mb as usize, format!("{mb} MB"), Some(mb)))).collect();
        let heap = row("Extension memory", "How much memory anime extensions can use. Anime runs its own extension host, apart from manga's.", div().children(chips));
        div()
            .id("anime-settings")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .px(u(PAD))
            .pt(u(28.))
            .pb(u(40.))
            .child(heading("Settings", ""))
            .child(label("PLAYBACK"))
            .child(player)
            .children(custom)
            .children(note)
            .child(label("LIBRARY"))
            .child(episodes)
            .child(label("EXTENSIONS"))
            .child(heap)
            .when(restart, |d| d.child(div().pt(u(8.)).text_size(u(13.)).text_color(rgb(ACCENT_TEXT)).child("Restart Nano to apply the memory change.")))
    }
}
