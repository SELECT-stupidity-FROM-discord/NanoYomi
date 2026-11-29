//! Anime mode: Aniyomi's extensions with a library, history, extensions and settings apart from manga.
//! Nothing here reads or writes manga data. The files live in an `anime` folder of their own.

mod browse;
mod catalog;
mod controls;
mod db;
mod library;
mod mpv;
mod palette;
pub mod player;
pub mod proxy;
pub mod registry;
mod settings;
mod show;
pub mod store;
mod surface;
mod torrent;
mod watch;

use crate::covers::{CARD_H, CARD_W, Fetch, cover};
use crate::host::Host;
use crate::images::ImageCache;
use crate::sidebar::{Dragged, NARROW, Tip, WIDE, item, ja, label};
use crate::store::Store;
use crate::{ACCENT, ACCENT_TEXT, CJK, FAINT, HOVER, LINE, MUTED, RULE, TEXT, Source, u};
use gpui::{
    Animation, AnimationExt, AnyElement, AppContext, Context, Entity, EventEmitter, FocusHandle, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Window, div, prelude::FluentBuilder, rgb,
};
use registry::Registry;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use store::{AnimeStore, Episode, Show};

pub const PAD: f32 = 40.;
pub const GAP: f32 = 24.;

pub struct OpenShow {
    pub source: String,
    pub url: String,
    /// What a listing already said about the show, so its page has a title and cover straight away.
    pub raw: Option<Value>,
}

pub struct WatchEpisode {
    pub source: String,
    pub url: String,
    pub episode: String,
}

pub struct SwitchMode;

/// Asks a source for a show's details and its episodes, which come back oldest first.
pub(crate) async fn fetch(source: &Source, cx: &mut gpui::AsyncApp, show: &Show, details: bool, episodes: bool) -> Result<(Value, Vec<Episode>), String> {
    let mut raw = if show.raw.is_object() { show.raw.clone() } else { json!({}) };
    raw["url"] = show.url.clone().into();
    if raw["title"].as_str().is_none_or(str::is_empty) {
        raw["title"] = show.title.clone().into();
    }
    let known = serde_json::to_value(&show.episodes).unwrap_or(Value::Null);
    let reply = source.call(cx, "update", json!({ "manga": raw, "chapters": known, "needsDetails": details, "needsChapters": episodes })).await?;
    let mut found = parse_episodes(&reply["chapters"]);
    // Sources list the newest first.
    found.reverse();
    Ok((reply["manga"].clone(), found))
}

/// Episodes from the host. A field the source left null is left at its default, and an episode with no address is skipped.
fn parse_episodes(list: &Value) -> Vec<Episode> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let mut e = e.as_object()?.clone();
            e.retain(|_, v| !v.is_null());
            serde_json::from_value::<Episode>(Value::Object(e)).ok().filter(|e| !e.url.is_empty())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_fields_dont_lose_the_list() {
        let list = json!([
            { "url": "/1", "name": null, "chapterNumber": 1.0, "dateUpload": 5, "fillermark": false, "memo": null },
            { "url": null, "name": "no address" },
            { "url": "/2", "name": "Two", "scanlator": "G" }
        ]);
        let got = parse_episodes(&list);
        assert_eq!(got.iter().map(|e| e.url.as_str()).collect::<Vec<_>>(), ["/1", "/2"]);
        assert_eq!((got[0].name.as_str(), got[0].date, got[1].scanlator.as_deref()), ("", 5, Some("G")));
    }
}

/// How to fetch a show's cover: through its source while it's installed, else only from disk.
pub(crate) fn cover_fetch(registry: &Registry, source: &str) -> Option<Fetch> {
    registry.source(source).map(Fetch::Cover)
}

/// A cover with its title and a few lines under it.
pub(crate) fn card(id: impl Into<gpui::ElementId>, image: Option<std::sync::Arc<gpui::RenderImage>>, title: &str, w: f32, badge: usize, lines: Vec<String>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .w(u(w))
        .flex()
        .flex_col()
        .gap(u(4.))
        .cursor_pointer()
        .child(div().mb(u(4.)).child(cover(image, title, w, w * CARD_H / CARD_W, badge)))
        .child(div().text_size(u(13.5)).font_weight(FontWeight::MEDIUM).truncate().child(title.to_string()))
        .children(lines.into_iter().map(|l| div().font_family(crate::fonts::mono()).text_size(u(12.)).text_color(rgb(FAINT)).truncate().child(l)))
}

