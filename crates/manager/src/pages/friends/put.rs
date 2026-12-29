//! The window for the host's own files: where to let them go, and the button
//! that picks them. What is chosen is put into the tab the window was opened on.

use std::{cell::Cell, path::PathBuf, rc::Rc};

use gpui_kit::{
    AppContext as _, Context, ExternalPaths, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Render, Styled as _, TestSupportExt as _, WeakEntity,
    Window,
    component::{WindowExt as _, dialog::DialogId},
    div,
};
use mcsm_ui::{
    BtnStyle, button, dialog,
    tokens::{StyledText as _, color, radius, size, text as style},
};

use super::{FriendsPage, Tab, text};
use crate::{pages::files::pointer_is_back, shell::line};

impl FriendsPage {
    pub(super) fn open_put_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(server), Some(place)) = (self.server.clone(), self.tab().place()) else {
            return;
        };
        let tab = self.tab();
        let title = format!("{} 파일 넣기", text::name(place));
        let page = cx.entity().downgrade();
        let id = Rc::new(Cell::new(None));
        let view = cx.new(|_| PutWindow {
            page,
            server,
            tab,
            dialog: id.clone(),
        });
        let body = view.clone();
        let opened = dialog(title)
            .body(move |_, _| body.clone())
            .cancel_label("닫기")
            .open(window, cx);
        id.set(Some(opened));
        self.put_window = Some(opened);
    }

    /// Closes the window for own files, which is of the server and tab that
    /// were shown.
    pub(super) fn close_put_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.put_window.take() {
            window.close_dialog_by_id(id, cx);
        }
    }
}

struct PutWindow {
    page: WeakEntity<FriendsPage>,
    server: String,
    tab: Tab,
    dialog: Rc<Cell<Option<DialogId>>>,
}

impl PutWindow {
    /// Closes the window and has the page put these in.
    fn hand_over(&mut self, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if files.is_empty() {
            return;
        }
        if let Some(id) = self.dialog.get() {
            window.close_dialog_by_id(id, cx);
        }
        let (page, server, tab) = (self.page.clone(), self.server.clone(), self.tab);
        window.defer(cx, move |window, cx| {
            let _ = page.update(cx, |page, cx| {
                page.put_window = None;
                // Never into another server or tab than it was opened for.
                if page.server.as_ref() == Some(&server) && page.shown && page.tab() == tab {
                    page.put_files(files, window, cx);
                }
            });
        });
    }

    fn pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("넣기".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Ok(Ok(Some(files))) = chosen {
                    this.hand_over(files, window, cx);
                }
            });
        })
        .detach();
    }
}

impl Render for PutWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("friends-put-zone")
            .test_support()
            .flex()
            .flex_col()
            .items_center()
            .gap(size::PUT_GAP)
            .py(size::PUT_PAD_Y)
            .px(size::PUT_PAD_X)
            .rounded(radius::CARD)
            .bg(color::MAIN)
            .on_drag_move::<ExternalPaths>(|_, window, cx| pointer_is_back(window, cx))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::RAISED))
            .on_drop(cx.listener(|this, dropped: &ExternalPaths, window, cx| {
                this.hand_over(dropped.paths().to_vec(), window, cx);
            }))
            .child(
                div()
                    .text(style::LABEL)
                    .child(line("friends-put-words", "파일을 여기에 놓으세요")),
            )
            .child(
                button("friends-put-files", "파일 고르기", BtnStyle::Secondary)
                    .on_click(cx.listener(|this, _, window, cx| this.pick(window, cx))),
            )
    }
}
