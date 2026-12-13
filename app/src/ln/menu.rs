//! Right-click menu for light novels.

use super::plugins::Plugins;
use super::store::{LnStore, Novel};
use super::{OpenNovel, ReadChapter};
use crate::store::Store;
use crate::{ACCENT_TEXT, HOVER, LINE, MUTED, SURFACE, u};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, EventEmitter, Global, InteractiveElement, IntoElement, ParentElement,
    Pixels, Point, Render, StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder, px, rgb,
};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone)]
struct Target {
    source: String,
    source_name: String,
    path: String,
    name: String,
    cover: String,
}

pub struct NovelMenu {
    store: Entity<LnStore>,
    main: Entity<Store>,
    plugins: Entity<Plugins>,
    open: Option<(Target, Point<Pixels>)>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<OpenNovel> for NovelMenu {}
impl EventEmitter<ReadChapter> for NovelMenu {}

struct Shared(Entity<NovelMenu>);
impl Global for Shared {}

pub fn init(store: Entity<LnStore>, main: Entity<Store>, plugins: Entity<Plugins>, cx: &mut App) -> Entity<NovelMenu> {
    let menu = cx.new(|cx| NovelMenu {
        _subs: vec![cx.observe(&store, |_, _, cx| cx.notify()), cx.observe(&main, |_, _, cx| cx.notify())],
        store,
        main,
        plugins,
        open: None,
    });
    cx.set_global(Shared(menu.clone()));
    menu
}

pub fn show(source: String, source_name: String, path: String, name: String, cover: String, at: Point<Pixels>, cx: &mut App) {
    if !cx.has_global::<Shared>() {
        return;
    }
    cx.global::<Shared>().0.clone().update(cx, |m, cx| {
        m.open = Some((Target { source, source_name, path, name, cover }, at));
        cx.notify();
    });
}

impl NovelMenu {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.open = None;
        cx.notify();
    }

    fn ensure_stored(&self, t: &Target, cx: &mut Context<Self>) {
        if self.store.read(cx).get(&t.source, &t.path).is_none() {
            let n = Novel {
                source: t.source.clone(),
                source_name: t.source_name.clone(),
                path: t.path.clone(),
                name: t.name.clone(),
                cover: t.cover.clone(),
                ..Default::default()
            };
            self.store.update(cx, |s, cx| s.remember(n, cx));
        }
    }

    /// Browse adds have no chapters, so fetch them.
    fn add(&mut self, cx: &mut Context<Self>) {
        let Some((t, _)) = self.open.take() else { return };
        self.ensure_stored(&t, cx);
        self.store.update(cx, |s, cx| s.set_in_library(&t.source, &t.path, true, cx));
        cx.notify();
        let known = self.store.read(cx).get(&t.source, &t.path).is_some_and(|n| !n.chapters.is_empty());
        if known {
            return;
        }
        let Some(src) = self.plugins.update(cx, |p, _| p.source(&t.source)) else { return };
        let store = self.store.clone();
        cx.spawn(async move |_, cx| {
            let Ok(d) = super::guarded(cx, || src.novel(&t.path)).await else { return };
            store.update(cx, |store, cx| {
                let Some(mut novel) = store.get(&t.source, &t.path).cloned() else { return };
                if !d.name.is_empty() { novel.name = d.name; }
                if !d.cover.is_empty() { novel.cover = d.cover; }
                if !d.summary.is_empty() { novel.summary = d.summary; }
                if !d.author.is_empty() { novel.author = d.author; }
                if !d.status.is_empty() { novel.status = d.status; }
                if !d.genres.is_empty() { novel.genres = d.genres; }
                if !d.chapters.is_empty() {
                    novel.chapters = Arc::new(d.chapters);
                }
                store.remember(novel, cx);
            });
        })
        .detach();
    }

    fn resume(&mut self, cx: &mut Context<Self>) {
        let Some((t, _)) = self.open.take() else { return };
        cx.notify();
        let chapter = self.store.read(cx).get(&t.source, &t.path).and_then(|n| {
            n.resume_at().and_then(|(i, _)| n.chapters.get(i)).map(|c| c.path.clone())
        });
        match chapter {
            Some(chapter) => cx.emit(ReadChapter { source: t.source, path: t.path, chapter }),
            None => cx.emit(OpenNovel { source: t.source, path: t.path }),
        }
    }

    fn open_novel(&mut self, cx: &mut Context<Self>) {
        let Some((t, _)) = self.open.take() else { return };
        cx.notify();
        cx.emit(OpenNovel { source: t.source, path: t.path });
    }

    fn mark_all(&mut self, paths: &[String], read: bool, cx: &mut Context<Self>) {
        let Some((t, _)) = self.open.take() else { return };
        self.ensure_stored(&t, cx);
        self.store.update(cx, |s, cx| s.edit(&t.source, &t.path, cx, |n| n.mark(paths, read)));
        cx.notify();
    }

