//! A show's page: its details, a library button, and the episodes.

use super::registry::Registry;
use super::store::{AnimeStore, Episode, Show};
use super::cover_fetch;
use crate::covers::Covers;
use crate::images::ImageCache;
use crate::input::{InputEvent, TextInput};
use crate::{ACCENT, ACCENT_TEXT, BODY, FAINT, HOVER, LINE, MUTED, RULE, SURFACE, Source, TEXT, heading, pill, u};
use serde_json::{Value, json};
use gpui::{
    Animation, AnimationExt, AnyElement, AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ListAlignment, ListState, ObjectFit, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Window, div, img, list, prelude::FluentBuilder, relative, rgb,
};

const PAD: f32 = 24.;

/// An upload date, or nothing when the source didn't say.
fn date_label(ms: i64) -> String {
    if ms > 0 { crate::manga::ymd(ms) } else { String::new() }
}

const DATE_W: f32 = 96.;

fn mono(d: gpui::Div) -> gpui::Div {
    d.font_family(crate::fonts::mono()).text_size(u(12.))
}

pub enum ShowEvent {
    Back,
    /// Watch the episode at this index of the show's list, oldest first.
    Watch(usize),
}

pub struct ShowView {
    store: Entity<AnimeStore>,
    registry: Entity<Registry>,
    cache: Entity<ImageCache>,
    source: Option<Source>,
    show: Show,
    loading: bool,
    error: Option<SharedString>,
    covers: Covers,
    list: ListState,
    order: Vec<usize>,
    zoom_seen: f32,
    search: Entity<TextInput>,
    /// The episode whose actions menu is open, and where it opened.
    row_menu: Option<(usize, gpui::Point<gpui::Pixels>)>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ShowEvent> for ShowView {}

impl ShowView {
    pub fn new(source: &str, url: &str, raw: Option<Value>, store: Entity<AnimeStore>, registry: Entity<Registry>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        let src = registry.read(cx).source(source);
        let name = src.as_ref().map_or(source.to_string(), |s| s.name.clone());
        let stored = store.read(cx).get(source, url).cloned();
        let show = stored.unwrap_or_else(|| {
            let mut raw = raw.filter(Value::is_object).unwrap_or_else(|| json!({}));
            raw["url"] = url.into();
            Show::from_raw(source, &name, &raw)
        });
        let search = cx.new(|cx| TextInput::new("Search episodes…", cx));
        let sub = cx.observe(&store, |this, store, cx| {
            if let Some(s) = store.read(cx).get(&this.show.source, &this.show.url) {
                this.show.in_library = s.in_library;
                this.show.watched = s.watched.clone();
                this.show.progress = s.progress.clone();
            }
            cx.notify();
        });
        let typed = cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify());
        let mut this = ShowView { store, registry, cache, source: src, show, loading: false, error: None, covers: Covers::default(), list: ListState::new(0, ListAlignment::Top, u(800.)), order: vec![], zoom_seen: crate::zoom(), search, row_menu: None, _subs: vec![sub, typed] };
        this.refresh(cx);
        this
    }

    pub fn show(&self) -> &Show {
        &self.show
    }

