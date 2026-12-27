//! Removing a server: from the list only, or with its folder into the Recycle
//! Bin. Also for a server whose `server.json` cannot be read, on the card the
//! shell shows for it.

use std::path::PathBuf;

use gpui_kit::{
    App, Context, Div, Entity, IntoElement, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{Error, files::RelPath, jobs::JobState};
use mcsm_ui::{
    BtnStyle, IconName, button, dialog,
    tokens::{StyledText as _, color, size, text},
};

use super::{SettingsPage, run::note};
use crate::{
    app::{AppModel, Page},
    messages::{Notice, explain, kind_of},
    open::Place,
    shell::line,
};

const RUNNING: &str = "서버를 끈 뒤에 삭제할 수 있습니다";
const BUSY: &str = "받는 중인 작업이 끝난 뒤에 삭제할 수 있습니다";
const KEPT: &str = "파일은 그대로 남습니다. 서버 추가에서 이 폴더를 고르면 다시 넣을 수 있습니다";

/// Why the server cannot be removed now.
fn held(model: &AppModel, id: &str) -> Option<&'static str> {
    if model.live().iter().any(|live| live == id) {
        return Some(RUNNING);
    }
    let busy = model
        .downloads()
        .any(|job| matches!(job.state, JobState::Active) && job.server_id.as_deref() == Some(id));
    busy.then_some(BUSY)
}

/// The server is gone from the list: what was typed for it goes with it.
fn gone(model: &Entity<AppModel>, cx: &mut App) {
    model.update(cx, |model, cx| {
        model.set_edited(false);
        model.open(Page::Overview, cx);
        model.reload(cx);
    });
}

/// Asks whether the server `id` is to be taken off the list.
fn ask_forget(model: Entity<AppModel>, id: String, name: &str, window: &mut Window, cx: &mut App) {
    dialog(format!("'{name}' 서버를 목록에서 뺄까요?"))
        .text(KEPT)
        .action("목록에서 빼기", BtnStyle::Secondary, move |_, cx| {
            forget(&model, id.clone(), cx);
            true
        })
        .open(window, cx);
}

fn forget(model: &Entity<AppModel>, id: String, cx: &mut App) {
    let read = model.read(cx);
    // It can have been started since the question came up.
    if held(read, &id).is_some() {
        return;
    }
    let done = read.backend().forget(&id);
    let model = model.clone();
    cx.spawn(async move |cx| {
        let done = done.await;
        cx.update(|cx| match done {
            Ok(()) => gone(&model, cx),
            Err(error) => {
                tracing::warn!(kind = kind_of(&error), "cannot take a server off the list");
                model.update(cx, |model, cx| {
                    model.fail("목록에서 빼지 못했습니다", vec![explain(&error)], cx);
                });
            }
        });
    })
    .detach();
}

/// What the card of a server that cannot be read offers.
pub fn broken_buttons(
    model: &Entity<AppModel>,
    id: &str,
    name: &str,
    cx: &App,
) -> impl IntoElement + use<> {
    let why = held(model.read(cx), id);
    let (open, of) = (model.clone(), id.to_string());
    let (forgot, id, name) = (model.clone(), id.to_string(), name.to_string());
    div()
        .flex()
        .gap(size::CONTROL_GAP)
        .child(
            button("broken-explorer", "탐색기로 열기", BtnStyle::Secondary)
                .icon(IconName::FolderOpen)
                .on_click(move |_, _, cx| {
                    open.update(cx, |model, cx| {
                        model.open_place(&of, Place::Folder(RelPath::root()), cx);
                    });
                }),
        )
        .child(
            button("broken-forget", "목록에서 빼기", BtnStyle::Secondary)
                .disabled(why.is_some())
                .when_some(why, |button, why| button.reason(why))
                .on_click(move |_, window, cx| {
                    ask_forget(forgot.clone(), id.clone(), &name, window, cx);
                }),
        )
}