pub(crate) fn notice(title: &str, hint: impl Into<SharedString>) -> impl IntoElement {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .pb(u(80.))
        .child(div().text_size(u(48.)).text_color(rgb(MUTED)).child("( o_O )"))
        .child(div().text_size(u(18.)).font_weight(FontWeight::SEMIBOLD).child(title.to_string()))
        .child(div().max_w(u(560.)).text_color(rgb(MUTED)).child(hint.into()))
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Screen {
    Library,
    Updates,
    History,
    Browse,
    Extensions,
    Settings,
}

pub struct AnimeApp {
    store: Entity<AnimeStore>,
    registry: Entity<Registry>,
    main: Entity<Store>,
    cache: Entity<ImageCache>,
    icons: crate::covers::Covers,
    screen: Screen,
    library: Entity<library::Library>,
    browse: Entity<browse::Browse>,
    catalog: Option<Entity<catalog::Catalog>>,
    settings: Option<Entity<settings::Settings>>,
    show: Option<(Entity<show::ShowView>, Subscription)>,
    /// The panel that's sliding shut, kept until it's out of sight.
    closing: Option<Entity<show::ShowView>>,
    panel_moves: usize,
    sidebar_moves: usize,
    was_narrow: Option<bool>,
    palette: Option<palette::AnimePalette>,
    /// The line shown over the screen when an episode couldn't be played.
    notice: Option<SharedString>,
    /// The built-in player, which takes over the whole window while an episode plays.
    watching: Option<(Entity<watch::Watch>, Subscription)>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SwitchMode> for AnimeApp {}

impl AnimeApp {
    /// Starts the anime host in the `anime` folder, apart from manga's. Fails when it can't start.
    pub fn start_host(data_dir: &std::path::Path) -> Result<Arc<Host>, String> {
        let dir = data_dir.join("anime");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        // Read here, since the app's store isn't built until the host is up.
        let heap = AnimeStore::peek_heap(&dir.join("library.db")).unwrap_or_else(crate::host::auto_heap_mb);
        Host::spawn(&crate::host::host_bin(), &dir.join("host"), heap).map_err(|e| format!("start the anime extension host {}: {e}", crate::host::host_bin().display()))
    }

    pub fn new(data_dir: PathBuf, host: Arc<Host>, main: Entity<Store>, cache: Entity<ImageCache>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dir = data_dir.join("anime");
        let _ = std::fs::create_dir_all(&dir);
        let store = cx.new(|cx| {
            let mut s = AnimeStore::load(dir.join("library.db"));
            s.flush_first(cx);
            s
        });
        crate::webviews::start(cx, host.clone());
        let registry = cx.new(|cx| Registry::new(host, dir.clone(), cx));
        let repos = store.read(cx).prefs().repos.clone();
        registry.update(cx, |r, cx| r.refresh_index(repos, cx));
        let library = cx.new(|cx| library::Library::new(store.clone(), registry.clone(), cache.clone(), cx));
        let browse = cx.new(|cx| browse::Browse::new(store.clone(), registry.clone(), cache.clone(), cx));
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let subs = vec![
            cx.subscribe_in(&library, window, |this, _, ev: &OpenShow, window, cx| this.open_show(&ev.source, &ev.url, ev.raw.clone(), window, cx)),
            cx.subscribe_in(&library, window, |this, _, ev: &WatchEpisode, window, cx| this.watch_stored(ev, window, cx)),
            cx.subscribe_in(&library, window, |this, _, _: &library::GoBrowse, _, cx| this.go(Screen::Browse, cx)),
            cx.subscribe_in(&browse, window, |this, _, ev: &OpenShow, window, cx| this.open_show(&ev.source, &ev.url, ev.raw.clone(), window, cx)),
            cx.observe(&registry, |_, _, cx| cx.notify()),
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.observe(&main, |_, _, cx| cx.notify()),
        ];
        AnimeApp { store, registry, main, cache, icons: Default::default(), screen: Screen::Library, library, browse, catalog: None, settings: None, show: None, closing: None, panel_moves: 0, sidebar_moves: 0, was_narrow: None, palette: None, notice: None, watching: None, focus, _subs: subs }
    }

    fn close_show(&mut self, cx: &mut Context<Self>) {
        let Some((view, _)) = self.show.take() else { return };
        self.closing = Some(view);
        self.panel_moves += 1;
        let moves = self.panel_moves;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(crate::SLIDE).await;
            let _ = this.update(cx, |this, cx| {
                if this.panel_moves == moves {
                    this.closing = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn go(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.screen = screen;
        self.close_show(cx);
        self.library.update(cx, |l, cx| l.show(screen == Screen::Updates, screen == Screen::History, cx));
        match screen {
            Screen::Browse => self.browse.update(cx, |b, cx| b.activate(cx)),
            Screen::Extensions if self.catalog.is_none() => {
                let (registry, store, cache) = (self.registry.clone(), self.store.clone(), self.cache.clone());
                self.catalog = Some(cx.new(|cx| catalog::Catalog::new(registry, store, cache, cx)));
            }
            Screen::Settings if self.settings.is_none() => {
                let store = self.store.clone();
                self.settings = Some(cx.new(|cx| settings::Settings::new(store, cx)));
            }
            _ => {}
        }
        cx.notify();
    }

    fn open_show(&mut self, source: &str, url: &str, raw: Option<Value>, window: &mut Window, cx: &mut Context<Self>) {
        let (store, registry, cache) = (self.store.clone(), self.registry.clone(), self.cache.clone());
        let view = cx.new(|cx| show::ShowView::new(source, url, raw, store, registry, cache, cx));
        let sub = cx.subscribe_in(&view, window, |this, view, ev: &show::ShowEvent, window, cx| match ev {
            show::ShowEvent::Back => this.close_show(cx),
            show::ShowEvent::Watch(index) => {
                let s = view.read(cx).show().clone();
                this.watch(s, *index, window, cx);
            }
        });
        if self.show.is_none() {
            self.panel_moves += 1;
        }
        self.closing = None;
        self.show = Some((view, sub));
        cx.notify();
    }

    fn watch_stored(&mut self, ev: &WatchEpisode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.store.read(cx).get(&ev.source, &ev.url).cloned() else { return };
        let index = s.episodes.iter().position(|e| e.url == ev.episode).unwrap_or_else(|| s.resume_index());
        self.watch(s, index, window, cx);
    }

    /// Resolves the episode's links through its source and hands the best one to the player.
    fn watch(&mut self, show: Show, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(episode) = show.episodes.get(index).cloned() else { return };
        let source = self.registry.read(cx).source_or_saved(&show.source, &show.source_name);
        let store = self.store.clone();
        self.notice = Some(format!("Opening {}…", episode.name).into());
        cx.notify();
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = match player::play(&source, &show, &episode, &store, None, cx).await {
                Ok(player::Played::Internal(playback)) => {
                    // The built-in player needs the window, which is only reachable from inside it.
                    let (this, store, show, episode) = (this.clone(), store.clone(), show.clone(), episode.clone());
                    cx.update_window(handle, move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.open_player(playback, &show, &episode, store, window, cx));
                    })
                    .map_err(|e| e.to_string())
                }
                Ok(player::Played::External) => Ok(()),
                Err(e) => Err(e),
            };
            let failed = result.is_err();
            let _ = this.update(cx, |this, cx| {
                // The player opens over the notice, so it only matters if something went wrong.
                this.notice = result.err().map(SharedString::from);
                cx.notify();
            });
            if !failed {
                return;
            }
            // A message that stays up forever would nag, so let it fade.
            cx.background_executor().timer(std::time::Duration::from_secs(6)).await;
            let _ = this.update(cx, |this, cx| {
                this.notice = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// Puts the built-in player over the window, or shows why it couldn't start.
    fn open_player(&mut self, playback: player::Playback, show: &Show, episode: &store::Episode, store: Entity<AnimeStore>, window: &mut Window, cx: &mut Context<Self>) {
        let has_next = show.episodes.iter().position(|e| e.url == episode.url).is_some_and(|i| i + 1 < show.episodes.len());
        match watch::Watch::open(playback, show, episode, has_next, store, window, cx) {
            Ok(view) => {
                let (source, show_url) = (show.source.clone(), show.url.clone());
                let sub = cx.subscribe_in(&view, window, move |this, _, ev: &watch::WatchEvent, window, cx| {
                    if let watch::WatchEvent::Quality(i) = ev {
                        // The player stays up while the other version is found.
                        this.switch_quality(&source, &show_url, *i, cx);
                        return;
                    }
                    this.watching = None;
                    this.focus.focus(window, cx);
                    if let watch::WatchEvent::Next(current) = ev {
                        this.watch_after(&source, &show_url, current, window, cx);
                    }
                    cx.notify();
                });
                self.notice = None;
                self.watching = Some((view, sub));
            }
            Err(e) => self.notice = Some(format!("The built-in player couldn't start: {e}").into()),
        }
        cx.notify();
    }

    /// Asks the source for the same episode again, and has the open player carry on with the version picked.
    fn switch_quality(&mut self, source: &str, show_url: &str, pick: usize, cx: &mut Context<Self>) {
        let Some(show) = self.store.read(cx).get(source, show_url).cloned() else { return };
        let Some((view, _)) = &self.watching else { return };
        let view = view.clone();
        let current = view.read(cx).episode_url();
        let Some(episode) = show.episodes.iter().find(|e| e.url == current).cloned() else { return };
        let src = self.registry.read(cx).source_or_saved(&show.source, &show.source_name);
        let store = self.store.clone();
        cx.spawn(async move |_, cx| {
            let result = player::play(&src, &show, &episode, &store, Some(pick), cx).await;
            let _ = view.update(cx, |w, cx| match result {
                Ok(player::Played::Internal(playback)) => w.switch(playback, cx),
                Ok(player::Played::External) => w.fail("That version was handed to another player.".into(), cx),
                Err(e) => w.fail(e, cx),
            });
        })
        .detach();
    }

    /// Plays the episode after `current`, when the viewer asks for it.
    fn watch_after(&mut self, source: &str, show_url: &str, current: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(show) = self.store.read(cx).get(source, show_url).cloned() else { return };
        let Some(i) = show.episodes.iter().position(|e| e.url == current) else { return };
        self.watch(show, i + 1, window, cx);
    }

    fn sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = self.main.read(cx).prefs().sidebar_collapsed;
        // ⌘\ changes the pref from the window, so the slide starts here.
        if self.was_narrow.is_some_and(|w| w != narrow) {
            self.sidebar_moves += 1;
        }
        self.was_narrow = Some(narrow);
        let browsing = self.screen == Screen::Browse;
        let current = self.browse.read(cx).source_id().map(str::to_string);
        let installed = self.registry.read(cx).browsable(self.store.read(cx));
        let nav = |screen: Screen, jp: &'static str, en: &'static str, cx: &mut Context<Self>| {
            let on = self.screen == screen;
            item(en, ja(jp, on, narrow), en.into(), on, narrow).on_click(cx.listener(move |this, _, _, cx| this.go(screen, cx)))
        };
        let ids: Vec<String> = installed.iter().map(|e| e.id.clone()).collect();
        let icon_urls: std::collections::HashMap<String, String> = self.registry.read(cx).index.iter().flat_map(|i| i.iter()).map(|e| (e.pkg.clone(), e.icon_url.clone())).collect();
        let icons: Vec<_> = installed
            .iter()
            .map(|e| {
                let url = icon_urls.get(&e.pkg).filter(|u| !u.is_empty());
                self.icons.get(&self.cache, Some(Fetch::Icon), url.map(String::as_str), |a: &mut AnimeApp| &mut a.icons, cx)
            })
            .collect();
        let rows: Vec<_> = installed
            .iter()
            .zip(icons)
            .map(|(e, icon)| {
                let on = browsing && current.as_deref() == Some(e.id.as_str());
                let initial = e.name.chars().next().unwrap_or('?').to_uppercase().to_string();
                let short = div()
                    .flex_none()
                    .size(u(if narrow { 24. } else { 18. }))
                    .rounded(u(if narrow { 12. } else { 5. }))
                    .overflow_hidden()
                    .border_1()
                    .border_color(rgb(if on { ACCENT } else { LINE }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(u(if narrow { 11. } else { 10. }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(if on { TEXT } else { MUTED }))
                    .map(|d| match icon {
                        Some(image) => d.child(gpui::img(image).size_full().object_fit(gpui::ObjectFit::Cover)),
                        None => d.child(initial),
                    })
                    .into_any_element();
                let lang = e.lang.as_str();
                let name: SharedString = if lang.is_empty() || lang == "en" || lang == "all" { e.name.clone() } else { format!("{} · {lang}", e.name) }.into();
                let id = e.id.clone();
                let (grab, target, line, here, all) = (e.id.clone(), e.id.clone(), ids.clone(), e.id.clone(), ids.clone());
                item(SharedString::from(format!("anime-side-{}", e.id)), short, name.clone(), on, narrow)
                    .group("source-row")
                    .when(!narrow, |d| d.child(crate::sidebar::grip()))
                    .on_drag(Dragged(grab), move |_, _, _, cx| cx.new(|_| Tip(name.clone())))
                    .drag_over::<Dragged>(move |d, from, _, _| {
                        let at = |id: &str| line.iter().position(|i| i == id);
                        if from.0 == here {
                            d
                        } else if at(&from.0) < at(&here) {
                            d.border_b_2().border_color(rgb(ACCENT))
                        } else {
                            d.border_t_2().border_color(rgb(ACCENT))
                        }
                    })
                    .on_drop(cx.listener(move |this, from: &Dragged, _, cx| {
                        let mut ids = all.clone();
                        let (Some(a), Some(b)) = (ids.iter().position(|i| *i == from.0), ids.iter().position(|i| *i == target)) else { return };
                        let moved = ids.remove(a);
                        ids.insert(b, moved);
                        this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.source_order = ids));
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go(Screen::Browse, cx);
                        this.browse.update(cx, |b, cx| b.select(&id, cx));
                    }))
            })
            .collect();
        let search = div()
            .id("anime-side-search")
            .flex_none()
            .h(u(34.))
            .px(u(10.))
            .rounded(u(8.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(crate::SURFACE))
            .flex()
            .items_center()
            .gap(u(8.))
            .when(narrow, |d| d.justify_center().px_0())
            .text_color(rgb(MUTED))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(HOVER)))
            .child(crate::search_icon())
            .when(!narrow, |d| {
                d.child(div().flex_1().child("Search")).child(
                    div().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(FAINT)).px(u(5.)).border_1().border_color(rgb(LINE)).rounded(u(4.)).child(if cfg!(target_os = "macos") { "⌘K" } else { "Ctrl K" }),
                )
            })
            .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx)));
        let brand = div()
            .flex()
            .items_center()
            .justify_between()
            .when(narrow, |d| d.flex_col().gap(u(10.)))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .when(!narrow, |d| d.px(u(8.)))
                    .child(div().font_family(CJK).font_weight(FontWeight::BLACK).text_size(u(22.)).text_color(rgb(ACCENT)).child("読"))
                    .when(!narrow, |d| d.child(div().font_family(crate::fonts::display()).font_weight(FontWeight::BLACK).text_size(u(24.)).child("NANO")))
                    .when(!narrow, |d| d.child(div().font_family(crate::fonts::mono()).text_size(u(10.5)).text_color(rgb(ACCENT_TEXT)).child("ANIME"))),
            )
            .child(
                div()
                    .id("anime-collapse")
                    .size(u(28.))
                    .rounded(u(7.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(HOVER)))
                    .child(gpui::svg().path("icons/sidebar.svg").size(u(16.)).text_color(rgb(FAINT)))
                    .tooltip(move |_, cx| {
                        let key = if cfg!(target_os = "macos") { "⌘\\" } else { "Ctrl \\" };
                        cx.new(|_| Tip(format!("{} sidebar ({key})", if narrow { "Expand" } else { "Collapse" }).into())).into()
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.main.update(cx, |s, cx| {
                            let on = !s.prefs().sidebar_collapsed;
                            s.edit_prefs(cx, |p| p.sidebar_collapsed = on)
                        });
                    })),
            );
        let (from, to) = if narrow { (WIDE, NARROW) } else { (NARROW, WIDE) };
        // The first frame starts settled, so launching doesn't play the slide.
        let from = if self.sidebar_moves == 0 { to } else { from };
        div()
            .flex_none()
            .overflow_hidden()
            .h_full()
            .bg(rgb(0x11100E))
            .border_r_1()
            .border_color(rgb(RULE))
            .flex()
            .flex_col()
            .gap(u(18.))
            .px(u(12.))
            .pt(u(18.))
            .pb(u(14.))
            .child(brand)
            .child(search)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(u(2.))
                    .when(!narrow, |d| d.child(label("WATCHING")))
                    .child(nav(Screen::Library, "書庫", "Library", cx))
                    .child(nav(Screen::Updates, "新着", "Updates", cx))
                    .child(nav(Screen::History, "履歴", "History", cx)),
            )
            .child(if rows.is_empty() {
                div().flex_1().into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(!narrow, |d| d.child(label("SOURCES")))
                    .child(div().id("anime-sources").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(u(2.)).children(rows))
                    .into_any_element()
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(u(2.))
                    .child(nav(Screen::Extensions, "拡張", "Extensions", cx))
                    .child(nav(Screen::Settings, "設定", "Settings", cx))
                    .child(item("anime-mode", ja("切替", false, narrow), "Switch to Manga".into(), false, narrow).on_click(cx.listener(|_, _, _, cx| cx.emit(SwitchMode)))),
            )
            .with_animation(("anime-sidebar", self.sidebar_moves), Animation::new(crate::SLIDE).with_easing(gpui::ease_out_quint()), move |d, t| {
                let w = from + (to - from) * t;
                crate::set_sidebar_width(w);
                d.w(u(w))
            })
    }
}

