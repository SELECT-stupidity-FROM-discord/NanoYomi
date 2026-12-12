//! A novel's page: its details, a library button, and the chapters.

use super::cover_fetch;
use super::plugins::{Details, Plugins, Source};
use super::store::{LnStore, Novel};
use crate::covers::Covers;
use crate::images::ImageCache;
use crate::input::{InputEvent, TextInput};
use crate::{ACCENT, ACCENT_TEXT, BODY, FAINT, HOVER, LINE, MUTED, PANEL_BG, RULE, SURFACE, TEXT, heading, pill, u};
use gpui::{
    Animation, AnimationExt, AnyElement, AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement,
    IntoElement, ListAlignment, ListState, ObjectFit, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, StyledImage, Subscription, Window, canvas, div, img, list, prelude::FluentBuilder, relative, rgb,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

const PAD: f32 = 24.;
const DATE_W: f32 = 96.;
const TAGS_SHOWN: usize = 6;
const DESC_FOLD_CHARS: usize = 240;
const DESC_FOLD_H: f32 = 120.;

fn mono(d: gpui::Div) -> gpui::Div {
    d.font_family(crate::fonts::mono()).text_size(u(12.))
}

fn measure(into: Rc<Cell<f32>>) -> impl IntoElement {
    canvas(move |bounds, _, _| into.set(f32::from(bounds.size.height) / crate::zoom()), |_, _, _, _| {}).absolute().size_full()
}

pub enum NovelEvent {
    Back,
    /// Read the chapter at this index of the novel's list, oldest first.
    Read(usize),
}

pub struct NovelView {
    store: Entity<LnStore>,
    plugins: Entity<Plugins>,
    cache: Entity<ImageCache>,
    source: Option<Source>,
    novel: Novel,
    loading: bool,
    error: Option<SharedString>,
    covers: Covers,
    list: ListState,
    order: Vec<usize>,
    zoom_seen: f32,
    search: Entity<TextInput>,
    tags_open: bool,
    desc_blocks: Vec<crate::rich::Block>,
    desc_open: bool,
    desc_moves: usize,
    desc_full: Rc<Cell<f32>>,
    /// The chapter whose actions menu is open, and where it opened.
    row_menu: Option<(usize, gpui::Point<gpui::Pixels>)>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<NovelEvent> for NovelView {}

fn fill(into: &mut String, from: String) {
    if !from.is_empty() {
        *into = from;
    }
}

impl NovelView {
    pub fn new(source: &str, path: &str, store: Entity<LnStore>, plugins: Entity<Plugins>, cache: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        let src = plugins.update(cx, |p, _| p.source(source));
        let name = plugins.read(cx).entry(source).map_or(source.to_string(), |e| e.name.clone());
        let stored = store.read(cx).get(source, path).cloned();
        let novel = stored.unwrap_or_else(|| Novel { source: source.into(), source_name: name, path: path.into(), ..Default::default() });
        let desc_blocks = if novel.summary.trim().is_empty() { vec![] } else { crate::rich::parse(&novel.summary) };
        let search = cx.new(|cx| TextInput::new("Search chapters…", cx));
        let sub = cx.observe(&store, |this, store, cx| {
            if let Some(s) = store.read(cx).get(&this.novel.source, &this.novel.path) {
                this.novel.in_library = s.in_library;
                this.novel.marks = s.marks.clone();
                this.novel.bookmarks = s.bookmarks.clone();
                this.novel.chapter_progress = s.chapter_progress.clone();
                this.novel.progress = s.progress.clone();
            } else {
                this.novel.in_library = false;
                this.novel.marks.clear();
                this.novel.bookmarks.clear();
                this.novel.chapter_progress.clear();
                this.novel.progress = None;
            }
            cx.notify();
        });
        let typed = cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify());
        let mut this = NovelView {
            store,
            plugins,
            cache,
            source: src,
            novel,
            loading: false,
            error: None,
            covers: Covers::default(),
            list: ListState::new(0, ListAlignment::Top, u(800.)),
            order: vec![],
            zoom_seen: crate::zoom(),
            search,
            tags_open: false,
            desc_blocks,
            desc_open: false,
            desc_moves: 0,
            desc_full: Rc::new(Cell::new(0.)),
            row_menu: None,
            _subs: vec![sub, typed],
        };
        this.refresh(cx);
        this
    }

    pub fn novel(&self) -> &Novel {
        &self.novel
    }

    pub fn close_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        if self.row_menu.take().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(source) = self.source.clone() else {
            self.error = Some(format!("{} isn't installed. Install it in Extensions to refresh this novel.", self.novel.source_name).into());
            return;
        };
        self.loading = true;
        self.error = None;
        cx.notify();
        let path = self.novel.path.clone();
        cx.spawn(async move |this, cx| {
            let result = super::guarded(cx, || source.novel(&path)).await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(d) => this.apply(d, cx),
                    Err(e) => this.error = Some(e.lines().next().unwrap_or("The source failed").to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply(&mut self, d: Details, cx: &mut Context<Self>) {
        let n = &mut self.novel;
        fill(&mut n.name, d.name);
        fill(&mut n.cover, d.cover);
        fill(&mut n.summary, d.summary);
        fill(&mut n.author, d.author);
        fill(&mut n.status, d.status);
        fill(&mut n.genres, d.genres);
        self.desc_blocks = if n.summary.trim().is_empty() { vec![] } else { crate::rich::parse(&n.summary) };
        // A plugin that finds no chapters shouldn't wipe the ones already known.
        let found = (!d.chapters.is_empty()).then_some(d.chapters);
        if let Some(chapters) = &found {
            n.chapters = Arc::new(chapters.clone());
        }
        let stored = self.store.read(cx).get(&n.source, &n.path).is_some();
        if stored {
            let (novel, found) = (n.clone(), found);
            self.store.update(cx, |s, cx| {
                if let Some(chapters) = found {
                    s.found_chapters(&novel.source, &novel.path, chapters, cx);
                }
                s.remember(novel, cx);
            });
        }
    }

    /// Reading and library marks need the novel saved first.
    fn ensure_stored(&mut self, cx: &mut Context<Self>) {
        if self.store.read(cx).get(&self.novel.source, &self.novel.path).is_none() {
            let n = self.novel.clone();
            self.store.update(cx, |s, cx| s.remember(n, cx));
        }
    }

    fn toggle_library(&mut self, cx: &mut Context<Self>) {
        if self.novel.in_library {
            let (source, path) = (self.novel.source.clone(), self.novel.path.clone());
            self.store.update(cx, |s, cx| s.remove_from_library(&source, &path, cx));
            return;
        }
        self.ensure_stored(cx);
        let (source, path) = (self.novel.source.clone(), self.novel.path.clone());
        self.store.update(cx, |s, cx| s.set_in_library(&source, &path, true, cx));
    }

    fn mark(&mut self, paths: Vec<String>, read: bool, cx: &mut Context<Self>) {
        self.ensure_stored(cx);
        self.row_menu = None;
        let (source, path) = (self.novel.source.clone(), self.novel.path.clone());
        self.store.update(cx, |s, cx| s.edit(&source, &path, cx, |n| n.mark(&paths, read)));
        cx.notify();
    }

    fn toggle_bookmark(&mut self, ch_path: String, cx: &mut Context<Self>) {
        self.ensure_stored(cx);
        self.row_menu = None;
        let (source, path) = (self.novel.source.clone(), self.novel.path.clone());
        self.store.update(cx, |s, cx| s.edit(&source, &path, cx, |n| n.toggle_bookmark(&ch_path)));
        cx.notify();
    }
}

impl NovelView {
    fn hero(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let how = cover_fetch(self.plugins.read(cx), &self.novel.source);
        let url = Some(self.novel.cover.clone()).filter(|c| !c.is_empty());
        let image = self.covers.get(&self.cache, how, url.as_deref(), |v: &mut NovelView| &mut v.covers, cx);
        let n = &self.novel;
        let updating = self.loading;
        let kicker = [n.source_name.as_str(), n.status.as_str()].iter().filter(|s| !s.is_empty()).map(|s| s.to_uppercase()).collect::<Vec<_>>().join(" · ");
        let tags: Vec<SharedString> = n.genres.split(',').map(|t| t.trim().to_string().into()).filter(|t: &SharedString| !t.is_empty()).collect();
        let shown = if self.tags_open { tags.len() } else { tags.len().min(TAGS_SHOWN) };
        let more = tags.len() - shown;
        let tags_open = self.tags_open;
        let resume = n.resume_at().and_then(|(i, _)| n.chapters.get(i).map(|c| (i, c.name.clone())));
        let label = match (&n.progress, &resume) {
            (Some(p), Some((_, name))) if name == &p.name => format!("Continue · {name}"),
            (_, Some((_, name))) if !n.marks.is_empty() => format!("Next · {name}"),
            _ if n.marks.is_empty() && n.progress.is_none() => "Start reading".to_string(),
            _ => "Read again".to_string(),
        };
        let newest = n.chapters.len().saturating_sub(1);
        let (start, in_library, has_chapters) = (resume.map_or_else(|| n.resume_index(), |(i, _)| i), n.in_library, !n.chapters.is_empty());
        let installed = self.source.is_some();

        div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap(u(14.))
            .px(u(PAD))
            .pt(u(22.))
            .pb(u(24.))
            .when(updating, |d| {
                let bar = div().absolute().top_0().h_full().w(relative(0.3)).bg(rgb(ACCENT)).with_animation(
                    "ln-update-sweep",
                    Animation::new(std::time::Duration::from_millis(1100)).repeat(),
                    |d, t| d.left(relative(t * 1.3 - 0.3)),
                );
                d.child(div().absolute().top_0().left_0().w_full().h(u(2.)).overflow_hidden().child(bar))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().flex_1().min_w_0().truncate().font_family(crate::fonts::mono()).text_size(u(11.)).text_color(rgb(ACCENT_TEXT)).child(kicker))
                    .when(installed, |d| {
                        let icon = gpui::svg().path("icons/refresh.svg").size(u(15.)).text_color(rgb(MUTED)).group_hover("ln-refresh", |s| s.text_color(rgb(TEXT)));
                        let icon = if updating {
                            icon.with_animation("ln-refresh-spin", Animation::new(std::time::Duration::from_millis(900)).repeat(), |s, t| {
                                s.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::TAU * t)))
                            })
                            .into_any_element()
                        } else {
                            icon.into_any_element()
                        };
                        d.child(
                            div()
                                .id("ln-refresh")
                                .group("ln-refresh")
                                .flex_none()
                                .size(u(30.))
                                .rounded(u(15.))
                                .border_1()
                                .border_color(rgb(LINE))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(!updating, |d| d.cursor_pointer().hover(|s| s.bg(rgb(SURFACE))))
                                .child(icon)
                                .tooltip(move |_, cx| cx.new(|_| crate::Tip(if updating { "Refreshing…" } else { "Refresh" }.into())).into())
                                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                        )
                    })
                    .child(
                        div()
                            .id("ln-close")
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
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(NovelEvent::Back))),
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
                            .child(div().font_family(crate::fonts::display()).font_weight(FontWeight::EXTRA_BOLD).text_size(u(28.)).line_height(relative(1.)).line_clamp(4).text_ellipsis().child(n.name.to_uppercase()))
                            .when(!n.author.is_empty(), |d| d.child(div().text_size(u(13.)).text_color(rgb(MUTED)).child(n.author.clone())))
                            .when(!tags.is_empty(), |d| {
                                let toggle = (more > 0 || tags_open).then(|| {
                                    let label = if tags_open { "Show less".to_string() } else { format!("+{more} more") };
                                    div()
                                        .id("ln-tags-toggle")
                                        .px(u(9.))
                                        .py(u(2.))
                                        .rounded(u(11.))
                                        .border_1()
                                        .border_color(rgb(LINE))
                                        .text_size(u(12.))
                                        .text_color(rgb(MUTED))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(HOVER)))
                                        .child(label)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.tags_open = !this.tags_open;
                                            cx.notify();
                                        }))
                                });
                                d.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(u(6.))
                                        .mt_1()
                                        .children(tags.into_iter().take(shown).map(|t| {
                                            div().px(u(9.)).py(u(2.)).rounded(u(11.)).border_1().border_color(rgb(LINE)).text_size(u(12.)).text_color(rgb(BODY)).child(t)
                                        }))
                                        .children(toggle),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(u(8.))
                    .when(has_chapters, |d| {
                        d.child(pill("ln-read", label, true).max_w_full().on_click(cx.listener(move |this, _, _, cx| {
                            this.ensure_stored(cx);
                            cx.emit(NovelEvent::Read(start));
                        })))
                    })
                    .when(has_chapters, |d| {
                        d.child(pill("ln-newest", "Latest chapter", false).on_click(cx.listener(move |this, _, _, cx| {
                            this.ensure_stored(cx);
                            cx.emit(NovelEvent::Read(newest));
                        })))
                    })
                    .child(
                        pill("ln-lib", if in_library { "In library" } else { "+ Add to library" }, false)
                            .when(in_library, |d| d.gap_2().child(crate::check(16., TEXT)).flex_row_reverse())
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_library(cx))),
                    ),
            )
            .children(self.error.clone().map(|e| div().text_color(rgb(ACCENT_TEXT)).child(e)))
            .when(!self.desc_blocks.is_empty(), |d| {
                let long = n.summary.chars().count() > DESC_FOLD_CHARS || n.summary.lines().count() > 4;
                let (open, moves, full) = (self.desc_open, self.desc_moves, self.desc_full.get());
                let text = div()
                    .relative()
                    .flex_none()
                    .w_full()
                    .text_size(u(14.))
                    .line_height(relative(1.55))
                    .text_color(rgb(BODY))
                    .child(crate::rich::render_blocks(&self.desc_blocks))
                    .child(measure(self.desc_full.clone()));
                if !long {
                    return d.child(text);
                }
                let fold = DESC_FOLD_H.min(if full > 0. { full } else { DESC_FOLD_H });
                let fade = || {
                    div().absolute().bottom_0().left_0().right_0().h(u(48.)).bg(gpui::linear_gradient(
                        180.,
                        gpui::linear_color_stop(gpui::rgba(PANEL_BG << 8), 0.),
                        gpui::linear_color_stop(rgb(PANEL_BG), 1.),
                    ))
                };
                let ease = || Animation::new(std::time::Duration::from_millis(260)).with_easing(gpui::ease_out_quint());
                let moving = moves > 0 && full > fold;
                let (from, to) = if open { (fold, full) } else { (full, fold) };
                let body = div().relative().w_full().overflow_hidden().child(text);
                let body = match (moving, open) {
                    (true, _) => body
                        .child(fade().with_animation(("ln-desc-fade", moves), ease(), move |d, t| d.opacity(if open { 1. - t } else { t })))
                        .with_animation(("ln-desc-fold", moves), ease(), move |d, t| d.h(u(from + (to - from) * t)))
                        .into_any_element(),
                    (false, true) => body.into_any_element(),
                    (false, false) => body.h(u(fold)).child(fade()).into_any_element(),
                };
                let arrow = gpui::svg().path("icons/chevron.svg").flex_none().size(u(14.)).text_color(rgb(FAINT));
                let arrow = if moving {
                    arrow
                        .with_animation(("ln-desc-arrow", moves), ease(), move |s, t| {
                            let turn = if open { t } else { 1. - t };
                            s.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::PI * turn)))
                        })
                        .into_any_element()
                } else if open {
                    arrow.with_transformation(gpui::Transformation::rotate(gpui::radians(std::f32::consts::PI))).into_any_element()
                } else {
                    arrow.into_any_element()
                };
                let toggle = div()
                    .id("ln-desc-more")
                    .pt(u(4.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .cursor_pointer()
                    .text_color(rgb(MUTED))
                    .hover(|s| s.text_color(rgb(TEXT)))
                    .child(div().text_size(u(12.)).child(if open { "Show less" } else { "Show more" }))
                    .child(arrow)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.desc_open = !this.desc_open;
                        this.desc_moves += 1;
                        cx.notify();
                    }));
                d.child(div().flex().flex_col().items_center().child(div().w_full().child(body)).child(toggle))
            })
            .into_any_element()
    }

    fn bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let total = self.novel.chapters.len();
        let note: SharedString = if self.loading && total == 0 {
            "loading…".into()
        } else if self.order.len() == total {
            format!("{total}").into()
        } else {
            format!("{} of {total}", self.order.len()).into()
        };
        let oldest_first = self.store.read(cx).prefs().oldest_first;
        let sort = div()
            .id("ln-sort-chapters")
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
                    .child(div().w_full().flex().items_end().gap_4().child(div().flex_1().min_w_0().child(heading("Chapters", note))).child(sort))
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
                    .child(div().flex_1().child("CHAPTER"))
                    .child(div().w(u(DATE_W)).child("DATE"))
                    .child(div().w(u(24.))),
            )
            .into_any_element()
    }

    fn row(&mut self, r: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(i) = self.order.get(r).copied() else { return div().into_any_element() };
        let Some(c) = self.novel.chapters.get(i).cloned() else { return div().into_any_element() };
        let read = self.novel.is_read(&c.path);
        let bookmarked = self.novel.bookmarks.contains(&c.path);
        let partial = (!read)
            .then(|| self.novel.chapter_progress.get(&c.path).copied())
            .flatten()
            .filter(|&s| s > 0. && s < 0.95)
            .map(|s| format!("{}% read", (s * 100.).round() as u32));
        let open = self.row_menu.is_some_and(|(m, _)| m == i);
        div()
            .w_full()
            .px(u(PAD))
            .child(
                div()
                    .id(("ln-chapter", i))
                    .group("chapter-row")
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
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(u(6.))
                                    .when(bookmarked, |d| d.child(gpui::svg().path("icons/bookmark.svg").flex_none().size(u(12.)).text_color(rgb(ACCENT))))
                                    .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_color(rgb(if read { FAINT } else { TEXT })).child(c.name.clone())),
                            )
                            .children(partial.map(|h| div().truncate().text_size(u(12.)).text_color(rgb(ACCENT_TEXT)).child(h))),
                    )
                    .child(mono(div()).flex_none().w(u(DATE_W)).truncate().text_color(rgb(if read { FAINT } else { MUTED })).child(c.release.clone()))
                    .child(
                        div()
                            .id(("ln-more", i))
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
                            .group_hover("chapter-row", |s| s.visible())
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
                        cx.emit(NovelEvent::Read(i));
                    })),
            )
            .into_any_element()
    }

    fn row_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (i, at) = self.row_menu?;
        let path = self.novel.chapters.get(i)?.path.clone();
        let read = self.novel.is_read(&path);
        let bookmarked = self.novel.bookmarks.contains(&path);
        // The list runs oldest first, so the ones before it are the older chapters.
        let older = i;
        let item = |id: &'static str, label: String| div().id(id).px(u(12.)).py(u(7.)).rounded(u(6.)).text_size(u(13.)).cursor_pointer().hover(|s| s.bg(rgb(HOVER))).child(label);
        let bm_path = path.clone();
        let menu = div()
            .id("ln-chapter-actions")
            .occlude()
            .w(u(230.))
            .p(u(5.))
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(SURFACE))
            .shadow_lg()
            .child(item("ln-mark", if read { "Mark as unread".into() } else { "Mark as read".into() }).on_click(cx.listener(move |this, _, _, cx| this.mark(vec![path.clone()], !read, cx))))
            .when(older > 0, |d| {
                d.child(item("ln-mark-older", format!("Mark the {older} before it as read")).on_click(cx.listener(move |this, _, _, cx| {
                    let paths: Vec<String> = this.novel.chapters[..i].iter().map(|c| c.path.clone()).collect();
                    this.mark(paths, true, cx);
                })))
            })
            .child(item("ln-bookmark", if bookmarked { "Remove bookmark".into() } else { "Bookmark".into() }).on_click(cx.listener(move |this, _, _, cx| this.toggle_bookmark(bm_path.clone(), cx))))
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
            _ if self.order.is_empty() => div().px(u(PAD)).py_6().text_color(rgb(MUTED)).child(if self.loading { "" } else { "No chapters match." }).into_any_element(),
            _ => self.row(ix - 3, cx),
        }
    }
}

impl Render for NovelView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).text.trim().to_lowercase();
        let oldest_first = self.store.read(cx).prefs().oldest_first;
        let mut order: Vec<usize> = (0..self.novel.chapters.len()).filter(|&i| query.is_empty() || self.novel.chapters[i].name.to_lowercase().contains(&query)).collect();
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
