//! The backups of a server: automatic and manual tabs, summary card with total
//! usage bar, active backup job progress and cancellation, creating manual
//! backups with notes, keeping/unkeeping, exporting as zip, deleting, and
//! restoring. The settings of the backups are in `settings`.

mod dialogs;
pub(crate) mod doomed;
mod settings;
pub(crate) mod text;

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    time::SystemTime,
};

use gpui_kit::{
    AnyElement, App, Bounds, Context, Div, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    Window,
    base::{ElementExt as _, Selectable as _},
    component::{WindowExt as _, dialog::DialogId},
    div, point,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    backup::{BackupInfo, BackupJob, Overview as BackupOverview, Tab, What},
    jobs::JobState,
    plans::AUTO_BACKUP,
};
use mcsm_ui::{
    BtnStyle, IconName, Rise as _, TabItem, arriving_in, button, card, context_menu, icon_button,
    keyed_focus, menu_entry, moving_bar, newcomers, progress_bar, tabs,
    tokens::{StyledText as _, color, radius, size, text as text_style},
    turning, with_scrollbar,
};

use crate::{
    app::{AppModel, BackupDemo, Page, WAITS, Wanted},
    downloads,
    messages::Notice,
    pages::nothing_yet,
    shell::line,
};

use self::dialogs::Restore;
use self::settings::{LimitField, is_empty};
use self::text::{
    format_backup_size, format_backup_time, format_backup_time_among, format_export_name,
    format_free, format_manual_caption, format_note, format_usage, shared_minutes, work_label,
};

pub const TITLE: &str = "백업";

const KEPT_STAYS: &str = "지킨 백업입니다. 지킴을 해제하면 지울 수 있습니다.";
const OVER_LIMIT: &str = "용량 제한을 넘었습니다. 필요 없는 백업을 지우거나 제한을 늘리세요";

/// A question that is open, and what it is about. It closes when another server
/// is in front, or the backup it is about is no longer listed.
struct Question {
    dialog: DialogId,
    server: String,
    backup: Option<(Tab, String)>,
}

pub struct BackupPage {
    model: Entity<AppModel>,
    /// The server whose backups are shown.
    server: Option<String>,
    /// Selected tab: automatic or manual.
    tab: Tab,
    /// Whether the initial `--demo backup-*` state has been applied.
    demo_applied: bool,
    scroll: ScrollHandle,
    /// Where the ⋯ of each line that was drawn is.
    places: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    /// Whether the settings are in front of the backups.
    settings: bool,
    limit: LimitField,
    /// The folder of the backups that was last asked about, and whether
    /// OneDrive has a hand in it; `None` before the first answer.
    folder: Option<(PathBuf, Option<bool>)>,
    /// What the choice of another folder found out of it, said until the look
    /// at the saved folder is over.
    chosen: Option<(PathBuf, bool)>,
    /// Counts what was asked of the backend before a dialog or a change: only
    /// the answer to the last counts.
    asked: u64,
    question: Option<Question>,
    /// Of [백업 설정] and of the way back from there.
    settings_focus: FocusHandle,
    back_focus: FocusHandle,
}

