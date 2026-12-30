//! Removing a server: from the list only, or with its folder into the Recycle
//! Bin. Also for a server whose `server.json` cannot be read, on the card the
//! shell shows for it.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::{
    App, Context, Div, Entity, IntoElement, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{Error, backup::Work, files::RelPath, jobs::JobState, run::RunState};
use mcsm_ui::{
    BtnStyle, IconName, button, dialog,
    tokens::{StyledText as _, color, size, text},
};

use super::{SettingsPage, copy::COPYING, run::note};
use crate::{
    app::{AppModel, Page},
    backend::BrokenWhy,
    messages::{Notice, explain, explain_broken, kind_of},
    open::Place,
    pages::{Leave, Left, object},
    shell::line,
};

const RUNNING: &str = "서버를 끈 뒤에 삭제할 수 있습니다";
const LEFT: &str = "구동기 밖에서 켜져 있어, 서버가 꺼진 뒤에 삭제할 수 있습니다";
const CHECKING: &str = "서버가 켜져 있는지 확인하고 있습니다";
const BACKING_UP: &str = "백업 작업이 끝난 뒤에 삭제할 수 있습니다";
const CHANGING_CORE: &str = "코어를 바꾼 뒤에 삭제할 수 있습니다";
const KEPT: &str = "파일은 그대로 남습니다";

/// Whether the core left the folder alone because of its
/// `server.json`: it cannot be read, or says it is of another server.
fn unread(error: &Error) -> bool {
    match error {
        Error::Io { path, .. } | Error::Json { path, .. } => path.ends_with("server.json"),
        Error::OtherServer(_) => true,
        _ => false,
    }
}

/// Why the server cannot be removed now. No download works on a listed server:
/// a new one is not listed before it is done.
pub(crate) fn held(model: &AppModel, id: &str) -> Option<&'static str> {
    // On or off, it is read to the end first.
    if model.is_copied(id) {
        return Some(COPYING);
    }
    match model.status_of(id) {
        Some(RunState::Left { .. }) => Some(LEFT),
        Some(RunState::Unknown) => Some(CHECKING),
        Some(state) if !state.is_off() => Some(RUNNING),
        // A backup, a restore, an export, a move of the folder or a change
        // of the core needs it.
        _ => {
            let job = model.backup_job_of(id);
            let job = job.filter(|job| matches!(job.state, JobState::Active))?;
            Some(match job.work {
                Work::Core => CHANGING_CORE,
                _ => BACKING_UP,
            })
        }
    }
}

/// The server `id` is gone from the list: what was typed for it goes with it,
/// and a page about it is left. Nothing of another server changes.
fn gone(model: &Entity<AppModel>, id: &str, cx: &mut App) {
    model.update(cx, |model, cx| {
        // Its name goes with the list, which is read again below.
        model.tell_backups_left(id, model.name_of(id), cx);
        let shown = model.selected().is_some_and(|item| item.id == id);
        if shown && model.page().of_a_server() {
            model.set_edited(false);
            model.open(Page::Overview, cx);
        }
        model.reload(cx);
    });
}

/// Asks whether the server `id`, of the folder `dir`, is to be taken off the
/// list.
fn ask_forget(
    model: Entity<AppModel>,
    id: String,
    name: &str,
    dir: &Path,
    window: &mut Window,
    cx: &mut App,
) {
    dialog(format!("'{name}'{} 목록에서 뺄까요?", object(name)))
        .text(format!("{}\n{KEPT}", dir.display()))
        .action("목록에서 빼기", BtnStyle::Secondary, move |_, cx| {
            forget(&model, id.clone(), None, cx);
            true
        })
        .open(window, cx);
}

/// Where a refusal of the bin is shown beside what asked for it. It says
/// whether it did: if not, a window tells of it.
pub(crate) type Inline = Rc<dyn Fn(&str, &Notice, &mut App) -> bool>;

/// For what has no place of its own to say it in.
pub(crate) fn no_inline() -> Inline {
    Rc::new(|_, _, _| false)
}

/// Whether the server can be removed now: it is listed, off, and not being
/// removed already.
pub(crate) fn removable(model: &AppModel, id: &str) -> bool {
    let listed = model.servers().iter().any(|item| item.id == id);
    listed && !model.removing(id) && held(model, id).is_none()
}