impl SettingsPage {
    /// The folder of the server, as the user chose it.
    pub(super) fn folder(&self, cx: &Context<Self>) -> Option<PathBuf> {
        let item = self.model.read(cx).selected()?;
        (Some(&item.id) == self.server.as_ref()).then(|| item.dir.clone())
    }

    fn ask_remove(&mut self, trash: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, dir)) = self.server.clone().zip(self.folder(cx)) else {
            return;
        };
        let name = self.model.read(cx).name_of(&id);
        if !trash {
            ask_forget(self.model.clone(), id, &name, window, cx);
            return;
        }
        let page = cx.entity().downgrade();
        dialog(format!("'{name}' 서버를 휴지통으로 보낼까요?"))
            .text(format!(
                "{}\n폴더를 통째로 휴지통에 넣고, 서버 목록에서도 뺍니다.",
                dir.display()
            ))
            .action(
                "휴지통으로 보내기",
                BtnStyle::Danger,
                move |window, cx| {
                    let _ = page.update(cx, |page, cx| page.trash(id.clone(), window, cx));
                    true
                },
            )
            .open(window, cx);
    }

    fn trash(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        if held(model, &id).is_some() {
            return;
        }
        let done = model.backend().trash(&id);
        self.removal = None;
        cx.spawn_in(window, async move |page, cx| {
            let done = done.await;
            let _ = page.update(cx, |page, cx| match done {
                Ok(()) => gone(&page.model, cx),
                Err(error) => {
                    // The reason of the system is not for the screen or the log.
                    tracing::warn!(kind = kind_of(&error), "cannot move a server to the bin");
                    if page.server.as_ref() == Some(&id) {
                        page.removal = Some(match error {
                            Error::Trash { .. } => Notice {
                                what: "휴지통에 넣지 못해 아무것도 지우지 않았습니다.".into(),
                                fix: "탐색기에서 폴더를 지워 주세요.".into(),
                            },
                            error => explain(&error),
                        });
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// The last line of the tab of the start.
    pub(super) fn remove_row(&self, cx: &mut Context<Self>) -> Div {
        let why = self
            .server
            .as_ref()
            .and_then(|id| held(self.model.read(cx), id));
        let choice = |id: &'static str, label: &'static str, style, trash: bool| {
            button(id, label, style)
                .disabled(why.is_some())
                .when_some(why, |button, why| button.reason(why))
                .on_click(cx.listener(move |page, _, window, cx| {
                    page.ask_remove(trash, window, cx);
                }))
        };
        let buttons = [
            choice("forget", "목록에서 빼기", BtnStyle::Secondary, false),
            choice("trash", "휴지통으로 보내기", BtnStyle::Danger, true),
        ];
        let refused = self.removal.as_ref().map(|notice| {
            div()
                .flex()
                .items_center()
                .gap(size::FORM_ROW_GAP)
                .pb(size::FORM_ROW_PAD)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text(text::CAPTION)
                        .text_color(color::FAIL)
                        .child(line(
                            "remove-refused",
                            format!("{} {}", notice.what, notice.fix),
                        )),
                )
                .child(
                    button("remove-explorer", "탐색기로 열기", BtnStyle::Secondary)
                        .small()
                        .on_click(cx.listener(|page, _, _, cx| {
                            let Some(id) = page.server.clone() else {
                                return;
                            };
                            page.model.update(cx, |model, cx| {
                                model.open_place(&id, Place::Folder(RelPath::root()), cx);
                            });
                        })),
                )
        });
        div()
            .child(
                div()
                    .w_full()
                    .min_h(size::FORM_ROW)
                    .py(size::FORM_ROW_PAD)
                    .flex()
                    .items_center()
                    .gap(size::FORM_ROW_GAP)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().text(text::LABEL).child("서버 삭제"))
                            .child(note(
                                "remove-note",
                                why.unwrap_or("목록에서만 빼거나, 폴더를 휴지통으로 보냅니다"),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(size::CONTROL_GAP)
                            .children(buttons),
                    ),
            )
            .children(refused)
    }
}