impl BackupPage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        let mut page = BackupPage {
            model,
            server: None,
            tab: Tab::Auto,
            demo_applied: false,
            scroll: ScrollHandle::new(),
            places: Rc::default(),
            settings: false,
            limit: LimitField::new(window, cx),
            folder: None,
            chosen: None,
            asked: 0,
            question: None,
            settings_focus: cx.focus_handle().tab_stop(true),
            back_focus: cx.focus_handle().tab_stop(true),
        };
        page.sync(window, cx);
        page
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let id = model
            .selected()
            .filter(|item| item.view().is_some())
            .map(|item| item.id.clone());
        if id != self.server {
            self.server = id;
            self.tab = Tab::Auto;
            self.settings = false;
            self.limit.forget();
            self.folder = None;
            self.places.borrow_mut().clear();
        }
        if !self.demo_applied
            && let Some(demo) = model.backup_demo()
            && let Some(server) = self.server.as_deref()
            && let Some(overview) = model.backups_of(server).cloned()
        {
            self.demo_applied = true;
            match demo {
                BackupDemo::Manual => {
                    self.tab = Tab::Manual;
                }
                BackupDemo::Restore => {
                    self.tab = Tab::Manual;
                    if let Some(first) = overview.manual.backups.into_iter().next() {
                        cx.defer_in(window, move |page, window, cx| {
                            let Some(server) = page.server.clone() else {
                                return;
                            };
                            let asked_for = Restore {
                                server,
                                tab: Tab::Manual,
                                backup: first,
                                what: What::World,
                            };
                            page.ask_restore(asked_for, window, cx);
                        });
                    }
                }
                BackupDemo::Settings => {
                    cx.defer_in(window, |page, window, cx| page.open_settings(window, cx));
                }
                BackupDemo::Folder => {
                    let server = server.to_string();
                    cx.defer_in(window, move |page, window, cx| {
                        page.open_settings(window, cx);
                        let dir = PathBuf::from(r"E:\OneDrive\참나무 마을 백업");
                        page.ask_move(server, dir, true, window, cx);
                    });
                }
            }
        }
        self.close_stale_question(window, cx);
        self.sync_settings(window, cx);
        cx.notify();
    }

    /// Whether the page has a blue button of its own that can be pressed: it
    /// has none in the settings and none before the backups are there, and
    /// [지금 백업] waits while something is done with them.
    pub(crate) fn has_blue(&self, cx: &App) -> bool {
        let model = self.model.read(cx);
        let Some(server) = self.server.as_deref().filter(|_| !self.settings) else {
            return false;
        };
        if model.backups_error(server).is_some() {
            return false;
        }
        let Some(overview) = model.backups_of(server) else {
            return false;
        };
        let busy = model
            .backup_job_of(server)
            .is_some_and(|job| matches!(job.state, JobState::Active));
        // [자동 백업 켜기], which waits for nothing.
        let turns_on = !busy && is_empty(overview) && automatic_off(model, server);
        turns_on || !busy && !model.asks_rights(&Wanted::BackUp(server.to_string()))
    }

    /// What of the page is in front: its settings or a list, and which.
    fn place(&self) -> (bool, Tab) {
        (self.settings, self.tab)
    }

    /// Whether the user has this page of the server before them.
    fn is_in_front(&self, server: &str, cx: &App) -> bool {
        let (page, of) = self.model.read(cx).page_in_front();
        page == Page::Backup && of.as_deref() == Some(server)
    }

    /// Whether this backup is one of those there are of the server.
    fn is_listed(&self, server: &str, tab: Tab, backup: &str, cx: &App) -> bool {
        let overview = self.model.read(cx).backups_of(server);
        overview.is_some_and(|overview| {
            let listing = match tab {
                Tab::Auto => &overview.auto,
                Tab::Manual => &overview.manual,
            };
            listing.backups.iter().any(|one| one.id == backup)
        })
    }

    /// The minutes in which more than one backup of a server was made, on
    /// either tab.
    fn shared_minutes_of(&self, server: &str, now: SystemTime, cx: &App) -> HashSet<String> {
        let overview = self.model.read(cx).backups_of(server);
        let made = overview.into_iter().flat_map(|overview| {
            let both = overview.auto.backups.iter();
            both.chain(&overview.manual.backups).map(|one| one.at)
        });
        shared_minutes(made, now)
    }

    /// When a backup of a server was made, as its line and the questions about
    /// it say.
    fn time_of(&self, server: &str, at: SystemTime, now: SystemTime, cx: &App) -> String {
        format_backup_time_among(at, now, &self.shared_minutes_of(server, now, cx))
    }

    /// Opens the menu of a backup at `place`, or below its ⋯.
    fn open_menu(
        &mut self,
        tab: Tab,
        backup: &str,
        place: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let below = self.places.borrow().get(backup).map(|at| {
            let left = at.right() - size::CONTEXT_MENU;
            point(left, at.bottom() + size::CONTENT_MENU_GAP)
        });
        let Some(server) = self.server.clone() else {
            return;
        };
        let info = self
            .model
            .read(cx)
            .backups_of(&server)
            .and_then(|overview| {
                let listing = match tab {
                    Tab::Auto => &overview.auto,
                    Tab::Manual => &overview.manual,
                };
                listing.backups.iter().find(|one| one.id == backup).cloned()
            });
        let (Some(place), Some(info)) = (place.or(below), info) else {
            return;
        };
        let at = self.time_of(&server, info.at, SystemTime::now(), cx);
        let page = cx.entity().downgrade();
        let delete = {
            let (page, info) = (page.clone(), info.clone());
            menu_entry(
                "backup-delete",
                "지우기",
                IconName::Trash,
                move |window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.confirm_delete(tab, &info, window, cx);
                    });
                },
            )
            .danger()
        };
        let menu = context_menu(at);
        let menu = match tab {
            Tab::Auto => {
                let kept = info.kept;
                let keep = {
                    let (model, server, id) = (self.model.clone(), server.clone(), info.id.clone());
                    let label = if kept { "지킴 해제" } else { "지키기" };
                    menu_entry("backup-keep", label, IconName::Lock, move |_, cx| {
                        model.update(cx, |model, cx| {
                            model.keep_backup(&server, &id, !kept, cx);
                        });
                    })
                };
                let export = {
                    let (page, info) = (page.clone(), info.clone());
                    menu_entry(
                        "backup-export",
                        "zip으로 내보내기",
                        IconName::Upload,
                        move |window, cx| {
                            let _ = page.update(cx, |page, cx| {
                                page.export_backup(&info, window, cx);
                            });
                        },
                    )
                };
                menu.entry(keep)
                    .entry(export)
                    .split()
                    .entry(delete.reason(kept.then_some(KEPT_STAYS)))
            }
            Tab::Manual => {
                let show = {
                    let (model, server, id) = (self.model.clone(), server.clone(), info.id.clone());
                    menu_entry(
                        "backup-show",
                        "탐색기에서 보기",
                        IconName::FolderOpen,
                        move |_, cx| {
                            model.update(cx, |model, cx| model.show_backup(&server, &id, cx));
                        },
                    )
                };
                let note = {
                    let (page, info) = (page.clone(), info.clone());
                    menu_entry(
                        "backup-note",
                        "메모",
                        IconName::Pencil,
                        move |window, cx| {
                            let _ = page.update(cx, |page, cx| {
                                page.open_note_dialog(&info, window, cx);
                            });
                        },
                    )
                };
                menu.entry(show).entry(note).split().entry(delete)
            }
        };
        menu.open(place, window, cx);
    }

    /// Notes the question just opened, to close it when it is about nothing any
    /// more.
    fn asks(&mut self, dialog: DialogId, server: &str, backup: Option<(Tab, &str)>) {
        self.question = Some(Question {
            dialog,
            server: server.to_string(),
            backup: backup.map(|(tab, id)| (tab, id.to_string())),
        });
    }

    fn close_stale_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(question) = &self.question else {
            return;
        };
        let stands = self.server.as_deref() == Some(question.server.as_str())
            && question
                .backup
                .as_ref()
                .is_none_or(|(tab, id)| self.is_listed(&question.server, *tab, id, cx));
        if !stands {
            window.close_dialog_by_id(question.dialog, cx);
            self.question = None;
        }
    }

    fn next_question(&mut self) -> u64 {
        self.asked += 1;
        self.asked
    }

    fn export_backup(&mut self, backup: &BackupInfo, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let (server_name, initial_dir) = {
            let model = self.model.read(cx);
            let name = model.name_of(&server);
            let dir = model
                .settings()
                .map(|s| s.servers_dir.clone())
                .unwrap_or_default();
            (name, dir)
        };
        let suggested = format_export_name(&server_name, backup.at);
        let chosen = cx.prompt_for_new_path(&initial_dir, Some(&suggested));
        let backup_id = backup.id.clone();
        let model = self.model.clone();
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let _ = cx.update(|_, cx| {
                model.update(cx, |model, cx| {
                    model.export_backup(&server, &backup_id, path, cx);
                });
            });
        })
        .detach();
    }

    fn job_card(&self, job: &BackupJob) -> Div {
        let id = job.id;
        let title = work_label(job.work);
        let doing = downloads::backup_doing(job);
        let fraction = job
            .total
            .filter(|total| *total > 0)
            .map(|total| job.done as f32 / total as f32);
        let model = self.model.clone();
        card()
            .flex_none()
            .px(size::BACKUP_SUM_PAD_X)
            .py(size::BACKUP_SUM_PAD_Y)
            .mb(size::CARD_GAP)
            .flex()
            .flex_col()
            .gap(size::BACKUP_BAR_ABOVE)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(size::HEADER_GAP)
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .text(text_style::HEADING)
                                    .child(line("backup-job-title", title)),
                            )
                            .child(
                                div()
                                    .text(text_style::CAPTION)
                                    .text_color(color::DIM)
                                    .tabular()
                                    .child(line("backup-job-step", doing)),
                            ),
                    )
                    .children(downloads::can_cancel(job).then(|| {
                        button("backup-job-cancel", "취소", BtnStyle::Secondary).on_click(
                            move |_, _, cx| {
                                model.update(cx, |model, cx| model.cancel_backup(id, cx));
                            },
                        )
                    })),
            )
            .child({
                let name = SharedString::from(format!("{title} 진행"));
                match fraction {
                    Some(fraction) => progress_bar(fraction, name),
                    None => moving_bar(name),
                }
                .id("backup-job-bar")
            })
    }

    /// Why the backups cannot be read, and to look again.
    fn cannot_read(
        &self,
        server: &str,
        notice: Notice,
        again: fn(&mut AppModel, &str, &mut Context<AppModel>),
    ) -> Div {
        let (model, server) = (self.model.clone(), server.to_string());
        card()
            .flex_none()
            .p(size::DIALOG_PAD)
            .flex()
            .flex_col()
            .items_start()
            .gap(size::DIALOG_GAP)
            .child(line("backup-error-what", notice.what))
            .child(
                div()
                    .text_color(color::DIM)
                    .child(line("backup-error-fix", notice.fix)),
            )
            .child(
                button("backup-retry", "다시 확인", BtnStyle::Secondary).on_click(
                    move |_, _, cx| {
                        model.update(cx, |model, cx| again(model, &server, cx));
                    },
                ),
            )
    }

    /// [지금 백업], beside [백업 설정] on both tabs. It waits while something
    /// else is done with the backups, and says what.
    fn now_button(
        &self,
        active_job: Option<&BackupJob>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let asked = Wanted::BackUp(self.server.clone().unwrap_or_default());
        let waits = self.model.read(cx).asks_rights(&asked);
        let now = button("backup-now", "지금 백업", BtnStyle::Primary)
            .icon(IconName::Archive)
            .turns(waits, WAITS)
            .disabled(active_job.is_some())
            .on_click(cx.listener(|page, _, window, cx| {
                page.ask_manual_backup(window, cx);
            }));
        match active_job {
            Some(job) => now.reason(format!("{} 중입니다", work_label(job.work))),
            None => now,
        }
    }

    fn summary_card(
        &self,
        server: &str,
        overview: &BackupOverview,
        next_auto: Option<SystemTime>,
        backup_dir: Option<&PathBuf>,
        now: SystemTime,
    ) -> Div {
        let taken = overview.auto.bytes + overview.manual.bytes;
        let (usage_head, usage_bar) = format_usage(taken, overview.limit);
        let free_line = overview.free.map(|free| {
            div()
                .text(text_style::CAPTION)
                .text_color(if free == 0 { color::WAIT } else { color::DIM })
                .tabular()
                .child(line(
                    "backup-free",
                    format_free(free, backup_dir.map(PathBuf::as_path)),
                ))
        });
        let usage_col = div()
            .flex_1()
            .min_w_0()
            .max_w(size::BACKUP_USE_MAX)
            .child(
                div()
                    .text(text_style::HEADING)
                    .tabular()
                    .child(line("backup-usage", usage_head)),
            )
            .when_some(usage_bar, |this, (label, fraction)| {
                // Another server's is another bar: it does not fill from what
                // the one before held.
                let bar =
                    progress_bar(fraction, label.into()).id(format!("backup-usage-bar-{server}"));
                this.child(div().mt(size::BACKUP_BAR_ABOVE).child(bar))
            });

        let row = match self.tab {
            Tab::Auto => {
                let last_text = match overview.auto.backups.first() {
                    Some(first) => format!("마지막 백업 {}", format_backup_time(first.at, now)),
                    None => "마지막 백업 없음".to_string(),
                };
                let next_text = match next_auto {
                    Some(at) => format!("다음은 {}", format_backup_time(at, now)),
                    None => "자동 백업 꺼짐".to_string(),
                };
                let count_text = format!(
                    "{}개, 모두 {}",
                    overview.auto.backups.len(),
                    format_backup_size(overview.auto.bytes)
                );
                div()
                    .flex()
                    .items_center()
                    .gap(size::BACKUP_SUM_GAP)
                    .child(
                        div()
                            .flex_none()
                            .child(
                                div()
                                    .text(text_style::HEADING)
                                    .child(line("backup-last", last_text)),
                            )
                            .child(
                                div()
                                    .text(text_style::CAPTION)
                                    .text_color(color::DIM)
                                    .child(line("backup-next", next_text)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .child(
                                div()
                                    .text(text_style::HEADING)
                                    .tabular()
                                    .child(line("backup-auto-count", count_text)),
                            )
                            .children(free_line),
                    )
                    .child(usage_col)
            }
            Tab::Manual => {
                let count_text = format!(
                    "{}개, 모두 {}",
                    overview.manual.backups.len(),
                    format_backup_size(overview.manual.bytes)
                );
                div()
                    .flex()
                    .items_center()
                    .gap(size::BACKUP_SUM_GAP)
                    .child(
                        div()
                            .flex_none()
                            .child(
                                div()
                                    .text(text_style::HEADING)
                                    .tabular()
                                    .child(line("backup-manual-count", count_text)),
                            )
                            .children(free_line),
                    )
                    .child(div().flex_1().min_w_0().child(usage_col))
            }
        };
        let unreadable = overview.auto.unreadable + overview.manual.unreadable;

        card()
            .flex_none()
            .px(size::BACKUP_SUM_PAD_X)
            .py(size::BACKUP_SUM_PAD_Y)
            .mb(size::CARD_GAP)
            .flex()
            .flex_col()
            .gap(size::CONTROL_GAP)
            .child(row)
            .when(unreadable > 0, |this| {
                let said = format!("읽을 수 없는 백업 {unreadable}개");
                this.child(
                    div()
                        .text(text_style::CAPTION)
                        .text_color(color::WAIT)
                        .child(line("backup-unreadable", said)),
                )
            })
            .when(overview.is_over(), |this| {
                this.child(
                    div()
                        .text(text_style::CAPTION)
                        .text_color(color::WAIT)
                        .child(line("backup-over-limit", OVER_LIMIT)),
                )
            })
    }

    fn backup_row(
        &self,
        tab: Tab,
        info: &BackupInfo,
        now: SystemTime,
        shared: &HashSet<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let at = format_backup_time_among(info.at, now, shared);
        let sub = match tab {
            Tab::Auto => format_note(tab, info),
            Tab::Manual => format_manual_caption(info),
        };
        let size_str = format_backup_size(info.new_bytes);
        // Keys of what the row is about, not of its place: the focus and a press
        // under way stay with their backup when the list changes.
        let of = format!(
            "{}/{}/{}",
            self.server.as_deref().unwrap_or_default(),
            match tab {
                Tab::Auto => "auto",
                Tab::Manual => "manual",
            },
            info.id
        );
        let key = |part: &str| SharedString::from(format!("backup-{part}/{of}"));

        // The keyboard of a lock that is gone, with the keeping, stays on its
        // line.
        let lock_focus = keyed_focus(&key("keep").into(), window, cx);
        let restore_focus = keyed_focus(&key("restore").into(), window, cx);
        if !info.kept && lock_focus.is_focused(window) {
            restore_focus.focus(window, cx);
        }

        // Where it is kept the lock is seen, and takes it off. All else is in
        // the menu, by name.
        let lock = (tab == Tab::Auto).then(|| {
            let lock = info.kept.then(|| {
                let (model, server) = (self.model.clone(), self.server.clone());
                let id = info.id.clone();
                icon_button(key("keep"), IconName::Lock, &format!("{at}, 지킴 해제"))
                    .small()
                    .description("지킨 백업")
                    .selected(true)
                    .track_focus(&lock_focus)
                    .on_click(move |_, _, cx| {
                        if let Some(server) = &server {
                            model.update(cx, |model, cx| {
                                model.keep_backup(server, &id, false, cx);
                            });
                        }
                    })
            });
            div().w(size::ICON_BUTTON_SMALL).flex_none().children(lock)
        });

        let restore_info = info.clone();
        let of_server = self.server.clone().unwrap_or_default();
        let restore_btn = button(key("restore"), "되살리기", BtnStyle::Secondary)
            .small()
            .track_focus(&restore_focus)
            .name(format!("{at}, 되살리기"))
            .on_click(cx.listener(move |page, _, window, cx| {
                let asked_for = Restore {
                    server: of_server.clone(),
                    tab,
                    backup: restore_info.clone(),
                    what: What::World,
                };
                page.ask_restore(asked_for, window, cx);
            }));

        let id = info.id.clone();
        let more = icon_button(key("menu"), IconName::Ellipsis, &format!("{at} 메뉴"))
            .small()
            .on_click(cx.listener(move |page, _, window, cx| {
                page.open_menu(tab, &id, None, window, cx);
            }));
        let (places, id) = (self.places.clone(), info.id.clone());
        let more = div()
            .flex_none()
            .on_prepaint(move |bounds, _, _| {
                places.borrow_mut().insert(id.clone(), bounds);
            })
            .child(more);

        let id = info.id.clone();
        div()
            .id(key("row"))
            .min_h(size::BACKUP_ROW)
            .px(size::BACKUP_ROW_PAD_X)
            .rounded(radius::CONTROL)
            .flex()
            .items_center()
            .gap(size::BACKUP_ROW_GAP)
            .hover(|style| style.bg(color::RAIL))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |page, event: &MouseDownEvent, window, cx| {
                    page.open_menu(tab, &id, Some(event.position), window, cx);
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text(text_style::LABEL)
                            .truncate()
                            .child(line(key("at"), at)),
                    )
                    .when(!sub.is_empty(), |this| {
                        this.child(
                            div()
                                .text(text_style::CAPTION)
                                .text_color(color::DIM)
                                .truncate()
                                .child(line(key("sub"), sub)),
                        )
                    }),
            )
            .child(
                div()
                    .w(size::BACKUP_SIZE_COL)
                    .flex_none()
                    .flex()
                    .justify_end()
                    .text(text_style::BODY)
                    .text_color(color::DIM)
                    .tabular()
                    .child(line(key("size"), size_str)),
            )
            .children(lock)
            .child(restore_btn)
            .child(more)
            .into_any_element()
    }
}

