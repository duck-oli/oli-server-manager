//! What puts those on a server off it, such as [끄기] and [다시 시작]: with
//! anyone on, the user is asked first, wherever it was pressed.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    App, Entity, ParentElement as _, SharedString, Styled as _, Window, component::WindowExt as _,
    div, prelude::FluentBuilder as _,
};
use mcsm_core::run::RunState;
use mcsm_ui::{reveal, 
    BtnStyle, dialog,
    tokens::{color, size},
};

use crate::{app::AppModel, shell::line};

/// The question for one thing that puts them off.
pub(crate) struct PutOff {
    pub(crate) title: String,
    /// The answer that goes on, named like what was pressed.
    pub(crate) yes: SharedString,
    /// A line below how many are on, while anyone is.
    pub(crate) more: Option<SharedString>,
}

/// "3명이 접속해 있습니다", if anyone is.
pub(crate) fn players_line(online: u32) -> Option<String> {
    (online > 0).then(|| format!("{online}명이 접속해 있습니다"))
}

/// Does `then` for the server `id`: at once if nobody is on it or the number is
/// not known, and else once the user has said so. It is given once. The number
/// follows who comes and goes while it is asked.
pub(crate) fn ask_if_anyone(
    model: &Entity<AppModel>,
    id: &str,
    asked: PutOff,
    window: &mut Window,
    cx: &mut App,
    then: impl Fn(&mut Window, &mut App) + 'static,
) {
    let read = model.read(cx);
    // Nobody can be on one that is not yet, or no longer, ready.
    if !matches!(read.status_of(id), Some(RunState::Running { .. })) {
        then(window, cx);
        return;
    }
    // Asked anew: what the model has of a server that no page shows is old.
    let overview = read.backend().overview(id);
    window
        .spawn(cx, async move |cx| {
            let mut overview = overview.await;
            let online = Rc::new(Cell::new(overview.borrow_and_update().players.online));
            let watched = Rc::downgrade(&online);
            let opened = cx.update(|window, cx| {
                if online.get() == 0 {
                    then(window, cx);
                } else if !window.has_active_dialog(cx) {
                    // A second press finds the question there.
                    ask(asked, online, then, window, cx);
                }
            });
            if opened.is_err() {
                return;
            }
            // Until the question, which holds the number, is gone.
            while overview.changed().await.is_ok() {
                let Some(online) = watched.upgrade() else {
                    break;
                };
                online.set(overview.borrow_and_update().players.online);
                if cx.update(|window, _| window.refresh()).is_err() {
                    break;
                }
            }
        })
        .detach();
}

fn ask(
    asked: PutOff,
    online: Rc<Cell<u32>>,
    then: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let PutOff { title, yes, more } = asked;
    let done = Cell::new(false);
    dialog(title)
        .body(move |_, _| {
            let players = players_line(online.get());
            let more = more.clone().filter(|_| players.is_some());
            div()
                .flex()
                .flex_col()
                .gap(size::DIALOG_GAP)
                .text_color(color::DIM)
                // The line closes when the last one has left.
                .child(
                    reveal("put-off-players-row", players, |players, _, _| {
                        line("put-off-players", players)
                    })
                    .gap(size::DIALOG_GAP),
                )
                .when_some(more, |this, more| this.child(line("put-off-more", more)))
        })
        .cancel_first()
        .action(yes, BtnStyle::Primary, move |window, cx| {
            if !done.replace(true) {
                then(window, cx);
            }
            true
        })
        .open(window, cx);
}

/// [끄기] of the server `id`.
pub(crate) fn stop(model: &Entity<AppModel>, id: &str, window: &mut Window, cx: &mut App) {
    let name = model.read(cx).name_of(id);
    let asked = PutOff {
        title: format!("'{name}' 서버를 끌까요?"),
        yes: "끄기".into(),
        more: None,
    };
    let (of, server) = (model.clone(), id.to_string());
    ask_if_anyone(model, id, asked, window, cx, move |_, cx| {
        of.update(cx, |model, cx| {
            // It can have ended while this was asked.
            if !model.status_of(&server).is_some_and(|state| state.is_off()) {
                model.stop(&server, cx);
            }
        });
    });
}

/// [다시 시작] of the server `id`.
pub(crate) fn restart(model: &Entity<AppModel>, id: &str, window: &mut Window, cx: &mut App) {
    let name = model.read(cx).name_of(id);
    let asked = PutOff {
        title: format!("'{name}' 서버를 다시 시작할까요?"),
        yes: "다시 시작".into(),
        more: None,
    };
    let (of, server) = (model.clone(), id.to_string());
    ask_if_anyone(model, id, asked, window, cx, move |_, cx| {
        of.update(cx, |model, cx| {
            // What has ended meanwhile is not started again.
            let runs = matches!(model.status_of(&server), Some(RunState::Running { .. }));
            if runs && !model.busy_starting(&server) {
                model.restart(&server, cx);
            }
        });
    });
}