/// Asks about removing the server `id`: from the list only, or with its folder
/// into the Recycle Bin.
pub(crate) fn ask_removal(
    model: &Entity<AppModel>,
    id: &str,
    trash: bool,
    inline: Inline,
    window: &mut Window,
    cx: &mut App,
) {
    let read = model.read(cx);
    // What cannot be removed now is not asked about.
    let item = read.servers().iter().find(|item| item.id == id);
    let Some(item) = item.filter(|_| removable(read, id)) else {
        return;
    };
    let (name, dir, id) = (item.name.clone(), item.dir.clone(), id.to_string());
    if !trash {
        ask_forget(model.clone(), id, &name, &dir, window, cx);
        return;
    }
    let model = model.clone();
    dialog(format!("'{name}'{} 휴지통으로 보낼까요?", object(&name)))
        .text(format!(
            "{}\n폴더를 통째로 휴지통에 넣고, 서버 목록에서도 뺍니다.",
            dir.display()
        ))
        .action(
            "휴지통으로 보내기",
            BtnStyle::Danger,
            move |_, cx| {
                self::trash(&model, id.clone(), inline.clone(), cx);
                true
            },
        )
        .open(window, cx);
}

/// Moves the folder of `id` to the Recycle Bin. The core reads the server
/// first, and leaves a folder it cannot read as this one.
pub(crate) fn trash(model: &Entity<AppModel>, id: String, inline: Inline, cx: &mut App) {
    let read = model.read(cx);
    // It can have been started since the question came up.
    if !removable(read, &id) {
        return;
    }
    let done = read.backend().trash(&id);
    model.update(cx, |model, cx| model.set_removing(&id, true, cx));
    let model = model.clone();
    cx.spawn(async move |cx| {
        let done = done.await;
        // Also when the window was closed meanwhile.
        model.update(cx, |model, cx| model.set_removing(&id, false, cx));
        cx.update(|cx| match done {
            Ok(()) => gone(&model, &id, cx),
            Err(error) if unread(&error) => not_trashed(&model, &id, &error, cx),
            Err(error) => trash_failed(&model, &id, error, &inline, cx),
        });
    })
    .detach();
}

fn not_trashed(model: &Entity<AppModel>, id: &str, error: &Error, cx: &mut App) {
    tracing::warn!(
        kind = kind_of(error),
        "a server to be removed cannot be read"
    );
    model.update(cx, |model, cx| {
        let title = format!("{} 휴지통에 넣지 않았습니다", model.quoted(id));
        let notice = match error {
            Error::OtherServer(_) => explain(error),
            _ => Notice {
                what: "server.json을 읽을 수 없습니다.".into(),
                fix: "탐색기에서 폴더를 확인해 주세요.".into(),
            },
        };
        model.fail(&title, vec![notice], cx);
        // The list shows what became of it.
        model.reload(cx);
    });
}

fn trash_failed(model: &Entity<AppModel>, id: &str, error: Error, inline: &Inline, cx: &mut App) {
    // The reason of the system is not for the screen or the log.
    tracing::warn!(kind = kind_of(&error), "cannot move a server to the bin");
    let notice = match error {
        Error::Trash { .. } => Notice {
            what: "휴지통에 넣지 못해 아무것도 지우지 않았습니다.".into(),
            fix: "탐색기에서 폴더를 지워 주세요.".into(),
        },
        error => explain(&error),
    };
    if inline(id, &notice, cx) {
        return;
    }
    model.update(cx, |model, cx| {
        let title = format!("{} 삭제하지 못했습니다", model.quoted(id));
        model.fail(&title, vec![notice], cx);
    });
}

