//! Bookmarked pages as cards or as Library-like rows. A click opens the reader on that spot.

use crate::browse::OpenManga;
use crate::covers::{Covers, Fetch, cover, grid};
use crate::images::ImageCache;
use crate::input::TextInput;
use crate::library::Resume;
use crate::registry::Registry;
use crate::scrollbar::line;
use crate::segmented::Segmented;
use crate::store::{PageBookmark, Store, ago, now_ms};
use crate::theme::rgb;
use crate::{ACCENT, ACCENT_TEXT, FAINT, HOVER, LINE, MUTED, RULE, SURFACE, heading, u};
use gpui::{
    AnyElement, AppContext, Bounds, Context, Entity, EventEmitter, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, Render, RenderImage,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Subscription,
    UniformListScrollHandle, Window, canvas, div, prelude::FluentBuilder, px, uniform_list,
};
use serde_json::Value;
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const PAD: f32 = 40.;
const GAP: f32 = 20.;
const MIN_CARD: f32 = 200.;
/// The picture's height next to its width
const SHAPE: f32 = 1.25;
const ROW_H: f32 = 73.;
/// How far back "Recent" goes
const RECENT_MS: i64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Date,
    Title,
}

const SORTS: [(Sort, &str); 2] = [(Sort::Date, "Date saved"), (Sort::Title, "Title")];

#[derive(Clone, Copy, PartialEq)]
enum Menu {
    Series,
    Sort,
}

/// A series' source and url
type Key = (String, String);

struct Row {
    source: String,
    source_name: String,
    title: String,
    manga: Value,
    custom_cover: Option<String>,
    mark: PageBookmark,
}

impl Row {
    fn key(&self) -> Key {
        (
            self.source.clone(),
            self.manga["url"].as_str().unwrap_or_default().to_string(),
        )
    }

    fn place(&self) -> String {
        let chapter = crate::migrate::name_number(&self.mark.chapter_name).map_or_else(
            || self.mark.chapter_name.clone(),
            |n| format!("Ch. {}", n as f32),
        );
        format!("{chapter} · Page {}", self.mark.page + 1)
    }
}

pub struct Bookmarks {
    grid: UniformListScrollHandle,
    place: crate::place::Place,
    store: Entity<Store>,
    registry: Entity<Registry>,
    cache: Entity<ImageCache>,
    covers: Covers,
    /// What's shown, after the filters and in the chosen order
    rows: Vec<Row>,
    /// Every visible bookmark, before the text and series filters
    total: usize,
    /// The ones the NSFW setting hides
    hidden: usize,
    /// Every bookmarked series, its title and how many pages it has
    series: Vec<(Key, String, usize)>,
    picked: Option<Key>,
    recent: bool,
    search: Entity<TextInput>,
    series_search: Entity<TextInput>,
    query: String,
    sort: Sort,
    ascending: bool,
    menu: Option<Menu>,
    menu_prev: Option<gpui::FocusHandle>,
    series_button: Rc<Cell<Bounds<Pixels>>>,
    sort_button: Rc<Cell<Bounds<Pixels>>>,
    view: Segmented,
    card_w: f32,
    stale: bool,
    /// A short-lived message under the toolbar
    notice: Option<SharedString>,
    /// When the rows were last built, so dates and Recent refresh
    built_at: i64,
    _sub: Subscription,
}

pub struct OpenBookmark {
    pub resume: Resume,
    pub top: f32,
}

impl EventEmitter<OpenBookmark> for Bookmarks {}
impl EventEmitter<OpenManga> for Bookmarks {}

/// The round outlined controls in the toolbar
fn control(id: &'static str) -> Stateful<gpui::Div> {
    crate::theme::outline(div().id(id))
        .flex_none()
        .h(u(40.))
        .px(u(16.))
        .rounded(u(20.))
        .flex()
        .items_center()
        .gap(u(10.))
        .text_size(u(13.))
        .cursor_pointer()
}

fn popup(id: &'static str) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .occlude()
        .absolute()
        .top(u(46.))
        .p(u(5.))
        .rounded(u(10.))
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(SURFACE))
        .shadow_lg()
}