    /// Asks the source again, which also runs when the page opens.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source.clone() else {
            self.error = Some(format!("{} isn't installed. Install it in Extensions to refresh this show.", self.show.source_name).into());
            return;
        };
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        let show = self.show.clone();
        cx.spawn(async move |this, cx| {
            let result = super::fetch(&source, cx, &show, true, true).await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok((raw, episodes)) => this.apply(raw, episodes, cx),
                    Err(e) => this.error = Some(e.lines().next().unwrap_or("The source failed").to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply(&mut self, raw: Value, episodes: Vec<Episode>, cx: &mut Context<Self>) {
        let n = &mut self.show;
        if raw.is_object() {
            n.set_raw(&raw);
        }
        // A source that finds no episodes shouldn't wipe the ones already known.
        let found = (!episodes.is_empty()).then_some(episodes);
        if let Some(episodes) = &found {
            n.episodes = episodes.clone();
        }
        let stored = self.store.read(cx).get(&n.source, &n.url).is_some();
        if stored {
            let (show, found) = (n.clone(), found);
            self.store.update(cx, |s, cx| {
                if let Some(episodes) = found {
                    s.found_episodes(&show.source, &show.url, episodes, cx);
                }
                s.remember(show, cx);
            });
        }
    }

    /// Watching and library marks need the show saved first.
    fn ensure_stored(&mut self, cx: &mut Context<Self>) {
        if self.store.read(cx).get(&self.show.source, &self.show.url).is_none() {
            let n = self.show.clone();
            self.store.update(cx, |s, cx| s.remember(n, cx));
        }
    }

    fn toggle_library(&mut self, cx: &mut Context<Self>) {
        self.ensure_stored(cx);
        let (source, url, on) = (self.show.source.clone(), self.show.url.clone(), !self.show.in_library);
        self.store.update(cx, |s, cx| s.set_in_library(&source, &url, on, cx));
    }

    fn mark(&mut self, urls: Vec<String>, watched: bool, cx: &mut Context<Self>) {
        self.ensure_stored(cx);
        self.row_menu = None;
        let (source, url) = (self.show.source.clone(), self.show.url.clone());
        self.store.update(cx, |s, cx| {
            s.edit(&source, &url, cx, |n| {
                for p in urls {
                    if watched {
                        n.watched.insert(p);
                    } else {
                        n.watched.remove(&p);
                    }
                }
            })
        });
        cx.notify();
    }
}

impl ShowView {
    fn hero(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let how = cover_fetch(self.registry.read(cx), &self.show.source);
        let url = Some(self.show.cover.clone()).filter(|c| !c.is_empty());
        let image = self.covers.get(&self.cache, how, url.as_deref(), |v: &mut ShowView| &mut v.covers, cx);
        let n = &self.show;
        let mut kicker = [n.source_name.as_str(), n.status_label()].iter().filter(|s| !s.is_empty()).map(|s| s.to_uppercase()).collect::<Vec<_>>().join(" · ");
        let updating = self.loading;
        if updating {
            kicker.push_str(" · UPDATING…");
        }
        let tags: Vec<SharedString> = n.genres.split(',').map(|t| t.trim().to_string().into()).filter(|t: &SharedString| !t.is_empty()).collect();
        let label = match &n.progress {
            Some(p) => format!("Continue · {}", p.name),
            None if n.watched.is_empty() => "Start watching".to_string(),
            None => "Watch next".to_string(),
        };
        let newest = n.episodes.len().saturating_sub(1);
        let (start, in_library, has_episodes) = (n.resume_index(), n.in_library, !n.episodes.is_empty());
        div()
            .w_full()
            .relative()
            .flex()
            .flex_col()
            .gap(u(14.))
            .px(u(PAD))
            .pt(u(22.))
            .pb(u(20.))
            .when(updating, |d| {
                let bar = div().absolute().top_0().h_full().w(relative(0.3)).bg(rgb(ACCENT)).with_animation("anime-sweep", Animation::new(std::time::Duration::from_millis(1100)).repeat(), |d, t| d.left(relative(t * 1.3 - 0.3)));
                d.child(div().absolute().top_0().left_0().w_full().h(u(2.)).overflow_hidden().child(bar))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().flex_1().min_w_0().truncate().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(ACCENT_TEXT)).child(kicker))
                    .child(
                        div()
                            .id("anime-close")
                            .flex_none()
                            .size(u(30.))
                            .rounded(u(15.))
                            .border_1()
                            .border_color(rgb(LINE))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(MUTED))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(SURFACE)).text_color(rgb(TEXT)))
                            .child("✕")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ShowEvent::Back))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(u(16.))
                    .child(
                        div()
                            .flex_none()
                            .w(u(120.))
                            .h(u(180.))
                            .rounded(u(4.))
                            .overflow_hidden()
                            .bg(rgb(SURFACE))
                            .when_some(image, |d, image| d.child(img(image).size_full().object_fit(ObjectFit::Cover))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(u(8.))
                            .child(div().font_family(crate::fonts::display()).font_weight(FontWeight::EXTRA_BOLD).text_size(u(28.)).line_height(relative(1.)).line_clamp(4).text_ellipsis().child(n.title.to_uppercase()))
                            .when(!n.author.is_empty(), |d| d.child(div().text_size(u(13.)).text_color(rgb(MUTED)).child(n.author.clone())))
                            .when(!tags.is_empty(), |d| {
                                d.child(div().flex().flex_wrap().gap(u(6.)).mt_1().children(tags.into_iter().map(|t| {
                                    div().px(u(9.)).py(u(2.)).rounded(u(11.)).border_1().border_color(rgb(LINE)).text_size(u(12.)).text_color(rgb(BODY)).child(t)
                                })))
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(u(8.))
                    .when(has_episodes, |d| {
                        d.child(pill("anime-read", label, true).max_w_full().on_click(cx.listener(move |this, _, _, cx| {
                            this.ensure_stored(cx);
                            cx.emit(ShowEvent::Watch(start));
                        })))
                    })
                    .when(has_episodes, |d| {
                        d.child(pill("anime-newest", "Latest episode", false).on_click(cx.listener(move |this, _, _, cx| {
                            this.ensure_stored(cx);
                            cx.emit(ShowEvent::Watch(newest));
                        })))
                    })
                    .child(if updating {
                        pill("anime-refresh", "Refreshing…", false).with_animation("anime-pulse", Animation::new(std::time::Duration::from_millis(900)).repeat(), |d, t| d.opacity(0.4 + 0.6 * (t * std::f32::consts::PI).sin())).into_any_element()
                    } else {
                        pill("anime-refresh", "Refresh", false).on_click(cx.listener(|this, _, _, cx| this.refresh(cx))).into_any_element()
                    })
                    .child(
                        pill("anime-lib", if in_library { "In library" } else { "+ Add to library" }, false)
                            .when(in_library, |d| d.gap_2().child(crate::check(16., TEXT)).flex_row_reverse())
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_library(cx))),
                    ),
            )
            .children(self.error.clone().map(|e| div().text_color(rgb(ACCENT_TEXT)).child(e)))
            .children(self.error.is_some().then(|| self.source.clone().filter(|s| !s.base_url.is_empty())).flatten().map(|s| {
                // Some sources need a sign-in or a check on their site first, and their cookies reach the host when the panel closes.
                pill("anime-open-site", "Open the site to sign in", false).on_click(cx.listener(move |_, _, _, cx| {
                    crate::challenge::browse(cx, s.host.clone(), s.base_url.clone(), crate::challenge::browser_user_agent(String::new()));
                }))
            }))
            .when(!n.description.is_empty(), |d| d.child(div().text_size(u(14.)).line_height(relative(1.55)).text_color(rgb(BODY)).child(crate::rich::render_blocks(&crate::rich::parse(&n.description)))))
            .into_any_element()
    }

    fn bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let total = self.show.episodes.len();
        let note: SharedString = if self.loading && total == 0 {
            "loading…".into()
        } else if self.order.len() == total {
            format!("{total}").into()
        } else {
            format!("{} of {total}", self.order.len()).into()
        };
        let oldest_first = self.store.read(cx).prefs().oldest_first;
        let sort = div()
            .id("anime-sort-episodes")
            .h(u(40.))
            .px(u(16.))
            .rounded(u(20.))
            .border_1()
            .border_color(rgb(LINE))
            .flex()
            .items_center()
            .text_size(u(13.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(SURFACE)))
            .child(if oldest_first { "Oldest first" } else { "Newest first" })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |s, cx| s.edit_prefs(cx, |p| p.oldest_first = !oldest_first));
                this.list.remeasure();
            }));
        div()
            .w_full()
            .px(u(PAD))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().w_full().flex().items_end().gap_4().child(div().flex_1().min_w_0().child(heading("Episodes", note))).child(sort))
                    .child(self.search.clone()),
            )
            .into_any_element()
    }

    fn header(&mut self) -> AnyElement {
        div()
            .w_full()
            .px(u(PAD))
            .pt(u(14.))
            .child(
                mono(div())
                    .w_full()
                    .text_size(u(11.))
                    .text_color(rgb(FAINT))
                    .flex()
                    .py_2()
                    .px(u(4.))
                    .gap_3()
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(div().flex_1().child("EPISODE"))
                    .child(div().w(u(DATE_W)).child("DATE"))
                    .child(div().w(u(24.))),
            )
            .into_any_element()
    }

    fn row(&mut self, r: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(i) = self.order.get(r).copied() else { return div().into_any_element() };
        let Some(c) = self.show.episodes.get(i).cloned() else { return div().into_any_element() };
        let read = self.show.watched.contains(&c.url);
        let here = self.show.progress.as_ref().filter(|p| p.episode == c.url && !read).map(|p| if p.duration > 0. { format!("{}% watched", (p.position / p.duration * 100.).round() as u32) } else { "started".to_string() });
        let open = self.row_menu.is_some_and(|(m, _)| m == i);
        div()
            .w_full()
            .px(u(PAD))
            .child(
                div()
                    .id(("anime-episode", i))
                    .group("episode-row")
                    .when(open, |d| d.bg(rgb(SURFACE)))
                    .w_full()
                    .flex()
                    .items_center()
                    .py(u(9.))
                    .px(u(4.))
                    .border_b_1()
                    .border_color(rgb(RULE))
                    .hover(|s| s.bg(rgb(SURFACE)))
                    .cursor_pointer()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_color(rgb(if read { FAINT } else { TEXT })).child(c.name.clone()))
                            .children(here.map(|h| div().truncate().text_size(u(12.)).text_color(rgb(ACCENT_TEXT)).child(h))),
                    )
                    .child(mono(div()).flex_none().w(u(DATE_W)).truncate().text_color(rgb(if read { FAINT } else { MUTED })).child(date_label(c.date)))
                    .child(
                        div()
                            .id(("anime-more", i))
                            .flex_none()
                            .w(u(24.))
                            .h(u(24.))
                            .rounded(u(6.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(MUTED))
                            .invisible()
                            .when(open, |d| d.visible())
                            .group_hover("episode-row", |s| s.visible())
                            .hover(|s| s.bg(rgb(HOVER)).text_color(rgb(TEXT)))
                            .child("⋯")
                            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.row_menu = if this.row_menu.is_some_and(|(m, _)| m == i) { None } else { Some((i, ev.position())) };
                                cx.notify();
                            })),
                    )
                    .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                        this.row_menu = Some((i, ev.position));
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ensure_stored(cx);
                        cx.emit(ShowEvent::Watch(i));
                    })),
            )
            .into_any_element()
    }

    fn row_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (i, at) = self.row_menu?;
        let url = self.show.episodes.get(i)?.url.clone();
        let read = self.show.watched.contains(&url);
        // The list runs oldest first, so the ones before it are the older episodes.
        let older = i;
        let item = |id: &'static str, label: String| div().id(id).px(u(12.)).py(u(7.)).rounded(u(6.)).text_size(u(13.)).cursor_pointer().hover(|s| s.bg(rgb(HOVER))).child(label);
        let menu = div()
            .id("anime-episode-actions")
            .occlude()
            .w(u(230.))
            .p(u(5.))
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(SURFACE))
            .shadow_lg()
            .child(item("anime-mark", if read { "Mark as unwatched".into() } else { "Mark as watched".into() }).on_click(cx.listener(move |this, _, _, cx| this.mark(vec![url.clone()], !read, cx))))
            .when(older > 0, |d| {
                d.child(item("anime-mark-older", format!("Mark the {older} before it as watched")).on_click(cx.listener(move |this, _, _, cx| {
                    let urls: Vec<String> = this.show.episodes[..i].iter().map(|c| c.url.clone()).collect();
                    this.mark(urls, true, cx);
                })))
            })
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.row_menu = None;
                cx.notify();
            }));
        Some(gpui::deferred(gpui::anchored().position(at).snap_to_window_with_margin(u(8.)).child(menu)).with_priority(2).into_any_element())
    }

    fn item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        match ix {
            0 => self.hero(cx),
            1 => self.bar(cx),
            2 => self.header(),
            _ if self.order.is_empty() => div().px(u(PAD)).py_6().text_color(rgb(MUTED)).child(if self.loading { "" } else { "No episodes match." }).into_any_element(),
            _ => self.row(ix - 3, cx),
        }
    }
}

impl Render for ShowView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).text.trim().to_lowercase();
        let oldest_first = self.store.read(cx).prefs().oldest_first;
        let mut order: Vec<usize> = (0..self.show.episodes.len()).filter(|&i| query.is_empty() || self.show.episodes[i].name.to_lowercase().contains(&query)).collect();
        if !oldest_first {
            order.reverse();
        }
        self.order = order;
        if self.zoom_seen != crate::zoom() {
            self.zoom_seen = crate::zoom();
            self.list.remeasure();
        }
        let total = 3 + self.order.len().max(1);
        let old = self.list.item_count();
        if old == 0 {
            self.list.reset(total);
        } else if total != old {
            self.list.splice(3..old, total - 3);
        }
        // The top three change height as details arrive.
        self.list.remeasure_items(0..3.min(total));
        let menu = self.row_menu(cx);
        let this = cx.entity();
        div().relative().size_full().pb(u(24.)).child(list(self.list.clone(), move |ix, _, cx| this.update(cx, |this, cx| this.item(ix, cx))).size_full()).children(menu)
    }
}
