//! The button of the downloads in the rail, and the list it opens: what is fetched, what
//! did not come to its end, and what came since the list was open last.

use std::collections::HashSet;

use gpui_kit::{
    AnyElement, ClickEvent, Context, FocusHandle, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, ParentElement as _, Pixels, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::{Button, Selectable as _},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_ui::{
    Dot, IconName, RingState, Rise as _, coming_or_going, focus_mark, icon, icon_button,
    keyed_focus, newcomers, progress_bar, progress_ring, reveal,
    tokens::{self, StyledText as _, color, radius, size, text},
    usable, with_raised_scrollbar,
};

use crate::{
    app::Page,
    line::{gone, so_far},
    parts::said,
    rail::key,
    shell::{Shell, go_on_at},
    shown::{Bytes, Failed, Id, Shown, Step},
};

pub(crate) struct Downloads {
    pub(crate) open: bool,
    pub(crate) panel: FocusHandle,
    cancel: FocusHandle,
    scroll: ScrollHandle,
    /// What had the focus before.
    before: Option<FocusHandle>,
    /// What had come when the list was closed, which it shows while it goes.
    seen: Vec<Id>,
}

impl Downloads {
    pub(crate) fn new(cx: &mut Context<Shell>) -> Downloads {
        Downloads {
            open: false,
            panel: cx.focus_handle(),
            cancel: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            before: None,
            seen: Vec::new(),
        }
    }
}

/// A line of the list, with its bar and what that is called.
type Entry = (Id, gpui_kit::Div, Option<(f32, String)>);

/// What is fetched now, and how far that is.
fn fetching(shown: &Shown) -> Option<(&Id, Bytes)> {
    let doing = shown.doing.as_ref()?;
    match doing.step {
        Step::Fetching(bytes) => Some((&doing.id, bytes)),
        _ => None,
    }
}

/// The work that is stopped here: what is fetched, and any that can be stopped for a
/// server that is listed no more. Its page, which has the button else, is gone, and
/// every other server waits for it.
fn stopped_here(shown: &Shown) -> Option<(&Id, Step)> {
    let doing = shown.doing.as_ref()?;
    let here = match doing.step {
        Step::Fetching(_) => true,
        Step::Checking | Step::Preparing => shown.find(&doing.id).is_none(),
        Step::Starting => false,
    };
    here.then_some((&doing.id, doing.step))
}

/// What such work is called.
fn word(step: Step) -> &'static str {
    match step {
        Step::Checking => "확인하는 중",
        Step::Fetching(_) => "받는 중",
        Step::Preparing | Step::Starting => "켜는 중",
    }
}

/// The servers whose files did not come, and why.
fn failed(shown: &Shown) -> Vec<(Id, String)> {
    let said = |id: &Id| match shown.of.get(id)?.failed.as_ref()? {
        Failed::Broken(_) => Some("받다가 끊겼습니다".to_string()),
        Failed::Gone(file, _) => Some(gone(file)),
        Failed::Disk(_) => Some("디스크 공간이 모자랍니다".to_string()),
        _ => None,
    };
    let servers = shown.servers();
    servers
        .filter_map(|(id, ..)| said(&id).map(|said| (id, said)))
        .collect()
}

fn part(bytes: Bytes) -> f32 {
    bytes.done as f32 / bytes.total.max(1) as f32
}