fn entry(id: impl Into<gpui::ElementId>, label: String, on: bool) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .px(u(10.))
        .py(u(7.))
        .rounded(u(6.))
        .flex()
        .items_center()
        .gap(u(10.))
        .text_size(u(13.))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(HOVER)))
        .when(on, |d| d.bg(rgb(HOVER)))
        .child(div().flex_1().min_w_0().truncate().child(label))
        .when(on, |d| d.child(crate::check(13., ACCENT_TEXT)))
}

fn measure(into: Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement {
    canvas(move |b, _, _| into.set(b), |_, _, _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

fn chevron() -> gpui::Svg {
    gpui::svg()
        .path("icons/chevron.svg")
        .flex_none()
        .size(u(12.))
        .text_color(rgb(MUTED))
}

impl Bookmarks {
    pub fn new(
        store: Entity<Store>,
        registry: Entity<Registry>,
        cache: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.observe(&store, |this, _, cx| {
            this.stale = true;
            cx.notify();
        });
        let search = cx.new(|cx| TextInput::new("Search bookmarks…", cx));
        cx.observe(&search, |this, input, cx| {
            let query = input.read(cx).text.trim().to_lowercase();
            if query != this.query {
                this.query = query;
                this.stale = true;
            }
            cx.notify();
        })
        .detach();
        let series_search = cx.new(|cx| {
            let mut input = TextInput::new("Search series…", cx);
            input.compact = true;
            input
        });
        cx.observe(&series_search, |_, _, cx| cx.notify()).detach();
        Bookmarks {
            grid: UniformListScrollHandle::new(),
            place: Default::default(),
            store,
            registry,
            cache,
            covers: Covers::default(),
            rows: vec![],
            total: 0,
            hidden: 0,
            series: vec![],
            picked: None,
            recent: false,
            search,
            series_search,
            query: String::new(),
            sort: Sort::Date,
            ascending: false,
            menu: None,
            menu_prev: None,
            series_button: Default::default(),
            sort_button: Default::default(),
            view: Segmented::icons(&["Grid", "List"], &["icons/grid.svg", "icons/rows.svg"], 0),
            card_w: MIN_CARD,
            stale: true,
            notice: None,
            built_at: 0,
            _sub: sub,
        }
    }

    fn build(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let raw: usize = store
            .all_series()
            .iter()
            .map(|s| s.page_bookmarks.len())
            .sum();
        let mut rows: Vec<Row> = store
            .all_series()
            .iter()
            .filter(|s| !store.hides_series(crate::store::Area::Bookmarks, s))
            .flat_map(|s| {
                s.page_bookmarks.iter().map(move |mark| Row {
                    source: s.source.clone(),
                    source_name: s.source_name.clone(),
                    title: s.title().to_string(),
                    manga: s.manga.clone(),
                    custom_cover: s.custom_cover.clone(),
                    mark: mark.clone(),
                })
            })
            .collect();
        self.total = rows.len();
        // The NSFW setting can hide the rest
        self.hidden = raw.saturating_sub(self.total);
        self.series.clear();
        for r in &rows {
            let key = r.key();
            match self.series.iter_mut().find(|(k, ..)| *k == key) {
                Some((.., n)) => *n += 1,
                None => self.series.push((key, r.title.clone(), 1)),
            }
        }
        self.series
            .sort_by_key(|(_, title, _)| title.to_lowercase());
        // Its last bookmark was removed
        if self
            .picked
            .as_ref()
            .is_some_and(|p| !self.series.iter().any(|(k, ..)| k == p))
        {
            self.picked = None;
        }
        let (query, picked, recent, now) = (&self.query, &self.picked, self.recent, now_ms());
        rows.retain(|r| {
            (r.title.to_lowercase().contains(query)
                || r.mark.chapter_name.to_lowercase().contains(query))
                && picked.as_ref().is_none_or(|p| *p == r.key())
                && (!recent || now - r.mark.at < RECENT_MS)
        });
        match self.sort {
            Sort::Date => rows.sort_by_key(|r| r.mark.at),
            Sort::Title => rows.sort_by_key(|r| (r.title.to_lowercase(), r.mark.at)),
        }
        if !self.ascending {
            rows.reverse();
        }
        self.rows = rows;
        self.stale = false;
        self.built_at = now_ms();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        self.stale = true;
        cx.notify();
    }

    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
        cx.notify();
    }

    pub fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typing = self.series_search.read(cx).is_focused(window);
        if let Some(prev) = self.menu_prev.take().filter(|_| typing) {
            window.focus(&prev, cx);
        }
        self.menu = None;
        cx.notify();
    }

    fn open(&mut self, i: usize, cx: &mut Context<Self>) {
        let r = &self.rows[i];
        // A removed extension still opens what it can, like the series' own page does
        let source = self
            .registry
            .read(cx)
            .source_or_saved(&r.source, &r.source_name);
        let Some(s) = self
            .store
            .read(cx)
            .get(&r.source, r.manga["url"].as_str().unwrap_or_default())
        else {
            return;
        };
        let find = |list: &[Value]| {
            list.iter()
                .position(|c| c["url"] == r.mark.chapter_url.as_str())
        };
        // The chapter may be one the scanlator filter hides
        let visible = s.visible();
        let (chapters, index) = match find(&visible) {
            Some(index) => (visible, index),
            None => match find(&s.chapters) {
                Some(index) => (s.chapters.to_vec(), index),
                None => return self.note("That chapter isn't listed anymore", cx),
            },
        };
        let resume = Resume {
            source,
            manga: r.manga.clone(),
            chapters: Arc::new(chapters),
            index,
            page: r.mark.page,
        };
        cx.emit(OpenBookmark {
            resume,
            top: r.mark.top,
        });
    }

    /// A short-lived message under the toolbar.
    fn note(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        let msg = msg.into();
        self.notice = Some(msg.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            let _ = this.update(cx, |this, cx| {
                if this.notice.as_ref() == Some(&msg) {
                    this.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn remove(&mut self, i: usize, cx: &mut Context<Self>) {
        let r = &self.rows[i];
        let (source, name, manga, mark) = (
            r.source.clone(),
            r.source_name.clone(),
            r.manga.clone(),
            r.mark.clone(),
        );
        if let Some(path) = crate::thumbs::path(&source, &mark.chapter_url, mark.page) {
            crate::thumbs::remove(&path);
        }
        self.store.update(cx, |store, cx| {
            store.update(&source, &name, &manga, cx, |s| {
                s.toggle_page_bookmark(mark);
            })
        });
    }

    /// The saved page's picture, or the series cover without one
    fn image(&mut self, i: usize, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        let r = &self.rows[i];
        let thumb = crate::thumbs::path(&r.source, &r.mark.chapter_url, r.mark.page)
            .filter(|p| p.is_file());
        if let Some(path) = thumb {
            let key = format!("thumb:{}", path.display());
            return self.covers.get(
                &self.cache,
                Some(Fetch::File(path)),
                Some(&key),
                |b: &mut Bookmarks| &mut b.covers,
                cx,
            );
        }
        let source = self
            .registry
            .read(cx)
            .source_or_saved(&r.source, &r.source_name);
        let url = r.manga["thumbnailUrl"].as_str().map(str::to_string);
        let custom = r.custom_cover.clone();
        self.covers.get_custom(
            &self.cache,
            custom.as_deref(),
            source.installed.then(|| Fetch::Cover(source.clone())),
            url.as_deref(),
            |c| c.folder(&source, &r.title),
            |b: &mut Bookmarks| &mut b.covers,
            cx,
        )
    }

    /// The bookmark mark, which removes it when clicked
    fn badge(&self, i: usize, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        div()
            .id(("bookmark-rm", i))
            .flex_none()
            .size(u(28.))
            .rounded(u(7.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .tooltip(|_, cx| cx.new(|_| crate::Tip("Remove bookmark".into())).into())
            .child(
                gpui::svg()
                    .path("icons/bookmark.svg")
                    .size(u(15.))
                    .text_color(rgb(ACCENT)),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.remove(i, cx);
            }))
    }

    /// Opens on a click, and the series menu on a right click
    fn clicks(
        &self,
        i: usize,
        d: Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        d.cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.open(i, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let r = &this.rows[i];
                    let source = this
                        .registry
                        .read(cx)
                        .source_or_saved(&r.source, &r.source_name);
                    crate::menu::show(source, r.manga.clone(), None, ev.position, cx);
                }),
            )
    }

    fn title(&self, i: usize, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        div()
            .id(("bookmark-title", i))
            .self_start()
            .max_w_full()
            .truncate()
            .text_size(u(13.5))
            .font_weight(FontWeight::SEMIBOLD)
            .child(self.rows[i].title.clone())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.place.opened(i);
                let r = &this.rows[i];
                let source = this
                    .registry
                    .read(cx)
                    .source_or_saved(&r.source, &r.source_name);
                cx.emit(OpenManga {
                    source,
                    manga: r.manga.clone(),
                });
            }))
    }

    fn card(&mut self, i: usize, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let image = self.image(i, cx);
        let w = self.card_w;
        let r = &self.rows[i];
        let (name, place, saved) = (
            r.title.clone(),
            r.place(),
            format!("Saved {}", ago(r.mark.at, now)),
        );
        let frame = div()
            .id(("bookmark", i))
            .w(u(w))
            .flex()
            .flex_col()
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(SURFACE))
            .overflow_hidden()
            .hover(|s| s.border_color(rgb(ACCENT)));
        self.clicks(i, frame, cx)
            .child(
                div()
                    .relative()
                    .child(cover(image, &name, w - 2., w * SHAPE, 0))
                    .child(
                        div()
                            .absolute()
                            .top(u(8.))
                            .right(u(8.))
                            .rounded(u(7.))
                            .bg(rgb(crate::theme::SHADE))
                            .child(self.badge(i, cx)),
                    ),
            )
            .child(
                div()
                    .p(u(10.))
                    .flex()
                    .flex_col()
                    .gap(u(3.))
                    .child(self.title(i, cx))
                    .child(
                        div()
                            .truncate()
                            .text_size(u(12.))
                            .text_color(rgb(ACCENT_TEXT))
                            .child(place),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(u(11.5))
                            .text_color(rgb(FAINT))
                            .child(saved),
                    ),
            )
            .into_any_element()
    }

    fn list_row(&mut self, i: usize, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let image = self.image(i, cx);
        let r = &self.rows[i];
        let (name, chapter, source) = (
            r.title.clone(),
            r.mark.chapter_name.clone(),
            r.source_name.clone(),
        );
        let (page, saved) = (format!("page {}", r.mark.page + 1), ago(r.mark.at, now));
        let frame = div()
            .id(("bookmark", i))
            .flex_1()
            .min_w_0()
            .h(u(ROW_H))
            .px(u(6.))
            .flex()
            .items_center()
            .gap(u(16.))
            .border_b_1()
            .border_color(rgb(RULE))
            .hover(|s| s.bg(rgb(HOVER)));
        let column = |w: f32, text: String| {
            div()
                .flex_none()
                .w(u(w))
                .truncate()
                .text_size(u(13.))
                .text_color(rgb(MUTED))
                .child(text)
        };
        self.clicks(i, frame, cx)
            .child(cover(image, &name, 40., 56., 0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(u(3.))
                    .child(self.title(i, cx))
                    .child(
                        div()
                            .truncate()
                            .text_size(u(13.))
                            .text_color(rgb(MUTED))
                            .child(chapter),
                    ),
            )
            .child(column(160., source))
            .child(column(120., saved))
            .child(
                div()
                    .flex_none()
                    .w(u(80.))
                    .flex()
                    .justify_end()
                    .font_family(crate::fonts::mono())
                    .text_size(u(12.))
                    .text_color(rgb(ACCENT_TEXT))
                    .child(page),
            )
            .child(self.badge(i, cx))
            .into_any_element()
    }

    fn series_picker(&self, cx: &mut Context<Self>) -> gpui::Div {
        let label = self
            .picked
            .as_ref()
            .and_then(|p| self.series.iter().find(|(k, ..)| k == p))
            .map_or_else(|| "All series".to_string(), |(_, title, _)| title.clone());
        let button = control("bookmark-series")
            .child(div().max_w(u(180.)).truncate().child(label))
            .child(chevron())
            .on_click(cx.listener(|this, _, window, cx| {
                if this.menu == Some(Menu::Series) {
                    return this.close_menu(window, cx);
                }
                this.menu_prev = window.focused(cx);
                this.toggle_menu(Menu::Series, cx);
                if this.menu.is_some() {
                    this.series_search.update(cx, |i, cx| {
                        i.clear(cx);
                        i.focus(window, cx);
                    });
                }
            }));
        let menu = (self.menu == Some(Menu::Series)).then(|| {
            let query = self.series_search.read(cx).text.trim().to_lowercase();
            let all = query.is_empty().then(|| {
                entry(
                    "bookmark-series-all",
                    format!("All series ({})", self.total),
                    self.picked.is_none(),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.picked = None;
                    this.close_menu(window, cx);
                    this.changed(cx);
                }))
            });
            let items: Vec<_> = self
                .series
                .iter()
                .enumerate()
                .filter(|(_, (_, title, _))| title.to_lowercase().contains(&query))
                .map(|(n, (key, title, count))| {
                    let (key, on) = (key.clone(), self.picked.as_ref() == Some(key));
                    entry(
                        ("bookmark-series-item", n),
                        format!("{title} ({count})"),
                        on,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.picked = Some(key.clone());
                        this.close_menu(window, cx);
                        this.changed(cx);
                    }))
                })
                .collect();
            gpui::deferred(
                popup("bookmark-series-menu")
                    .left_0()
                    .w(u(300.))
                    .flex()
                    .flex_col()
                    .gap(u(5.))
                    .child(self.series_search.clone())
                    .child(
                        div()
                            .id("bookmark-series-list")
                            .max_h(u(300.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(all)
                            .children(items),
                    )
                    .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                        // The button closes it by itself
                        if !this.series_button.get().contains(&ev.position) {
                            this.close_menu(window, cx);
                        }
                    })),
            )
            .with_priority(2)
        });
        div()
            .relative()
            .flex_none()
            .child(button)
            .child(measure(self.series_button.clone()))
            .children(menu)
    }

    /// The sort's name, and an arrow that turns its order around
    fn sort_picker(&self, cx: &mut Context<Self>) -> gpui::Div {
        let label = SORTS
            .iter()
            .find(|(s, _)| *s == self.sort)
            .map_or("", |(_, l)| *l);
        let turn = if self.ascending {
            std::f32::consts::PI
        } else {
            0.
        };
        let part = |id: &'static str| {
            div()
                .id(id)
                .h_full()
                .flex()
                .items_center()
                .gap(u(10.))
                .cursor_pointer()
        };
        let button = crate::theme::outline(div())
            .h(u(40.))
            .rounded(u(20.))
            .flex()
            .items_center()
            .text_size(u(13.))
            .child(
                part("bookmark-sort")
                    .pl(u(16.))
                    .pr(u(14.))
                    .child(label)
                    .child(chevron())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_menu(Menu::Sort, cx))),
            )
            .child(div().w(px(1.)).h(u(18.)).bg(rgb(LINE)))
            .child(
                part("bookmark-order")
                    .pl(u(12.))
                    .pr(u(14.))
                    .child(
                        gpui::svg()
                            .path("icons/arrow-down.svg")
                            .flex_none()
                            .size(u(14.))
                            .text_color(rgb(MUTED))
                            .with_transformation(gpui::Transformation::rotate(gpui::radians(turn))),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ascending = !this.ascending;
                        this.changed(cx);
                    })),
            );
        let menu = (self.menu == Some(Menu::Sort)).then(|| {
            let items: Vec<_> = SORTS
                .into_iter()
                .enumerate()
                .map(|(n, (sort, label))| {
                    entry(
                        ("bookmark-sort-item", n),
                        label.to_string(),
                        sort == self.sort,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // Newest first for dates, A to Z for titles
                        this.sort = sort;
                        this.ascending = sort == Sort::Title;
                        this.changed(cx);
                    }))
                })
                .collect();
            gpui::deferred(
                popup("bookmark-sort-menu")
                    .right_0()
                    .w(u(180.))
                    .children(items)
                    .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        if !this.sort_button.get().contains(&ev.position) {
                            this.menu = None;
                            cx.notify();
                        }
                    })),
            )
            .with_priority(2)
        });
        div()
            .relative()
            .flex_none()
            .child(button)
            .child(measure(self.sort_button.clone()))
            .children(menu)
    }
}

