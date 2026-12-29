//! [백업 설정] of the backups page (`#cfg`): when backups are made, how long
//! and how many are kept, and where. A change is saved at once. One that would
//! delete backups is asked about first, and one of the folder asks whether the
//! backups there are move along.

use std::path::PathBuf;

use gpui_kit::{
    AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, SharedString, Styled as _, Subscription, Window,
    base::Button, component::input::InputEvent, div, prelude::FluentBuilder as _,
};
use mcsm_core::{
    Error,
    backup::{Doomed, Overview, Work},
    jobs::JobState,
    plans::{AUTO_BACKUP, BackupPlan, Plans, When},
};
use mcsm_ui::{
    BtnStyle, IconName, InputState, Surface, button, card, dialog, focus_mark, icon, reveal,
    segmented, switch, text_input,
    tokens::{StyledText as _, color, radius, size, text},
};

use super::{
    BackupPage,
    doomed::{DoomedView, SHRINK},
};
use crate::{
    app::{AppModel, WAITS, Wanted},
    messages::{Notice, explain, kind_of},
    pages::{app_settings::ONE_DRIVE, path_line},
    shell::line,
};

const INTERVALS: [(&str, Option<u32>); 4] = [
    ("1시간", Some(60)),
    ("3시간", Some(180)),
    ("6시간", Some(360)),
    ("안 함", None),
];
const KEEP_DAYS: [(&str, Option<u32>); 4] = [
    ("7일", Some(7)),
    ("14일", Some(14)),
    ("30일", Some(30)),
    ("안 지움", None),
];
const SET_BY_SCHEDULE: &str = "예약에서 정함";
const NOT_A_LIMIT: &str = "1 이상의 숫자로 적어 주세요";
const MOVE_QUESTION: &str = "이미 있는 백업도 옮길까요?";

/// The field of the limit in GB.
pub(super) struct LimitField {
    input: Entity<InputState>,
    /// What the field was last given or gave. It is only set when the plan says
    /// something else.
    shown: String,
    /// What is typed is no limit.
    bad: bool,
    _heard: Subscription,
}

impl LimitField {
    pub(super) fn new(window: &mut Window, cx: &mut Context<BackupPage>) -> LimitField {
        let input = cx.new(|cx| InputState::new(window, cx));
        let heard = cx.subscribe_in(&input, window, |page, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                page.commit_limit(window, cx);
            }
        });
        LimitField {
            input,
            shown: String::new(),
            bad: false,
            _heard: heard,
        }
    }

    /// Another server is in front.
    pub(super) fn forget(&mut self) {
        self.shown.clear();
        self.bad = false;
    }
}

/// One change to the plan of a server.
#[derive(Clone, Copy)]
pub(super) enum Change {
    OnStop(bool),
    KeepDays(Option<u32>),
    Limit(Option<u32>),
}

impl Change {
    fn apply(self, plan: &mut BackupPlan) {
        match self {
            Change::OnStop(on) => plan.on_stop = on,
            Change::KeepDays(days) => plan.keep_days = days,
            Change::Limit(gb) => plan.limit_gb = gb,
        }
    }

    /// Whether backups that stay under `now` can go after it.
    fn keeps_less(self, now: &BackupPlan) -> bool {
        let less = |new: Option<u32>, old: Option<u32>| {
            new.is_some_and(|new| old.is_none_or(|old| new < old))
        };
        match self {
            Change::OnStop(_) => false,
            Change::KeepDays(days) => less(days, now.keep_days),
            Change::Limit(gb) => less(gb, now.limit_gb),
        }
    }
}

impl BackupPage {
    /// The plan of the server in front, without the folder: one that is sent
    /// without keeps the one there is, also while that is being changed.
    fn plan_without_folder(&self, server: &str, cx: &Context<Self>) -> Option<BackupPlan> {
        let mut plan = self.model.read(cx).backup_plan_of(server)?.clone();
        plan.dir = None;
        Some(plan)
    }

    fn save(&mut self, server: &str, change: Change, cx: &mut Context<Self>) {
        let Some(mut plan) = self.plan_without_folder(server, cx) else {
            return;
        };
        change.apply(&mut plan);
        self.model.update(cx, |model, cx| {
            model.set_backup_plan(server, plan, false, cx);
        });
    }

