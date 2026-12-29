//! The button of the downloads in the rail, and the list it opens: what is fetched, what
//! did not come to its end, and what came since the list was open last.

use gpui_kit::{
    AnyElement, ClickEvent, Context, FocusHandle, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::Selectable as _, div, prelude::FluentBuilder as _,
};
use mcsm_ui::{
    Dot, IconName, RingState, icon_button, progress_bar, progress_ring,
    tokens::{self, StyledText as _, color, radius, size, text},
};

use crate::{
    line::so_far,
    parts::said,
    rail::key,
    shell::Shell,
    shown::{Bytes, Failed, Id, Shown, Step},
};

pub(crate) struct Downloads {
    pub(crate) open: bool,
    pub(crate) panel: FocusHandle,
    cancel: FocusHandle,
    /// What had the focus before.
    before: Option<FocusHandle>,
}

impl Downloads {
    pub(crate) fn new(cx: &mut Context<Shell>) -> Downloads {
        Downloads {
            open: false,
            panel: cx.focus_handle(),
            cancel: cx.focus_handle(),
            before: None,
        }
    }
}

/// What is fetched now, and how far that is.
fn fetching(shown: &Shown) -> Option<(&Id, Bytes)> {
    let doing = shown.doing.as_ref()?;
    match doing.step {
        Step::Fetching(bytes) => Some((&doing.id, bytes)),
        _ => None,
    }
}

/// The servers whose files did not come, and why.
fn failed(shown: &Shown) -> Vec<(Id, &'static str)> {
    let said = |id: &Id| match shown.of.get(id)?.failed.as_ref()? {
        Failed::Broken(_) => Some("받다가 끊겼습니다"),
        Failed::Disk(_) => Some("디스크 공간이 모자랍니다"),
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
        let first = match fetching(self.shown(cx)) {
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
            && fetching(self.shown(cx)).is_none()
        {
            self.downloads.panel.focus(window, cx);
        }
    }

    /// The list, and behind it what closes it on a click elsewhere.
    pub(crate) fn downloads_list(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !self.downloads.open {
            return Vec::new();
        }
        let shown = self.shown(cx);
        let mut entries: Vec<AnyElement> = Vec::new();
        if let Some((id, bytes)) = fetching(shown) {
            let name = shown.name(id).to_string();
            let cancel = icon_button("cancel-download", IconName::X, &format!("{name} 받기 취소"))
                .tiny()
                .on_raised()
                .track_focus(&self.downloads.cancel)
                .on_click(cx.listener(|shell, _, _, cx| {
                    shell.launcher.read(cx).desk().cancel();
                }));
            let how_far = match bytes.total {
                0 => "받는 중".to_string(),
                _ => format!("받는 중, {}", so_far(bytes)),
            };
            let bar = progress_bar(part(bytes), format!("{name} {how_far}").into())
                .id("download-bar")
                .on_raised();
            entries.push(
                div()
                    .child(entry(&key(id), &name, &how_far, false).child(cancel))
                    .child(div().mt(size::DOWNLOAD_BAR_ABOVE).child(bar))
                    .into_any_element(),
            );
        }
        for (id, why) in failed(shown) {
            entries.push(entry(&key(&id), shown.name(&id), why, true).into_any_element());
        }
        for id in &shown.fetched {
            let name = shown.name(id);
            if !name.is_empty() {
                entries.push(entry(&key(id), name, "다운로드 완료", false).into_any_element());
            }
        }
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
            .track_focus(&self.downloads.panel)
            .tab_group()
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
            .child(
                div()
                    .mb(size::DOWNLOADS_TITLE_BELOW)
                    .text(text::HEADING)
                    .child("다운로드"),
            )
            .child(
                div()
                    .id("download-entries")
                    .flex()
                    .flex_col()
                    .max_h(size::DOWNLOADS_MAX)
                    .overflow_y_scroll()
                    .when(entries.is_empty(), |this| {
                        this.child(
                            div()
                                .py(size::DOWNLOAD_PAD)
                                .opacity(tokens::POPUP_CAPTION_OPACITY)
                                .child(said("no-downloads", "받는 것이 없습니다")),
                        )
                    })
                    .children(
                        entries
                            .into_iter()
                            .map(|entry| div().py(size::DOWNLOAD_PAD).child(entry)),
                    ),
            )
            .into_any_element();
        vec![backdrop, panel]
    }
}

/// A server, and below it how it stands with its files.
fn entry(key: &str, name: &str, how: &str, fails: bool) -> gpui_kit::Div {
    let how = said(
        SharedString::from(format!("download-{key}")),
        how.to_string(),
    );
    div().flex().items_center().gap(size::DOWNLOAD_GAP).child(
        div()
            .flex_1()
            .min_w_0()
            .child(div().text(text::LABEL).truncate().child(name.to_string()))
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