impl Render for Bookmarks {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Dates and the Recent window go stale while the screen sits open
        if !self.stale && now_ms().saturating_sub(self.built_at) > 60_000 {
            self.stale = true;
        }
        if self.stale {
            self.build(cx);
        }
        let list = self.view.selected == 1;
        let (grid_cols, card_w) = grid(crate::content_width(window), PAD, GAP, MIN_CARD);
        let cols = if list { 1 } else { grid_cols };
        self.card_w = card_w;
        let count = self.rows.len();
        let info = u(20.) + line(13.5) + line(12.) + line(11.5) + u(6.);
        let tall = if list {
            u(ROW_H)
        } else {
            u(card_w * SHAPE) + info + u(GAP) + px(2.)
        };
        self.place.keep(&self.grid, cols, tall, count, window);
        let recent = control("bookmark-recent")
            .child("Recent")
            .when(self.recent, |d| {
                d.bg(rgb(crate::theme::SEL))
                    .text_color(rgb(crate::theme::ON_SEL))
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.recent = !this.recent;
                this.changed(cx);
            }));
        let toolbar = div()
            .px(u(PAD))
            .pb(u(10.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(u(10.))
            .child(self.series_picker(cx))
            .child(recent)
            .child(
                div()
                    .flex_1()
                    .min_w(u(200.))
                    .max_w(u(340.))
                    .child(self.search.clone()),
            )
            .child(
                div()
                    .ml_auto()
                    .flex()
                    .items_center()
                    .gap(u(10.))
                    .child(self.sort_picker(cx))
                    .child(self.view.render(
                        "bookmark-view",
                        cx.listener(|this, i: &usize, _, cx| {
                            this.view.pick(*i);
                            cx.notify();
                        }),
                    )),
            );
        let empty = if self.total == 0 {
            if self.hidden > 0 {
                "All bookmarked pages are hidden by the NSFW setting."
            } else {
                "No bookmarked pages yet. Press B while reading."
            }
        } else {
            "No bookmarks match."
        };
        // What the text filters left out, and what NSFW hides of the total
        let mut head = if count == self.total {
            format!("{} SAVED", self.total)
        } else {
            format!("{count} / {} SAVED", self.total)
        };
        if self.hidden > 0 {
            head = format!("{head} · {} hidden", self.hidden);
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(u(PAD))
                    .pt(u(28.))
                    .pb(u(16.))
                    .child(heading("Bookmarked pages", head)),
            )
            .child(toolbar)
            .children(self.notice.clone().map(|n| {
                div()
                    .px(u(PAD))
                    .pt(u(4.))
                    .text_size(u(13.))
                    .text_color(rgb(crate::theme::BAD))
                    .child(n)
            }))
            .children((count == 0).then(|| {
                div()
                    .px(u(PAD))
                    .pt(u(20.))
                    .text_color(rgb(MUTED))
                    .child(empty)
            }))
            .child(
                div().relative().flex_1().min_h_0().child(
                    uniform_list(
                        "bookmarks",
                        count.div_ceil(cols),
                        cx.processor(move |this, range: Range<usize>, _window, cx| {
                            let now = now_ms();
                            range
                                .map(|row| {
                                    let items: Vec<AnyElement> = (row * cols
                                        ..((row + 1) * cols).min(this.rows.len()))
                                        .map(|i| {
                                            if list {
                                                this.list_row(i, now, cx)
                                            } else {
                                                this.card(i, now, cx)
                                            }
                                        })
                                        .collect();
                                    div()
                                        .w_full()
                                        .h(tall)
                                        .flex()
                                        .gap(u(GAP))
                                        .px(u(PAD))
                                        .py(u(if list { 0. } else { GAP / 2. }))
                                        .children(items)
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.grid)
                    .size_full(),
                ),
            )
            .child(crate::scrollbar(self.grid.clone()))
    }
}