/// Whether the backups of a server are made neither by the time nor at its stop.
/// Nothing is said before it is known.
fn automatic_off(model: &AppModel, server: &str) -> bool {
    let by_time = model
        .schedules_of(server)
        .is_some_and(|all| all.iter().any(|one| one.id == AUTO_BACKUP && one.on));
    !by_time
        && model
            .backup_plan_of(server)
            .is_some_and(|plan| !plan.on_stop)
}

/// What the place of the card above the list keeps: the card of the work in hand
/// takes the place of that of what there is, and back.
#[derive(Default)]
struct TopCard {
    of_job: bool,
    /// The height it goes from, and that it was drawn with last.
    from: Pixels,
    drawn: Rc<Cell<Pixels>>,
    /// That of the card in it.
    full: Rc<Cell<Pixels>>,
}

/// `card`, whose place opens or closes to its height as it takes that of
/// another one. `of_job` tells which of the two it is.
fn top_card(
    card: Div,
    server: &str,
    of_job: bool,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let part = arriving_in("backup-top", server.to_string(), of_job, window, cx);
    let kept = window.use_keyed_state("backup-top-card", cx, |_, _| TopCard {
        of_job,
        ..TopCard::default()
    });
    let (from, drawn, full) = kept.update(cx, |kept, _| {
        if kept.of_job != of_job {
            (kept.of_job, kept.from) = (of_job, kept.drawn.get());
        }
        (kept.from, kept.drawn.clone(), kept.full.clone())
    });
    let height = full.clone();
    let inside = div()
        .flex()
        .flex_col()
        .flex_none()
        .on_prepaint(move |bounds, _, _| full.set(bounds.size.height))
        .risen(part, Pixels::ZERO)
        .child(card);
    div()
        .flex()
        .flex_col()
        .flex_none()
        .when(part < 1., |this| {
            this.h(from + (height.get() - from) * part)
                .overflow_hidden()
        })
        .on_prepaint(move |bounds, _, _| drawn.set(bounds.size.height))
        .child(inside)
}

