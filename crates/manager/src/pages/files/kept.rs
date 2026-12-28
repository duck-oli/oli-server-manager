//! A file of the user's own that an update of a modpack set aside. It is not in
//! the server's folder, so it is shown apart from the folders, and only read.

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Styled as _, Window,
    component::input::{Editor, EditorState},
    div, relative,
};
use mcsm_core::files::TextFile;
use mcsm_ui::{
    BtnStyle, button, card,
    tokens::{StyledText as _, color, size, text},
};

use super::FilesPage;
use crate::{
    messages::{explain, kind_of},
    shell::line,
};

/// The kept file that is shown.
pub(super) struct Mine {
    name: String,
    /// Tells this asking from any later one.
    number: u64,
    /// `None` until it is read.
    state: Option<Entity<EditorState>>,
}

impl FilesPage {
    /// Shows the kept file that the page of contents asked for, once this page
    /// is in front.
    pub(super) fn show_kept_asked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.seen {
            return;
        }
        let asked = self.model.read(cx).kept_at();
        let Some(at) = asked.filter(|at| at.number != self.asked_kept) else {
            return;
        };
        if self.server.as_deref() != Some(&at.server) {
            return;
        }
        let (asked, server, name) = (at.number, at.server.clone(), at.name.clone());
        self.asked_kept = asked;
        // Text that is not saved stays in front.
        if self.open.as_ref().is_some_and(|open| !open.clean()) {
            return;
        }
        self.open = None;
        self.search = None;
        self.rename = None;
        self.tell_edited(cx);
        self.opening += 1;
        let number = self.opening;
        let read = self.model.read(cx).backend().read_kept(&server, &name);
        self.mine = Some(Mine {
            name,
            number,
            state: None,
        });
        let done = move |page: &mut Self,
                         read: mcsm_core::Result<TextFile>,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            if page.mine.as_ref().is_none_or(|mine| mine.number != number) {
                return;
            }
            // Not where the user has gone in the meantime: nothing of it is left.
            if !page.in_place(cx) {
                page.mine = None;
                return;
            }
            let Some(mine) = &mut page.mine else {
                return;
            };
            match read {
                Ok(file) => {
                    let state = cx.new(|cx| {
                        EditorState::new(window, cx)
                            .line_number(false)
                            .folding(false)
                            .indent_guides(false)
                            .default_value(file.text)
                    });
                    state.update(cx, |state, cx| state.focus(window, cx));
                    mine.state = Some(state);
                }
                Err(error) => {
                    tracing::warn!(kind = kind_of(&error), "cannot read a kept file");
                    page.mine = None;
                    page.fail("파일을 열지 못했습니다", vec![explain(&error)], window, cx);
                }
            }
            cx.notify();
        };
        self.then(read, done, window, cx);
        cx.notify();
    }

    fn close_kept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mine = None;
        self.opening += 1;
        self.focus.focus(window, cx);
        self.refresh(window, cx);
        cx.notify();
    }

    fn on_kept_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
            self.close_kept(window, cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn kept_view(&self, mine: &Mine, cx: &mut Context<Self>) -> AnyElement {
        let close = button("close-file", "닫기", BtnStyle::Secondary)
            // The window's own close button is called the same.
            .name("파일 닫기")
            .on_click(cx.listener(|page, _, window, cx| page.close_kept(window, cx)));
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::CONTROL_GAP)
            .mb(size::FILE_BAR_BELOW)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(line("kept-name", format!("보관한 내 파일 / {}", mine.name))),
            )
            .child(
                div()
                    .text_color(color::DIM)
                    .child(line("editor-status", "읽기 전용")),
            )
            .child(close);
        let editor = mine.state.as_ref().map(|state| {
            Editor::new(state)
                .readonly(true)
                .appearance(false)
                .bordered(false)
                .h(relative(1.))
                .aria_label("파일 내용")
                .text(text::CONSOLE)
        });
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_kept_key))
            .child(bar)
            .child(
                card()
                    .flex_1()
                    .min_h_0()
                    .px(size::EDITOR_PAD_X)
                    .py(size::EDITOR_PAD_Y)
                    .children(editor),
            )
            .into_any_element()
    }
}