    /// Offers to undo a removal from the library.
    fn undo_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let store = self.store.read(cx);
        let message = match store.library_undo() {
            [] => return None,
            [one] => format!("Removed {} from library.", one.name),
            many => format!("Removed {} novels from library.", many.len()),
        };
        let bottom = if crate::update::pending(self.main.read(cx)).is_some() { 76. } else { 24. };
        let (undo, dismiss) = (self.store.clone(), self.store.clone());
        Some(
            div()
                .id("ln-library-undo")
                .occlude()
                .absolute()
                .bottom(u(bottom))
                .right(u(24.))
                .h(u(52.))
                .max_w(u(480.))
                .pl(u(22.))
                .pr(u(12.))
                .flex()
                .items_center()
                .gap(u(14.))
                .rounded(u(26.))
                .border_1()
                .border_color(rgb(LINE))
                .bg(rgb(SURFACE))
                .shadow_lg()
                .child(div().min_w_0().truncate().text_size(u(13.)).text_color(rgb(crate::BODY)).child(message))
                .child(crate::catalog::small_button("ln-library-undo-button", "Undo", true).on_click(move |_, _, cx| {
                    undo.update(cx, |s, cx| s.undo_library_removal(cx));
                }))
                .child(
                    div()
                        .id("ln-library-undo-dismiss")
                        .flex_none()
                        .size(u(24.))
                        .rounded(u(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(rgb(MUTED))
                        .hover(|s| s.bg(rgb(HOVER)).text_color(rgb(crate::TEXT)))
                        .child(gpui::svg().path("icons/win-close.svg").size(u(12.)).text_color(rgb(MUTED)))
                        .on_click(move |_, _, cx| dismiss.update(cx, |s, cx| s.dismiss_library_undo(cx))),
                )
                .into_any_element(),
        )
    }

    fn panel(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (t, at) = self.open.clone()?;
        let saved = self.store.read(cx).get(&t.source, &t.path);
        let chapters = saved.map(|n| n.chapters.clone()).unwrap_or_default();
        let flags = saved.map(Novel::read_flags).unwrap_or_default();
        let has_chapters = !chapters.is_empty();
        let started = saved.is_some_and(|n| n.progress.is_some());
        let in_library = saved.is_some_and(|n| n.in_library);
        let unread = flags.contains(&false);
        let any_read = flags.contains(&true);
        let paths: Rc<Vec<String>> = Rc::new(chapters.iter().map(|c| c.path.clone()).collect());
        let (all_read, all_unread) = (paths.clone(), paths);
        let item = |id: &'static str, label: &'static str| {
            div().id(id).px(u(12.)).py(u(7.)).rounded(u(6.)).text_size(u(13.)).cursor_pointer().hover(|s| s.bg(rgb(HOVER))).child(label)
        };
        let rule = || div().my(u(4.)).h(px(1.)).bg(rgb(LINE));
        let menu = div()
            .id("ln-novel-actions")
            .occlude()
            .w(u(230.))
            .p(u(5.))
            .rounded(u(10.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(SURFACE))
            .shadow_lg()
            .when(has_chapters, |d| {
                d.child(item("ln-menu-resume", if started { "Continue reading" } else { "Start reading" }).on_click(cx.listener(|this, _, _, cx| this.resume(cx))))
            })
            .child(item("ln-menu-open", "Open novel").on_click(cx.listener(|this, _, _, cx| this.open_novel(cx))))
            .when(has_chapters, |d| {
                d.child(rule())
                    .when(unread, |d| d.child(item("ln-menu-mark-read", "Mark all as read").on_click(cx.listener(move |this, _, _, cx| this.mark_all(&all_read, true, cx)))))
                    .when(any_read, |d| d.child(item("ln-menu-mark-unread", "Mark all as unread").on_click(cx.listener(move |this, _, _, cx| this.mark_all(&all_unread, false, cx)))))
            })
            .child(rule())
            .when(started, |d| {
                d.child(item("ln-menu-forget", "Remove from history").on_click(cx.listener(|this, _, _, cx| {
                    let Some((t, _)) = this.open.take() else { return };
                    this.store.update(cx, |s, cx| s.remove_from_history(&t.source, &t.path, cx));
                    cx.notify();
                })))
            })
            .map(|d| {
                if in_library {
                    d.child(item("ln-menu-remove", "Remove from library").text_color(rgb(ACCENT_TEXT)).on_click(cx.listener(|this, _, _, cx| {
                        let Some((t, _)) = this.open.take() else { return };
                        this.store.update(cx, |s, cx| s.remove_from_library(&t.source, &t.path, cx));
                        cx.notify();
                    })))
                } else {
                    d.child(item("ln-menu-add", "Add to library").on_click(cx.listener(|this, _, _, cx| this.add(cx))))
                }
            })
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close(cx)));
        Some(gpui::deferred(gpui::anchored().position(at).snap_to_window_with_margin(u(8.)).child(menu)).with_priority(2).into_any_element())
    }
}

impl Render for NovelMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().absolute().top_0().left_0().size_full().children(self.undo_pill(cx)).children(self.panel(cx))
    }
}
