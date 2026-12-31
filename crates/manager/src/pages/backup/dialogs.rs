//! Dialogs of the backups page: creating a manual backup with a note, editing
//! a manual backup's note, confirming deletion, and restoring a backup.

use std::time::SystemTime;

use gpui_kit::{
    App, AppContext as _, Context, Entity, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::backup::{BackupInfo, Tab, What};
use mcsm_ui::{
    BtnStyle, InputState, Surface, dialog, radio_rows, reveal, text_input,
    tokens::{color, size},
};

use crate::{
    shell::line,
    stops::{Refused, ask_again, of_run},
};

use super::{BackupPage, text::format_note};

/// Matches `MAX_NOTE` in `mcsm_core::backup::full`.
const MAX_NOTE: usize = 200;
const WOULD_EXCEED: &str = "용량 제한을 넘을 수 있습니다.";

fn check_note(note: &str) -> Option<&'static str> {
    (note.chars().count() > MAX_NOTE).then_some("메모는 200자까지 적을 수 있습니다")
}

/// What a restore is asked about.
pub(super) struct Restore {
    pub(super) server: String,
    pub(super) tab: Tab,
    pub(super) backup: BackupInfo,
    /// What is chosen when the dialog opens.
    pub(super) what: What,
}

impl BackupPage {
    /// Asks the core whether a whole backup is likely to go over the limit,
    /// and then opens the dialog for one, which says so.
    pub(super) fn ask_manual_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let over = self.model.read(cx).backend().manual_would_exceed(&server);
        let asked = self.next_question();
        cx.spawn_in(window, async move |page, cx| {
            // What keeps this from being told keeps the backup from being made,
            // which is told then.
            let over = over.await.unwrap_or(false);
            let _ = page.update_in(cx, |page, window, cx| {
                if page.asked == asked && page.server.as_deref() == Some(server.as_str()) {
                    page.open_manual_backup_dialog(over, window, cx);
                }
            });
        })
        .detach();
    }

    /// Opens the dialog for creating a manual backup with an optional note.
    fn open_manual_backup_dialog(
        &mut self,
        over: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("예: 네더 원정 전"));
        let error: Entity<Option<&'static str>> = cx.new(|_| None);
        let body_input = input.clone();
        let action_input = input.clone();
        let body_error = error.clone();
        let model = self.model.clone();
        let of = server.clone();
        let asked = dialog("지금 백업")
            .body(move |_, cx| {
                let err = *body_error.read(cx);
                div()
                    .flex()
                    .flex_col()
                    .gap(size::DIALOG_GAP)
                    .when(over, |this| {
                        this.child(
                            div()
                                .text_color(color::WAIT)
                                .child(line("backup-would-exceed", WOULD_EXCEED)),
                        )
                    })
                    .child(
                        text_input(&body_input, "메모 입력", Surface::Card)
                            .when_some(err, |field, reason| field.invalid(reason)),
                    )
            })
            .action("백업하기", BtnStyle::Primary, move |window, cx| {
                let note = action_input.read(cx).value().trim().to_string();
                if let Some(reason) = check_note(&note) {
                    error.update(cx, |slot, cx| {
                        *slot = Some(reason);
                        cx.notify();
                    });
                    window.refresh();
                    return false;
                }
                model.update(cx, |model, cx| model.back_up(&server, note, cx));
                true
            })
            .open(window, cx);
        self.asks(asked, &of, None);
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Opens the dialog for editing a manual backup's note.
    pub(super) fn open_note_dialog(
        &mut self,
        backup: &BackupInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let backup_id = backup.id.clone();
        let initial = backup.note.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(initial)
                .placeholder("예: 네더 원정 전")
        });
        let error: Entity<Option<&'static str>> = cx.new(|_| None);
        let body_input = input.clone();
        let action_input = input.clone();
        let body_error = error.clone();
        let model = self.model.clone();
        let of = server.clone();
        let of_backup = backup.id.clone();
        let asked = dialog("메모")
            .body(move |_, cx| {
                let err = *body_error.read(cx);
                div().child(
                    text_input(&body_input, "메모 입력", Surface::Card)
                        .when_some(err, |field, reason| field.invalid(reason)),
                )
            })
            .action("저장", BtnStyle::Primary, move |window, cx| {
                let note = action_input.read(cx).value().trim().to_string();
                if let Some(reason) = check_note(&note) {
                    error.update(cx, |slot, cx| {
                        *slot = Some(reason);
                        cx.notify();
                    });
                    window.refresh();
                    return false;
                }
                model.update(cx, |model, cx| {
                    model.note_backup(&server, &backup_id, note, cx);
                });
                true
            })
            .open(window, cx);
        self.asks(asked, &of, Some((Tab::Manual, &of_backup)));
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Asks before deleting a backup. Kept automatic backups cannot be deleted.
    pub(super) fn confirm_delete(
        &mut self,
        tab: Tab,
        backup: &BackupInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if tab == Tab::Auto && backup.kept {
            return;
        }
        let Some(server) = self.server.clone() else {
            return;
        };
        // It can be gone since the menu that asks was opened.
        if !self.is_listed(&server, tab, &backup.id, cx) {
            return;
        }
        let at = self.time_of(&server, backup.at, SystemTime::now(), cx);
        let note = format_note(tab, backup);
        let backup_id = backup.id.clone();
        let model = self.model.clone();
        let (of, of_backup) = (server.clone(), backup_id.clone());
        let asked = dialog(format!("{at} 백업을 지울까요?"));
        let asked = match note.is_empty() {
            true => asked,
            false => asked.text(note),
        };
        let asked = asked
            .careful_action("지우기", BtnStyle::Danger, move |_, cx| {
                model.update(cx, |model, cx| {
                    model.delete_backup(&server, tab, &backup_id, cx);
                });
                true
            })
            .open(window, cx);
        self.asks(asked, &of, Some((tab, &of_backup)));
    }

    /// Asks the core whether the world of the backup may not open, and then
    /// opens the restore dialog.
    pub(super) fn ask_restore(
        &mut self,
        asked_for: Restore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let server = asked_for.server.clone();
        if self.server.as_deref() != Some(server.as_str()) {
            return;
        }
        let newer = {
            let model = self.model.read(cx);
            let now_game = model
                .servers()
                .iter()
                .find(|item| item.id == server)
                .and_then(|item| item.view())
                .map(|view| view.config.game.clone());
            now_game.map(|now| model.backend().newer_game(&asked_for.backup.game, &now))
        };
        let asked = self.next_question();
        cx.spawn_in(window, async move |page, cx| {
            let newer = match newer {
                Some(newer) => newer.await,
                None => false,
            };
            let _ = page.update_in(cx, |page, window, cx| {
                if page.asked == asked && page.server.as_deref() == Some(server.as_str()) {
                    page.open_restore_dialog(asked_for, newer, window, cx);
                }
            });
        })
        .detach();
    }

    /// Opens the restore confirmation dialog (`#res` for auto, `#resm` for manual).
    ///
    /// Restoring replaces the world, so:
    /// - Initial focus starts on [취소] and Enter outside the button does nothing.
    /// - Clicking outside the dialog does nothing.
    /// - It is about the server as it is: if that is started or stopped, or has
    ///   another run, a new dialog takes its place.
    ///
    /// `false` if there is nothing to ask about any more.
    fn open_restore_dialog(
        &mut self,
        asked_for: Restore,
        newer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Restore {
            server,
            tab,
            backup,
            what: initial_what,
        } = asked_for;
        if self.server.as_deref() != Some(server.as_str())
            || !self.is_listed(&server, tab, &backup.id, cx)
        {
            return false;
        }
        let at = self.time_of(&server, backup.at, SystemTime::now(), cx);
        let title = format!("{at} 백업으로 되살릴까요?");
        let note = format_note(tab, &backup);
        let left_out = backup.left_out;
        let is_manual = tab == Tab::Manual;
        let choice: Entity<usize> = cx.new(|_| match initial_what {
            What::World => 0,
            What::Whole => 1,
        });
        let body_choice = choice.clone();
        let model = self.model.clone();
        let page = cx.entity().downgrade();
        let backup_for_reopen = backup.clone();
        let backup_id = backup.id.clone();

        let (of, of_backup) = (server.clone(), backup_id.clone());
        // Asked anew with what was chosen in it.
        let anew = {
            let (page, chosen) = (page.clone(), choice.clone());
            let (server, backup) = (server.clone(), backup.clone());
            move |window: &mut Window, cx: &mut App| {
                let what = match *chosen.read(cx) {
                    1 => What::Whole,
                    _ => What::World,
                };
                let again = Restore {
                    server: server.clone(),
                    tab,
                    backup: backup.clone(),
                    what,
                };
                let _ = page.update(cx, |page, cx| {
                    page.open_restore_dialog(again, newer, window, cx);
                });
            }
        };
        let (question, shown) = of_run(dialog(title), &self.model, &server, anew, cx);
        let label = shown.words("끄고 되살리기", "되살리기");
        let state = move |_: &App| (label.into(), shown.waits().is_none());
        let asked = question
            .body(move |_, cx| {
                let selected = *body_choice.read(cx);
                let choice = body_choice.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap(size::DIALOG_GAP)
                    .when(!note.is_empty(), |this| {
                        this.child(div().child(line("restore-of", note.clone())))
                    })
                    .child(
                        div()
                            .text_color(color::DIM)
                            .child(line("restore-note", "지금 상태는 먼저 백업합니다.")),
                    )
                    .children(shown.waits().map(|why| {
                        div()
                            .text_color(color::WAIT)
                            .child(line("restore-waits", why))
                    }))
                    .when(newer, |this| {
                        this.child(
                            div()
                                .text_color(color::WAIT)
                                .child(line("restore-newer", "월드가 열리지 않을 수 있습니다.")),
                        )
                    })
                    .when(is_manual, |this| {
                        this.child(
                            radio_rows(
                                "restore-what",
                                &[("월드만", ""), ("서버 전체", "")],
                                selected,
                            )
                            .name("되살릴 범위")
                            .on_select(move |ix, window, cx| {
                                choice.update(cx, |slot, cx| {
                                    *slot = ix;
                                    cx.notify();
                                });
                                window.refresh();
                            }),
                        )
                    })
                    // All of the folder is asked for, and this is not all of it.
                    .child(
                        reveal(
                            "restore-left-out-part",
                            (selected == 1 && left_out > 0).then_some(()),
                            move |(), _, _| {
                                let said = format!(
                                    "이 백업에 빠진 파일 {left_out}개는 되살리지 않습니다."
                                );
                                div()
                                    .text_color(color::WAIT)
                                    .child(line("restore-left-out", said))
                            },
                        )
                        .gap(size::DIALOG_GAP),
                    )
            })
            .live_action(state, BtnStyle::Primary, move |window, cx| {
                let what = if is_manual && *choice.read(cx) == 1 {
                    What::Whole
                } else {
                    What::World
                };
                let gone = {
                    let model = model.read(cx);
                    // Another one can be chosen, of which the page has not heard.
                    model.removing(&server) || model.selected().is_none_or(|item| item.id != server)
                };
                let listed = page
                    .upgrade()
                    .is_some_and(|page| page.read(cx).is_listed(&server, tab, &backup_id, cx));
                if gone || !listed {
                    return true;
                }
                // Which of the lists is in front goes with it.
                let place = page.upgrade().map(|page| page.read(cx).place());
                let stands = {
                    let (page, server, backup) = (page.clone(), server.clone(), backup_id.clone());
                    move |cx: &App| {
                        page.upgrade().is_some_and(|page| {
                            let page = page.read(cx);
                            page.is_in_front(&server, cx)
                                && Some(page.place()) == place
                                && page.is_listed(&server, tab, &backup, cx)
                        })
                    }
                };
                let done = model.update(cx, |model, cx| {
                    // As it was shown, wherever the list is by now.
                    let backup = (tab, &backup_for_reopen);
                    model.restore_backup(&server, backup, what, shown.leave(), stands, cx)
                });
                let again = Restore {
                    server: server.clone(),
                    tab,
                    backup: backup_for_reopen.clone(),
                    what,
                };
                let (page, model) = (page.clone(), model.clone());
                window
                    .spawn(cx, async move |cx| {
                        let Some(refused) = done.await else {
                            return;
                        };
                        // What the dialog said of the game version still holds.
                        let ask = |refused: Refused, window: &mut Window, cx: &mut App| {
                            let _ = page.update(cx, |page, cx| {
                                if Some(page.place()) == place
                                    && page.open_restore_dialog(again, newer, window, cx)
                                {
                                    refused.asked();
                                }
                            });
                        };
                        let _ = cx.update(|window, cx| {
                            ask_again(&model, refused, window, cx, ask);
                        });
                    })
                    .detach();
                true
            })
            .open(window, cx);
        self.asks(asked, &of, Some((tab, &of_backup)));
        true
    }
}