/// Takes the server off the list, and then looks into the folder `anew`, if any, on
/// the page for adding a server.
pub(crate) fn forget(model: &Entity<AppModel>, id: String, anew: Option<PathBuf>, cx: &mut App) {
    let read = model.read(cx);
    // It can have been started since the question came up.
    if !removable(read, &id) {
        return;
    }
    let done = read.backend().forget(&id);
    model.update(cx, |model, cx| model.set_removing(&id, true, cx));
    let model = model.clone();
    cx.spawn(async move |cx| {
        let done = done.await;
        model.update(cx, |model, cx| model.set_removing(&id, false, cx));
        cx.update(|cx| match done {
            Ok(()) => {
                gone(&model, &id, cx);
                if let Some(dir) = anew {
                    model.update(cx, |model, cx| {
                        model.open(Page::AddServer, cx);
                        let form = model.add_form().clone();
                        form.update(cx, |form, cx| form.choose_folder(dir, cx));
                    });
                }
            }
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

/// Has the page in front ask about what is not saved, before something else is done.
pub type AskFirst = Rc<dyn Fn(Left, &mut Window, &mut App)>;

/// What is done once the dialog that asked about leaving is gone, if nothing
/// is lost by it.
pub(crate) fn once(then: impl FnOnce(&mut Window, &mut App) + 'static) -> Left {
    Box::new(move |go, window, cx| {
        if go == Leave::Go {
            window.defer(cx, then);
        }
    })
}

/// What the card of a server that cannot be read offers.
pub fn broken_buttons(
    model: &Entity<AppModel>,
    id: &str,
    name: &str,
    said: &Notice,
    ask_first: &AskFirst,
    cx: &App,
) -> impl IntoElement + use<> {
    let other = *said == explain_broken(BrokenWhy::OtherServer);
    let (anew, listed) = (model.clone(), id.to_string());
    let why = held(model.read(cx), id);
    let (open, of) = (model.clone(), id.to_string());
    let (ask_before_forget, ask_before_anew) = (ask_first.clone(), ask_first.clone());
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
                    let read = forgot.read(cx);
                    let dir = read.servers().iter().find(|item| item.id == id);
                    let Some(dir) = dir.map(|item| item.dir.clone()) else {
                        return;
                    };
                    let (model, id, name) = (forgot.clone(), id.clone(), name.clone());
                    let then = move |window: &mut Window, cx: &mut App| {
                        ask_forget(model, id, &name, &dir, window, cx);
                    };
                    ask_before_forget(once(then), window, cx);
                }),
        )
        // Nothing is lost by it: the folder of the listed server is elsewhere.
        .when(other, |this| {
            this.child(
                button(
                    "broken-anew",
                    "목록에서 빼고 새로 추가",
                    BtnStyle::Secondary,
                )
                .disabled(why.is_some())
                .when_some(why, |button, why| button.reason(why))
                .on_click(move |_, window, cx| {
                    let read = anew.read(cx);
                    let item = read.servers().iter().find(|item| item.id == listed);
                    let dir = item.map(|item| item.dir.clone());
                    let (model, id) = (anew.clone(), listed.clone());
                    let then = move |_: &mut Window, cx: &mut App| forget(&model, id, dir, cx);
                    ask_before_anew(once(then), window, cx);
                }),
            )
        })
}

impl SettingsPage {
    /// The folder of the server, as the user chose it.
    pub(super) fn folder(&self, cx: &Context<Self>) -> Option<PathBuf> {
        let item = self.model.read(cx).selected()?;
        (Some(&item.id) == self.server.as_ref()).then(|| item.dir.clone())
    }

    /// What is not saved is asked about first: it would go with the server.
    fn ask_remove(&mut self, trash: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (page, of) = (cx.entity().downgrade(), self.server.clone());
        let left: Left = Box::new(move |go, window, cx| {
            if go != Leave::Go {
                return;
            }
            // Once the dialog that asked is gone, which may hold the page.
            window.defer(cx, move |window, cx| {
                let _ = page.update(cx, |page, cx| {
                    if page.server == of {
                        page.confirm_remove(trash, window, cx);
                    }
                });
            });
        });
        self.ask_to_leave(left, window, cx);
    }

    fn confirm_remove(&mut self, trash: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.server.clone().filter(|_| self.folder(cx).is_some()) else {
            return;
        };
        let page = cx.entity().downgrade();
        // Beside the buttons, while the page still shows that server.
        let inline: Inline = Rc::new(move |id, notice, cx| {
            let shown = page.update(cx, |page, cx| {
                let shown = page.server.as_deref() == Some(id);
                if shown {
                    page.removal = Some(notice.clone());
                    cx.notify();
                }
                shown
            });
            shown.unwrap_or_default()
        });
        ask_removal(&self.model, &id, trash, inline, window, cx);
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
                    .min_h(size::SETTINGS_ROW)
                    .py(size::SETTINGS_ROW_PAD)
                    .flex()
                    .items_center()
                    .gap(size::SETTINGS_ROW_GAP)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().text(text::LABEL).child("서버 삭제"))
                            // Why the buttons cannot be pressed, if they cannot.
                            .children(why.map(|why| note("remove-note", why))),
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