impl Shell {
    pub(crate) fn downloads_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shown = self.shown(cx);
        let (state, dot, name) = if let Some((_, bytes)) = fetching(shown) {
            let state = match bytes.total {
                0 => RingState::Unknown,
                _ => RingState::Fraction(part(bytes)),
            };
            let name = match state.percent() {
                Some(percent) => format!("다운로드, 받는 중 {percent}%"),
                None => "다운로드, 받는 중".to_string(),
            };
            (state, None, name)
        } else if let Some((_, step)) = stopped_here(shown) {
            let name = format!("다운로드, {}", word(step));
            (RingState::Unknown, None, name)
        } else if !failed(shown).is_empty() {
            (
                RingState::Idle,
                Some(Dot::Fail),
                "다운로드, 받지 못함".into(),
            )
        } else if !shown.fetched.is_empty() {
            (RingState::Idle, Some(Dot::New), "다운로드 완료".into())
        } else {
            (RingState::Idle, None, "다운로드".to_string())
        };
        progress_ring(state, IconName::Download, "받는 중".into())
            .id("downloads")
            .label(name)
            .dot(dot)
            .selected(self.downloads.open)
            .expanded(self.downloads.open)
            .on_click(cx.listener(|shell, _: &ClickEvent, window, cx| {
                shell.toggle_downloads(window, cx);
            }))
    }

    fn toggle_downloads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.downloads.open {
            return self.close_downloads(window, cx);
        }
        self.downloads.open = true;
        self.downloads.before = window.focused(cx);
        let first = match stopped_here(self.shown(cx)) {
            Some(_) => &self.downloads.cancel,
            None => &self.downloads.panel,
        };
        first.focus(window, cx);
        cx.notify();
    }

    /// Closes the list and gives the focus back.
    pub(crate) fn close_downloads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shut_downloads(cx)
            && let Some(before) = self.downloads.before.take()
        {
            before.focus(window, cx);
        }
    }

    fn shut_downloads(&mut self, cx: &mut Context<Self>) -> bool {
        let was_open = std::mem::take(&mut self.downloads.open);
        if was_open {
            self.downloads.seen = self.shown(cx).fetched.clone();
            // What came was there to be seen.
            self.launcher.read(cx).desk().saw_fetched();
            cx.notify();
        }
        was_open
    }

    /// What lies below the list is not to have the focus while it is covered.
    pub(crate) fn focus_left_downloads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.downloads.open
            && window.is_window_active()
            && !self.downloads.panel.contains_focused(window, cx)
            && !self.downloads.cancel.is_focused(window)
        {
            self.shut_downloads(cx);
        }
    }

    /// The button that had the focus goes with the download it was of.
    pub(crate) fn follow_downloads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.downloads.open
            && self.downloads.cancel.is_focused(window)
            && stopped_here(self.shown(cx)).is_none()
        {
            self.downloads.panel.focus(window, cx);
        }
    }

    /// The list, and behind it what closes it on a click elsewhere.
    pub(crate) fn downloads_list(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let open = self.downloads.open;
        let there = coming_or_going("downloads-part", open, window, cx);
        if !open && there <= 0. {
            return Vec::new();
        }
        let shown = self.shown(cx);
        // Each with its bar, which closes when nothing is fetched any more.
        let mut entries: Vec<Entry> = Vec::new();
        if let Some((id, step)) = stopped_here(shown) {
            let name = shown.name(id).to_string();
            let stops = match step {
                Step::Fetching(_) => format!("{name} 받기 취소"),
                _ => format!("{name} 취소").trim_start().to_string(),
            };
            let cancel = icon_button("cancel-download", IconName::X, &stops)
                .tiny()
                .on_raised()
                .track_focus(&self.downloads.cancel)
                .on_click(cx.listener(|shell, _, _, cx| {
                    shell.launcher.read(cx).desk().cancel();
                }));
            let (how_far, bar) = match step {
                Step::Fetching(bytes) if bytes.total > 0 => {
                    let how_far = format!("받는 중, {}", so_far(bytes));
                    let bar = (part(bytes), format!("{name} {how_far}"));
                    (how_far, Some(bar))
                }
                Step::Fetching(bytes) => {
                    let bar = (part(bytes), format!("{name} 받는 중"));
                    ("받는 중".to_string(), Some(bar))
                }
                step => (word(step).to_string(), None),
            };
            let line = entry(&key(id), &name, &how_far, false).child(cancel);
            entries.push((id.clone(), line, bar));
        }
        let mut broken = Vec::new();
        for (id, why) in failed(shown) {
            broken.push((id.clone(), shown.name(&id).to_string(), why));
        }
        let before_fetched = entries.len();
        let fetched = match open {
            true => &shown.fetched,
            false => &self.downloads.seen,
        };
        for id in fetched {
            let name = shown.name(id);
            if !name.is_empty() {
                let line = entry(&key(id), name, "다운로드 완료", false).child(icon(
                    IconName::Check,
                    size::ICON,
                    color::TEXT,
                ));
                entries.push((id.clone(), line, None));
            }
        }
        // What did not come leads to its server, where the way on is.
        let broken = broken.into_iter().map(|(id, name, why)| {
            let line = entry(&key(&id), &name, &why, true);
            let button = SharedString::from(format!("download-open-{}", key(&id)));
            let focus = keyed_focus(&button.clone().into(), window, cx);
            let to = id.clone();
            let opens = Button::new(button)
                .track_focus(&focus)
                .accessibility_label(format!("{name}, {why}"))
                .relative()
                .w_full()
                .gap(size::DOWNLOAD_GAP)
                .rounded(radius::CONTROL)
                .hover(|style| style.bg(color::OVER))
                .cursor_pointer()
                .text_left()
                .child(line.flex_1().min_w_0())
                .child(icon(IconName::ChevronRight, size::ICON, color::TEXT))
                .children(focus_mark(&focus, radius::CONTROL, window))
                .on_click(cx.listener(move |shell, event, window, cx| {
                    shell.close_downloads(window, cx);
                    shell.open(Page::Server(to.clone()), cx);
                    go_on_at(&shell.server.go, event, window, cx);
                }));
            (id, div().flex().child(opens), None)
        });
        let broken: Vec<_> = broken.collect();
        entries.splice(before_fetched..before_fetched, broken);
        let ids = entries.iter().map(|(id, ..)| id.clone());
        let came = newcomers("download-came", "downloads", ids, window, cx);
        let mut barred = HashSet::new();
        let entries: Vec<_> = entries
            .into_iter()
            .map(|(id, line, bar)| {
                // One that was fetched before and is fetched again has two lines.
                let bar = barred.insert(id.clone()).then(|| {
                    let name = SharedString::from(format!("download-bar-{}", key(&id)));
                    reveal(name, bar, |(part, name), _, _| {
                        let bar = progress_bar(part, name.into())
                            .id("download-bar")
                            .on_raised();
                        div().mt(size::DOWNLOAD_BAR_ABOVE).child(bar)
                    })
                });
                div()
                    .py(size::DOWNLOAD_PAD)
                    .risen(came.get(&id).copied().unwrap_or(1.), Pixels::ZERO)
                    .child(div().flex().flex_col().child(line).children(bar))
            })
            .collect();
        let backdrop = div()
            .absolute()
            .top(size::TITLE_BAR)
            .left_0()
            .right_0()
            .bottom_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _: &MouseDownEvent, window, cx| {
                    shell.close_downloads(window, cx);
                }),
            )
            .into_any_element();
        let panel = div()
            .id("download-list")
            .test_support()
            .role(Role::Dialog)
            .aria_label("받는 파일 목록")
            .when(open, |this| {
                this.track_focus(&self.downloads.panel).tab_group()
            })
            .absolute()
            .left(size::DOWNLOADS_LEFT)
            .bottom(size::DOWNLOADS_BOTTOM)
            .w(size::DOWNLOADS)
            .p(size::POPUP_PAD)
            .flex()
            .flex_col()
            .rounded(radius::CARD)
            .bg(color::RAISED)
            .occlude()
            // It is held by its lower edge, which is what comes up.
            .when(there < 1., |this| {
                this.bottom(size::DOWNLOADS_BOTTOM - size::OPENING * (1. - there))
                    .opacity(there)
            })
            .child(
                div()
                    .mb(size::DOWNLOADS_TITLE_BELOW)
                    .text(text::HEADING)
                    .child("다운로드"),
            )
            .child(
                // The bar stands in the margin of the list.
                with_raised_scrollbar(
                    div()
                        .id("download-entries")
                        .test_support()
                        .flex()
                        .flex_col()
                        .max_h(size::DOWNLOADS_MAX)
                        .pr(size::BAR_ROOM)
                        .overflow_y_scroll()
                        .track_scroll(&self.downloads.scroll)
                        .when(entries.is_empty(), |this| {
                            this.child(
                                div()
                                    .py(size::DOWNLOAD_PAD)
                                    .opacity(tokens::POPUP_CAPTION_OPACITY)
                                    .child(said("no-downloads", "받는 파일이 없습니다")),
                            )
                        })
                        .children(entries),
                    "download-bar",
                    &self.downloads.scroll,
                    Pixels::ZERO,
                )
                .mr(-size::BAR_ROOM),
            );
        let panel = usable("downloads", open, panel, window, cx).into_any_element();
        // What it was over can be pressed as soon as it goes.
        match open {
            true => vec![backdrop, panel],
            false => vec![panel],
        }
    }
}

/// A server, and below it how it stands with its files. One that is listed no more
/// has no name.
fn entry(key: &str, name: &str, how: &str, fails: bool) -> gpui_kit::Div {
    let how = said(
        SharedString::from(format!("download-{key}")),
        how.to_string(),
    );
    div().flex().items_center().gap(size::DOWNLOAD_GAP).child(
        div()
            .flex_1()
            .min_w_0()
            .when(!name.is_empty(), |this| {
                this.child(div().text(text::LABEL).truncate().child(name.to_string()))
            })
            .child(
                div()
                    .text(text::CAPTION)
                    .tabular()
                    .map(|this| match fails {
                        true => this.text_color(color::FAIL),
                        false => this.opacity(tokens::POPUP_CAPTION_OPACITY),
                    })
                    .child(how),
            ),
    )
}