    /// Saves a change at once, unless backups go by it: then how many is asked of
    /// the core first, and then of the user.
    pub(super) fn change_plan(
        &mut self,
        server: String,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut plan) = self.plan_without_folder(&server, cx) else {
            return;
        };
        // The last choice holds: it overtakes a count that is under way, also
        // where it asks nothing itself.
        let asked = self.next_question();
        if !change.keeps_less(&plan) {
            self.save(&server, change, cx);
            return;
        }
        change.apply(&mut plan);
        let count = self
            .model
            .read(cx)
            .backend()
            .backup_plan_deletes(&server, plan);
        cx.spawn_in(window, async move |page, cx| {
            let count = count.await;
            let _ = page.update_in(cx, |page, window, cx| {
                if page.server.as_deref() != Some(server.as_str()) {
                    return;
                }
                // Overtaken: nothing of it is saved. Switched off, the number
                // in the field only waits for the switch, and stays.
                if page.asked != asked {
                    if page.limit_is_on(&server, cx) {
                        page.put_back(window, cx);
                    }
                    return;
                }
                match count {
                    Ok(doomed) if doomed.is_empty() => page.save(&server, change, cx),
                    Ok(doomed) => {
                        let see = cx.new(DoomedView::new);
                        page.ask_delete(server, change, see, doomed, false, window, cx);
                    }
                    Err(error) => {
                        tracing::warn!(server = %server, kind = kind_of(&error), "cannot count what goes");
                        page.put_back(window, cx);
                        page.tell_unchanged(&error, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn tell_unchanged(&mut self, error: &Error, cx: &mut Context<Self>) {
        let notice = explain(error);
        self.model.update(cx, |model, cx| {
            model.fail("백업 설정을 바꾸지 못했습니다", vec![notice], cx);
        });
    }

    /// Asks before a change that deletes `doomed`. `changed`: the answer
    /// before was for something else.
    #[allow(clippy::too_many_arguments)]
    fn ask_delete(
        &mut self,
        server: String,
        change: Change,
        see: Entity<DoomedView>,
        doomed: Vec<Doomed>,
        changed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        see.update(cx, |see, cx| see.show(&doomed, None, changed, cx));
        let (page, back) = (cx.entity().downgrade(), cx.entity().downgrade());
        let of = server.clone();
        let title = format!("자동 백업 {}개가 지워집니다. 바꿀까요?", doomed.len());
        let body = see.clone();
        let asked = dialog(title)
            .body(move |_, _| body.clone())
            .careful_action(SHRINK, BtnStyle::Danger, move |window, cx| {
                let _ = page.update(cx, |page, cx| {
                    let (server, see) = (server.clone(), see.clone());
                    page.agreed(server, change, see, doomed.clone(), window, cx);
                });
                true
            })
            .on_cancel(move |window, cx| {
                let _ = back.update(cx, |page, cx| page.put_back(window, cx));
            })
            .open(window, cx);
        self.asks(asked, &of, None);
    }

    /// The user agreed that `shown` go. What would go is looked at again first:
    /// if it is something else by now, they are asked again.
    fn agreed(
        &mut self,
        server: String,
        change: Change,
        see: Entity<DoomedView>,
        shown: Vec<Doomed>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut plan) = self.plan_without_folder(&server, cx) else {
            return;
        };
        change.apply(&mut plan);
        let asked = self.next_question();
        let count = self
            .model
            .read(cx)
            .backend()
            .backup_plan_deletes(&server, plan);
        cx.spawn_in(window, async move |page, cx| {
            let now = count.await;
            let _ = page.update_in(cx, |page, window, cx| {
                // A later choice overtook this one.
                if page.asked != asked {
                    return;
                }
                let front = page.server.as_deref() == Some(server.as_str());
                match now {
                    Ok(now) if now.is_empty() || now == shown => page.save(&server, change, cx),
                    Ok(now) if front => {
                        page.ask_delete(server, change, see, now, true, window, cx);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(server = %server, kind = kind_of(&error), "cannot count what goes");
                        page.put_back(window, cx);
                        page.tell_unchanged(&error, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Has the field say what the plan says again.
    fn put_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.limit.forget();
        self.sync_settings(window, cx);
        cx.notify();
    }

    /// Takes what is typed into the field of the limit.
    fn commit_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let typed = self.limit.input.read(cx).value().trim().to_string();
        if typed == self.limit.shown {
            self.limit.bad = false;
            cx.notify();
            return;
        }
        let Some(gb) = self.typed_limit(cx) else {
            return;
        };
        // While the limit is off, the number waits for the switch.
        if self.limit_is_on(&server, cx) {
            self.limit.shown = typed;
            self.change_plan(server, Change::Limit(Some(gb)), window, cx);
        }
    }

    fn limit_is_on(&self, server: &str, cx: &Context<Self>) -> bool {
        let plan = self.model.read(cx).backup_plan_of(server);
        plan.is_some_and(|plan| plan.limit_gb.is_some())
    }

    /// The limit that is in the field. What is none is said at the field.
    fn typed_limit(&mut self, cx: &mut Context<Self>) -> Option<u32> {
        let typed = self.limit.input.read(cx).value();
        let gb = typed.trim().parse().ok().filter(|gb| *gb > 0);
        self.limit.bad = gb.is_none();
        cx.notify();
        gb
    }

    /// Brings the field of the limit up to the plan, and asks about the folder.
    pub(super) fn sync_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let Some(plan) = self.model.read(cx).backup_plan_of(&server).cloned() else {
            return;
        };
        let text = match plan.limit_gb {
            Some(gb) => gb.to_string(),
            // Switched off, the field keeps the number it had.
            None if !self.limit.shown.is_empty() => self.limit.shown.clone(),
            None => BackupPlan::default()
                .limit_gb
                .map(|gb| gb.to_string())
                .unwrap_or_default(),
        };
        if text != self.limit.shown {
            self.limit.shown = text.clone();
            self.limit.bad = false;
            self.limit
                .input
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
        if self.settings {
            self.look_at_folder(plan.dir, cx);
        }
    }

    /// Asks whether OneDrive has a hand in the folder of the backups, once for
    /// each folder.
    fn look_at_folder(&mut self, dir: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(dir) = dir else {
            self.folder = None;
            return;
        };
        if self.folder.as_ref().is_some_and(|(seen, _)| *seen == dir) {
            return;
        }
        let is = self.model.read(cx).backend().check_parent(dir.clone());
        // Nothing of another folder is said of this one.
        let known = self.chosen.as_ref().filter(|(of, _)| *of == dir);
        self.folder = Some((dir.clone(), known.map(|(_, one_drive)| *one_drive)));
        cx.spawn(async move |page, cx| {
            let is = is.await;
            let _ = page.update(cx, |page, cx| {
                if let Some((seen, one_drive)) = &mut page.folder
                    && *seen == dir
                {
                    *one_drive = Some(is.one_drive);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Lets the user pick another folder for the backups.
    fn pick_backup_folder(&mut self, server: String, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("고르기".into()),
        });
        let backend = self.model.read(cx).backend().clone();
        cx.spawn_in(window, async move |page, cx| {
            let dir = match picked(chosen.await) {
                Ok(Some(dir)) => dir,
                Ok(None) => return,
                // Its text can name a folder of the user.
                Err(()) => {
                    tracing::warn!("cannot open the dialog for files");
                    let notice = Notice::new("고르는 창을 열지 못했습니다.", "다시 눌러 보세요.");
                    let title = "백업 설정을 바꾸지 못했습니다";
                    let _ = page.update(cx, |page, cx| {
                        page.model
                            .update(cx, |model, cx| model.fail(title, vec![notice], cx));
                    });
                    return;
                }
            };
            let Ok((asked, now)) = page.update(cx, |page, cx| {
                let plan = page.model.read(cx).backup_plan_of(&server);
                let now = plan.and_then(|plan| plan.dir.clone());
                (page.next_question(), now)
            }) else {
                return;
            };
            if now.as_ref() == Some(&dir) {
                return;
            }
            let is = backend.check_parent(dir.clone()).await;
            let there = backend.backups(&server).await;
            // What cannot be read now may still be there.
            let has_backups = now.is_some() && there.map_or(true, |overview| !is_empty(&overview));
            let _ = page.update_in(cx, |page, window, cx| {
                if page.asked != asked || page.server.as_deref() != Some(server.as_str()) {
                    return;
                }
                page.chosen = Some((dir.clone(), is.one_drive));
                if has_backups {
                    page.ask_move(server, dir, is.one_drive, window, cx);
                } else {
                    page.save_folder(&server, dir, false, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn ask_move(
        &mut self,
        server: String,
        dir: PathBuf,
        one_drive: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = cx.entity().downgrade();
        let answer = |take_along: bool| {
            let (page, server, dir) = (page.clone(), server.clone(), dir.clone());
            move |_: &mut Window, cx: &mut gpui_kit::App| {
                let _ = page.update(cx, |page, cx| {
                    page.save_folder(&server, dir.clone(), take_along, cx);
                });
                true
            }
        };
        let shown: SharedString = dir.display().to_string().into();
        let of = server.clone();
        let asked = dialog(MOVE_QUESTION)
            .body(move |_, _| {
                div()
                    .flex()
                    .flex_col()
                    .gap(size::DIALOG_GAP)
                    .child(
                        div()
                            .text(text::CONSOLE)
                            .text_color(color::DIM)
                            .child(line("move-to", shown.clone())),
                    )
                    .when(one_drive, |this| {
                        this.child(
                            div()
                                .text_color(color::WAIT)
                                .child(line("move-one-drive", ONE_DRIVE)),
                        )
                    })
            })
            .action("그대로 두기", BtnStyle::Secondary, answer(false))
            .action("옮기기", BtnStyle::Primary, answer(true))
            .open(window, cx);
        self.asks(asked, &of, None);
    }

    fn save_folder(
        &mut self,
        server: &str,
        dir: PathBuf,
        take_along: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(mut plan) = self.plan_without_folder(server, cx) else {
            return;
        };
        plan.dir = Some(dir);
        self.model.update(cx, |model, cx| {
            model.set_backup_plan(server, plan, take_along, cx);
        });
    }

    /// Turns the automatic backups on as a server that is made here has them.
    pub(super) fn turn_on_automatic(&mut self, server: &str, cx: &mut Context<Self>) {
        let new = Plans::for_new_server();
        let when = new.auto_backup().map(|auto| auto.when);
        self.model.update(cx, |model, cx| {
            model.set_backup_interval(server, when, cx);
        });
        self.save(server, Change::OnStop(new.backup.on_stop), cx);
    }

    /// [백업 설정], at the right end of the tabs.
    pub(super) fn settings_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        button("backup-settings", "백업 설정", BtnStyle::Secondary)
            .icon(IconName::Settings)
            .track_focus(&self.settings_focus)
            .on_click(cx.listener(|page, _, window, cx| page.open_settings(window, cx)))
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = true;
        // Asked anew: a folder can have come to be inside OneDrive. And the
        // field says what is saved.
        self.folder = None;
        self.chosen = None;
        self.limit.forget();
        self.sync_settings(window, cx);
        window.focus(&self.back_focus, cx);
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = false;
        window.focus(&self.settings_focus, cx);
        cx.notify();
    }

    /// The way back to the backups.
    fn back_button(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("backup-settings-back")
            .track_focus(&self.back_focus)
            .accessibility_label("백업 설정 닫기")
            .relative()
            .flex_none()
            .h(size::CONTROL)
            .px(size::CONTROL_SMALL_PAD)
            .gap(size::CONTROL_GAP)
            .rounded(radius::CONTROL)
            .cursor_pointer()
            .text(text::HEADING)
            .text_color(color::TEXT)
            .hover(|style| style.bg(color::CARD))
            .child(icon(IconName::ArrowLeft, size::ICON, color::TEXT))
            .child("백업 설정")
            .children(focus_mark(&self.back_focus, radius::CONTROL, window))
            .on_click(cx.listener(|page, _, window, cx| page.close_settings(window, cx)))
    }

    /// The settings of the server in front, in the place of its backups.
    pub(super) fn settings_view(
        &mut self,
        server: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let back = div()
            .flex()
            .flex_none()
            .mb(size::CARD_GAP)
            .child(self.back_button(window, cx));
        let view = div().flex_1().min_h_0().flex().flex_col().child(back);

        // While the folder is changed, what is set here would be overwritten.
        let moving = self
            .model
            .read(cx)
            .backup_jobs()
            .iter()
            .find(|job| {
                job.server_id == server
                    && job.work == Work::Move
                    && matches!(job.state, JobState::Active)
            })
            .cloned();
        if let Some(job) = moving {
            return view.child(self.job_card(&job));
        }
        match self.settings_rows(server, cx) {
            Some(rows) => view.child(rows),
            None => match self.model.read(cx).schedules_error(server).cloned() {
                Some(notice) => {
                    view.child(self.cannot_read(server, notice, AppModel::load_schedules))
                }
                None => view,
            },
        }
    }

    fn settings_rows(&mut self, server: &str, cx: &mut Context<Self>) -> Option<Div> {
        let model = self.model.read(cx);
        let plan = model.backup_plan_of(server)?.clone();
        let auto = model
            .schedules_of(server)?
            .iter()
            .find(|one| one.id == AUTO_BACKUP && one.on)
            .map(|one| one.when);

        // Which choice the time of the automatic backups is, if any of them.
        let minutes = match auto {
            None => Some(None),
            Some(When::Every { minutes }) => Some(Some(minutes)),
            Some(_) => None,
        };
        let interval =
            minutes.and_then(|minutes| INTERVALS.iter().position(|(_, choice)| *choice == minutes));
        let (model, of) = (self.model.clone(), server.to_string());
        let interval_choice = segmented(
            "backup-interval",
            &INTERVALS.map(|(label, _)| label),
            interval.unwrap_or_default(),
        )
        .none_chosen(interval.is_none())
        .of("자동 백업 간격")
        .on_select(move |ix, _, cx| {
            let Some((_, minutes)) = INTERVALS.get(ix) else {
                return;
            };
            let when = minutes.map(|minutes| When::Every { minutes });
            model.update(cx, |model, cx| model.set_backup_interval(&of, when, cx));
        });

        let page = cx.entity().downgrade();
        let of = server.to_string();
        let on_stop = switch("backup-on-stop", "서버를 끌 때 백업", plan.on_stop).on_change(
            move |on, _, cx| {
                let _ = page.update(cx, |page, cx| page.save(&of, Change::OnStop(on), cx));
            },
        );

        let days = KEEP_DAYS
            .iter()
            .position(|(_, days)| *days == plan.keep_days);
        let page = cx.entity().downgrade();
        let of = server.to_string();
        let days_choice = segmented(
            "backup-keep-days",
            &KEEP_DAYS.map(|(label, _)| label),
            days.unwrap_or_default(),
        )
        .none_chosen(days.is_none())
        .told_again()
        .of("오래된 자동 백업 지우기")
        .on_select(move |ix, window, cx| {
            let Some((_, days)) = KEEP_DAYS.get(ix) else {
                return;
            };
            let _ = page.update(cx, |page, cx| {
                page.change_plan(of.clone(), Change::KeepDays(*days), window, cx);
            });
        });

        let field = text_input(&self.limit.input, "전체 용량 제한, GB", Surface::Card)
            .mono()
            .narrow();
        let field = if self.limit.bad {
            field.invalid(NOT_A_LIMIT)
        } else {
            field
        };
        let page = cx.entity().downgrade();
        let of = server.to_string();
        let limit_switch = switch(
            "backup-limit-on",
            "전체 용량 제한 켜기",
            plan.limit_gb.is_some(),
        )
        .on_change(move |on, window, cx| {
            let _ = page.update(cx, |page, cx| {
                let limit = if on { page.typed_limit(cx) } else { None };
                if on && limit.is_none() {
                    return;
                }
                match limit {
                    Some(gb) => page.limit.shown = gb.to_string(),
                    // The field keeps the number that was saved, not one that
                    // is still being counted.
                    None => page.put_back(window, cx),
                }
                page.change_plan(of.clone(), Change::Limit(limit), window, cx);
            });
        });
        let limit = div()
            .flex()
            .items_center()
            .gap(size::CONTROL_GAP)
            .child(div().w(size::NUMBER_FIELD).child(field))
            .child(div().text_color(color::DIM).child("GB"))
            .child(limit_switch);

        let of = server.to_string();
        let asked = Wanted::BackupPlan(of.clone());
        let waits = self.model.read(cx).asks_rights(&asked);
        let change_folder = button("backup-folder-change", "바꾸기", BtnStyle::Secondary)
            .name("백업 폴더 바꾸기")
            .turns(waits, WAITS)
            .on_click(cx.listener(move |page, _, window, cx| {
                page.pick_backup_folder(of.clone(), window, cx);
            }));
        // Before the first backup there may be no folder to open.
        let open_folder = plan.dir.is_some().then(|| {
            let (model, of) = (self.model.clone(), server.to_string());
            button("backup-folder-open", "열기", BtnStyle::Secondary)
                .icon(IconName::FolderOpen)
                .name("백업 폴더 열기")
                .on_click(move |_, _, cx| {
                    model.update(cx, |model, cx| model.open_backup_folder(&of, cx));
                })
        });
        let folder_buttons = div()
            .flex()
            .gap(size::CONTROL_GAP)
            .child(change_folder)
            .children(open_folder);
        // `None` until the first answer, which then stands with the page.
        let one_drive = self.folder.as_ref().and_then(|(_, said)| *said);
        let of_server = server.to_string();
        let folder_said = div()
            .when_some(plan.dir.as_ref(), |this, dir| {
                this.child(path_line("backup-folder-path", dir.display().to_string()))
            })
            .when_some(one_drive, |this, inside| {
                this.child(reveal(
                    format!("backup-one-drive-{of_server}"),
                    inside.then_some(()),
                    |(), _, _| {
                        div()
                            .text(text::CAPTION)
                            .text_color(color::WAIT)
                            .child(line("backup-folder-one-drive", ONE_DRIVE))
                    },
                ))
            });

        let set_by_schedule = interval.is_none().then(|| {
            div()
                .text(text::CAPTION)
                .text_color(color::DIM)
                .child(line("backup-interval-set", SET_BY_SCHEDULE))
        });
        Some(
            card()
                .flex_none()
                .px(size::BACKUP_SUM_PAD_X)
                .py(size::BACKUP_SETTINGS_PAD)
                .flex()
                .flex_col()
                .child(row("자동 백업 간격", set_by_schedule, interval_choice))
                .child(row("서버를 끌 때 백업", None::<Div>, on_stop))
                .child(row("오래된 자동 백업 지우기", None::<Div>, days_choice))
                .child(row("전체 용량 제한", None::<Div>, limit))
                .child(row("백업 폴더", Some(folder_said), folder_buttons)),
        )
    }
}

pub(super) fn is_empty(overview: &Overview) -> bool {
    overview.auto.backups.is_empty()
        && overview.manual.backups.is_empty()
        && overview.auto.unreadable + overview.manual.unreadable == 0
}

/// One setting: its name and what is said of it on the left, its control on the
/// right, which is read by its own name.
fn row(label: &'static str, said: Option<impl IntoElement>, control: impl IntoElement) -> Div {
    div()
        .min_h(size::FORM_ROW)
        .py(size::FORM_ROW_PAD)
        .flex()
        .items_center()
        .gap(size::FORM_ROW_GAP)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().text(text::LABEL).child(label))
                .children(said),
        )
        .child(div().flex_none().child(control))
}

/// The folder that came of the window of Windows, `Err` if that failed.
fn picked<E, C>(answer: Result<Result<Option<Vec<PathBuf>>, E>, C>) -> Result<Option<PathBuf>, ()> {
    match answer {
        Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
        Ok(Err(_)) => Err(()),
        // Closed with the app.
        Err(_) => Ok(None),
    }
}

/// The test platform has no folder window that fails, so what is made of its
/// answer is tried by itself.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_window_that_fails_is_not_taken_for_a_closed_one() {
        let dir = PathBuf::from(r"D:\new");
        let chosen = Ok::<_, ()>(Ok::<_, ()>(Some(vec![dir.clone()])));
        assert_eq!(picked(chosen), Ok(Some(dir)));
        // Closed without a choice, or gone with the app.
        assert_eq!(picked(Ok::<_, ()>(Ok::<_, ()>(None))), Ok(None));
        assert_eq!(picked(Err::<Result<_, ()>, _>(())), Ok(None));
        assert_eq!(picked(Ok::<_, ()>(Err(()))), Err(()));
    }
}