/// Where the page waits for the backups to be read.
fn waiting() -> AnyElement {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .child(turning("backup-reading", "백업을 불러오는 중"))
        .into_any_element()
}

/// Takes the room that is left of the page.
fn column() -> Div {
    div().flex_1().min_h_0().flex().flex_col()
}

impl Render for BackupPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(server) = self.server.clone() else {
            return div().into_any_element();
        };
        let of = server.clone();
        let place = arriving_in("backup-place", of, self.settings, window, cx);
        if self.settings {
            let settings = self.settings_view(&server, window, cx);
            return column()
                .risen(place, size::ARRIVE)
                .child(settings)
                .into_any_element();
        }
        let (error, overview, active_job, next_auto, backup_dir, automatic_off) = {
            let model = self.model.read(cx);
            let error = model.backups_error(&server).cloned();
            let overview = model.backups_of(&server).cloned();
            let active_job = model
                .backup_job_of(&server)
                .filter(|job| matches!(job.state, JobState::Active))
                .cloned();
            let next_auto = model.schedule_next_of(&server, AUTO_BACKUP);
            let backup_dir = model
                .backup_plan_of(&server)
                .and_then(|plan| plan.dir.clone())
                .or_else(|| model.settings().map(|s| s.servers_dir.clone()));
            let automatic_off = automatic_off(model, &server);
            (
                error,
                overview,
                active_job,
                next_auto,
                backup_dir,
                automatic_off,
            )
        };
        // Where there are no tabs, [백업 설정] stands where their row would be.
        let settings_row = |page: &Self, cx: &mut Context<Self>| {
            div()
                .flex()
                .flex_none()
                .justify_end()
                .mb(size::CARD_GAP)
                .child(page.settings_button(cx))
        };

        // What goes on is shown, and can be stopped, whether the list is there
        // or not.
        if (error.is_some() || overview.is_none())
            && let Some(job) = &active_job
        {
            let job_card = self.job_card(job);
            let said =
                error.map(|notice| self.cannot_read(&server, notice, AppModel::load_backups));
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .child(settings_row(self, cx))
                .child(job_card)
                .children(said)
                .into_any_element();
        }

        if let Some(notice) = error {
            // The folder is chosen anew in the settings.
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .child(settings_row(self, cx))
                .child(self.cannot_read(&server, notice, AppModel::load_backups))
                .into_any_element();
        }

        let Some(overview) = overview else {
            return waiting();
        };

        if active_job.is_none() && is_empty(&overview) {
            let asked = Wanted::BackUp(server.clone());
            let waits = self.model.read(cx).asks_rights(&asked);
            let now = button(
                "backup-empty-now",
                "지금 백업",
                if automatic_off {
                    BtnStyle::Secondary
                } else {
                    BtnStyle::Primary
                },
            )
            .icon(IconName::Archive)
            .turns(waits, WAITS)
            .on_click(cx.listener(|page, _, window, cx| {
                page.ask_manual_backup(window, cx);
            }));
            let turn_on = automatic_off.then(|| {
                button("backup-empty-auto", "자동 백업 켜기", BtnStyle::Primary).on_click(
                    cx.listener(move |page, _, _, cx| page.turn_on_automatic(&server, cx)),
                )
            });
            let middle = div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(size::DIALOG_PAD)
                .child(
                    div()
                        .text(text_style::SERVER_NAME)
                        .child(line("backup-empty", "아직 백업이 없습니다")),
                )
                .child(
                    div()
                        .flex()
                        .gap(size::CONTROL_GAP)
                        .children(turn_on)
                        .child(now),
                );
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .child(settings_row(self, cx))
                .child(middle)
                .into_any_element();
        }

        let auto_count = overview.auto.backups.len() as u32;
        let manual_count = overview.manual.backups.len() as u32;
        let tab_items = [
            TabItem::new("자동 백업").count((auto_count > 0).then_some(auto_count)),
            TabItem::new("수동 백업").count((manual_count > 0).then_some(manual_count)),
        ];
        let selected_tab = match self.tab {
            Tab::Auto => 0,
            Tab::Manual => 1,
        };
        let page_for_tab = cx.entity().downgrade();
        let tab_bar = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .mb(size::CARD_GAP)
            .child(
                tabs("backup-tabs", &tab_items, selected_tab)
                    .name("백업 종류")
                    .on_select(move |ix, _, cx| {
                        let _ = page_for_tab.update(cx, |page, cx| {
                            page.tab = if ix == 0 { Tab::Auto } else { Tab::Manual };
                            cx.notify();
                        });
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap(size::CONTROL_GAP)
                    .child(self.now_button(active_job.as_ref(), cx))
                    .child(self.settings_button(cx)),
            );

        let now = SystemTime::now();
        let card_above = match &active_job {
            Some(job) => self.job_card(job),
            None => self.summary_card(&server, &overview, next_auto, backup_dir.as_ref(), now),
        };
        let above = top_card(card_above, &server, active_job.is_some(), window, cx);

        let items = match self.tab {
            Tab::Auto => &overview.auto.backups,
            Tab::Manual => &overview.manual.backups,
        };
        let shown = format!("{server}-{selected_tab}");
        let arrived = arriving_in("backup-tab", server.clone(), selected_tab, window, cx);
        let ids = items.iter().map(|info| info.id.clone());
        let came = newcomers("backup-came", shown, ids, window, cx);
        let list_card: AnyElement = if items.is_empty() {
            // [지금 백업] is above already.
            nothing_yet("backup-tab-empty", "아직 백업이 없습니다", []).into_any_element()
        } else {
            let shared = self.shared_minutes_of(&server, now, cx);
            let rows: Vec<AnyElement> = items
                .iter()
                .map(|info| {
                    let row = self.backup_row(self.tab, info, now, &shared, window, cx);
                    let part = came.get(&info.id).copied().unwrap_or(1.);
                    div()
                        .flex_none()
                        .risen(part, Pixels::ZERO)
                        .child(row)
                        .into_any_element()
                })
                .collect();
            // As high as its lines, and no higher than there is room for.
            let height = size::BACKUP_ROW * items.len() as f32 + size::BACKUP_LIST_PAD * 2.;
            let list = div()
                .id("backup-list")
                .test_support()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .flex()
                .flex_col()
                .children(rows);
            // The padding is around the scrolled part: the bar lies over that
            // part alone, or it would be there with nothing to scroll.
            let place = div()
                .id("backup-list-place")
                .test_support()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .p(size::BACKUP_LIST_PAD)
                .pr(size::BAR_ROOM)
                .child(list);
            card()
                .h(height)
                .flex_shrink(1.0)
                .min_h_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    with_scrollbar(place, "backup-bar", &self.scroll, size::BACKUP_LIST_PAD)
                        .flex_1()
                        .min_h_0(),
                )
                .into_any_element()
        };

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .risen(place, size::ARRIVE)
            .child(tab_bar)
            .child(above)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .risen(arrived, size::ARRIVE)
                    .child(list_card),
            )
            .into_any_element()
    }
}
