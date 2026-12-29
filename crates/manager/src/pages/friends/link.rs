//! The invite link: copying it, and making a new one, which cuts off everyone
//! who came by the one before. The link goes to the clipboard and nowhere else.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui_kit::{
    App, ClipboardItem, Context, ParentElement as _, Styled as _, Window,
    component::dialog::DialogId, div,
};
use mcsm_ui::{
    BtnStyle, IconName, context_menu, dialog, menu_entry, reveal,
    tokens::{color, size},
};

use tokio::sync::watch;

use super::{FriendsPage, text};
use crate::shell::line;

impl FriendsPage {
    /// Puts the link on the clipboard, and says how many servers it shows.
    pub(super) fn copy_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.model.read(cx).backend().clone();
        let made = backend.invite_link();
        let shown = backend.shown_to_friends();
        let here = self.choices().is_some_and(|choices| choices.shown);
        let exchanges = self.model.read(cx).link_exchanges();
        cx.spawn_in(window, async move |page, cx| {
            let made = made.await;
            let shown = shown.await;
            let _ = page.update_in(cx, |page, window, cx| {
                // An exchange has begun since: this is the link of before it.
                if page.model.read(cx).link_exchanges() != exchanges {
                    return;
                }
                match made {
                    Ok(link) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(link));
                        page.say(text::copied(here, shown), None, window, cx);
                    }
                    Err(error) => page.failed("복사하지 못했습니다", &error, cx),
                }
            });
        })
        .detach();
    }

    pub(super) fn link_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.below("link") else {
            return;
        };
        let page = cx.entity().downgrade();
        let new = menu_entry(
            "friends-new-link",
            "링크 새로 만들기",
            IconName::RotateCw,
            move |_, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.model.update(cx, |model, cx| model.ask_new_link(cx));
                });
            },
        );
        context_menu("초대 링크 메뉴")
            .entry(new)
            .open(at, window, cx);
    }
}

/// Asks, with how many are on: whom a new link cuts off. The number follows who
/// comes and goes while it is asked.
pub(crate) fn new_link_dialog(
    mut friends: watch::Receiver<usize>,
    answer: impl Fn(bool, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) -> DialogId {
    let on = Rc::new(Cell::new(*friends.borrow_and_update()));
    let watched = Rc::downgrade(&on);
    // Ends with the question, which holds the number.
    let watching: Rc<RefCell<Option<gpui_kit::Task<()>>>> = Rc::default();
    let task = window.spawn(cx, async move |cx| {
        while friends.changed().await.is_ok() {
            let Some(on) = watched.upgrade() else {
                break;
            };
            on.set(*friends.borrow_and_update());
            if cx.update(|window, _| window.refresh()).is_err() {
                break;
            }
        }
    });
    *watching.borrow_mut() = Some(task);
    let refused = answer.clone();
    dialog("초대 링크를 새로 만들까요?")
        .body(move |_, _| {
            let _held = &watching;
            let cut = (on.get() > 0).then(|| format!("친구 {}명의 접속이 끊깁니다.", on.get()));
            div()
                .flex()
                .flex_col()
                .gap(size::DIALOG_GAP)
                .text_color(color::DIM)
                .child(line(
                    "new-link-old",
                    "전에 준 링크로는 더 들어올 수 없습니다.",
                ))
                .child(
                    reveal("new-link-cut-row", cut, |cut, _, _| {
                        line("new-link-cut", cut)
                    })
                    .gap(size::DIALOG_GAP),
                )
        })
        .cancel_first()
        .on_cancel(move |_, cx| refused(false, cx))
        .action("새로 만들기", BtnStyle::Primary, move |_, cx| {
            answer(true, cx);
            true
        })
        .open(window, cx)
}