impl Render for AnimeApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // While an episode plays, the player is the whole window.
        if let Some((view, _)) = &self.watching {
            return div().size_full().child(view.clone()).into_any_element();
        }
        let screen: AnyElement = match self.screen {
            Screen::Library | Screen::Updates | Screen::History => self.library.clone().into_any_element(),
            Screen::Browse => self.browse.clone().into_any_element(),
            Screen::Extensions => self.catalog.clone().map(IntoElement::into_any_element).unwrap_or_else(|| div().into_any_element()),
            Screen::Settings => self.settings.clone().map(IntoElement::into_any_element).unwrap_or_else(|| div().into_any_element()),
        };
        let open = self.show.is_some();
        let panel = self.show.as_ref().map(|(v, _)| v.clone()).or_else(|| self.closing.clone()).map(|view| {
            let (from, to) = if open { (0., crate::manga::PANEL) } else { (crate::manga::PANEL, 0.) };
            div()
                .flex_none()
                .relative()
                .h_full()
                .overflow_hidden()
                .border_l_1()
                .border_color(rgb(RULE))
                .bg(rgb(0x11100E))
                // Fixed width, so it slides in whole instead of rewrapping.
                .child(div().absolute().top_0().bottom_0().right_0().w(u(crate::manga::PANEL)).child(view))
                .with_animation(("anime-panel", self.panel_moves), Animation::new(crate::SLIDE).with_easing(gpui::ease_out_quint()), move |d, t| {
                    let w = from + (to - from) * t;
                    crate::set_panel_width(w);
                    d.w(u(w))
                })
        });
        if panel.is_none() {
            crate::set_panel_width(0.);
        }
        let notice = self.notice.clone().map(|text| {
            div().absolute().bottom(u(20.)).left_0().right_0().flex().justify_center().child(
                div().max_w(u(640.)).px(u(16.)).py(u(10.)).rounded(u(10.)).border_1().border_color(rgb(LINE)).bg(rgb(crate::SURFACE)).text_size(u(13.)).text_color(rgb(crate::BODY)).shadow_lg().child(text),
            )
        });
        div()
            .size_full()
            .relative()
            .flex()
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &crate::ShowLibrary, _, cx| this.go(Screen::Library, cx)))
            .on_action(cx.listener(|this, _: &crate::ShowBrowse, _, cx| this.go(Screen::Browse, cx)))
            .on_action(cx.listener(|this, _: &crate::ShowExtensions, _, cx| this.go(Screen::Extensions, cx)))
            .on_action(cx.listener(|this, _: &crate::ShowHistory, _, cx| this.go(Screen::History, cx)))
            .on_action(cx.listener(|this, _: &crate::ShowSettings, _, cx| this.go(Screen::Settings, cx)))
            .on_action(cx.listener(|this, _: &crate::Search, window, cx| this.open_palette(window, cx)))
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    this.close_show(cx);
                }
            }))
            .child(self.sidebar(cx))
            .child(div().flex_1().min_w_0().h_full().child(screen))
            .children(panel)
            .children(notice)
            .children(self.palette(cx))
            .into_any_element()
    }
}
