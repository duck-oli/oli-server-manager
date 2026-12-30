//! The download button of the rail and the list it opens: everything the app
//! fetches, with how far it is, what went wrong and what to do about it. What
//! is done with the backups is there too while it goes on, whatever page is in
//! front.

use std::{rc::Rc, sync::Arc};

use gpui_kit::{
    AnyElement, ClickEvent, Context, ElementId, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
    base::Button,
    base::Selectable as _,
    component::scroll::{Scrollbar, ScrollbarAxis},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    Error,
    backup::{BackupJob, Stage, Work},
    install::Step,
    jobs::{self, JobState, JobView, Ring},
};
use mcsm_ui::{
    BtnStyle, IconName, RingState, Rise as _, button as ui_button, coming_or_going, focus_mark,
    icon, icon_button, keyed_focus, newcomers, progress_bar, progress_ring,
    tokens::{self, StyledText as _, color, radius, size, text},
    usable,
};

use crate::{
    app::{AppModel, WAITS, Wanted, WorldPut},
    messages::{explain, explain_warning},
    shell::{Shell, line},
};

const MB: u64 = 1024 * 1024;

/// What the ring of the button shows, and what the button is called.
fn ring(model: &AppModel) -> (RingState, String) {
    let jobs: Vec<JobView> = model.downloads().cloned().collect();
    match jobs::overall(&jobs) {
        Ring::Idle if model.backing_up() => (RingState::Unknown, "다운로드, 백업 중".to_string()),
        Ring::Idle if !model.world_puts().is_empty() => {
            (RingState::Unknown, "다운로드, 월드 넣는 중".to_string())
        }
        Ring::Idle => (RingState::Idle, "다운로드".to_string()),
        Ring::Unknown => (RingState::Unknown, "다운로드, 받는 중".to_string()),
        Ring::Fraction(done) => {
            let state = RingState::Fraction(done);
            let percent = state.percent().unwrap_or_default();
            (state, format!("다운로드, 받는 중 {percent}%"))
        }
    }
}

pub(crate) fn button(shell: &Shell, cx: &mut Context<Shell>) -> AnyElement {
    let model = shell.model().read(cx);
    let (state, name) = ring(model);
    let dot = model.download_dot();
    let shell_view = cx.entity();
    progress_ring(state, IconName::Download, "받는 중".into())
        .id("downloads")
        .label(name)
        .dot(dot)
        .selected(shell.downloads_open())
        .on_click(move |_: &ClickEvent, window, cx| {
            shell_view.update(cx, |shell, cx| shell.toggle_downloads(window, cx));
        })
        .into_any_element()
}

/// "33 / 53 MB", or in GB once that is large.
fn amounts(done: u64, total: u64) -> String {
    if total >= 1024 * MB {
        let gb = |bytes: u64| bytes as f64 / (1024 * MB) as f64;
        format!("{:.1} / {:.1} GB", gb(done), gb(total))
    } else {
        format!("{} / {} MB", done / MB, total / MB)
    }
}

/// What the button of a job that did not end well says: one that failed for
/// lack of rights asks for them.
pub(crate) fn retry_label(job: &JobView) -> &'static str {
    match &job.state {
        JobState::Failed(error) if matches!(**error, Error::NeedsRights { .. }) => "권한 허용",
        _ => "다시 시도",
    }
}

/// What a job that goes on does.
pub(crate) fn doing(job: &JobView) -> String {
    let what = match job.step {
        Step::Java => "Java 받는 중",
        Step::Download => "서버 파일 받는 중",
        Step::Kept => "보관한 코어를 쓰는 중",
        Step::Setup => "설치하는 중",
        Step::Settings => "설정 목록을 만드는 중",
        Step::Copy => "복사하는 중",
        Step::Pack => "모드팩 파일 받는 중",
        Step::Finish => "마무리하는 중",
    };
    match job.total {
        Some(total) if total > 0 => format!("{what}, {}", amounts(job.done, total)),
        _ => what.to_string(),
    }
}

/// What is done with the backups of a server.
pub(crate) fn backup_title(job: &BackupJob, server: &str) -> String {
    let what = match job.work {
        Work::Auto => "자동 백업",
        Work::Manual => "백업",
        Work::Restore => "되살리기",
        Work::Export => "백업 내보내기",
        Work::Move => "백업 옮기기",
        Work::Core => "코어 바꾸기",
        Work::World => "월드 바꾸기",
        Work::Pack => "모드팩 업데이트",
    };
    format!("{server} {what}")
}

/// A job that the app shows, which may have a way to give it up.
pub(crate) trait Going {
    /// See [`can_cancel`].
    fn can_be_given_up(&self) -> bool;
}

impl Going for BackupJob {
    /// A change of a core, or an update of a modpack, only can while what
    /// comes is got: what follows goes to its end or back by itself. So does a
    /// backup that is put back, once the first file is moved.
    fn can_be_given_up(&self) -> bool {
        match self.work {
            Work::Core | Work::Pack => self.stage == Stage::Fetching,
            Work::Restore => !matches!(self.stage, Stage::Swapping | Stage::Tidying),
            _ => true,
        }
    }
}

impl Going for JobView {
    /// Making, adding and copying a server leave nothing behind when they are
    /// given up, at whatever step.
    fn can_be_given_up(&self) -> bool {
        matches!(self.state, JobState::Active)
    }
}

/// Whether it can be given up now: the one rule for every place that offers
/// that, the list of downloads, the page of a job, the page of the backups and
/// the line of the core.
pub(crate) fn can_cancel(job: &impl Going) -> bool {
    job.can_be_given_up()
}

/// How far that is.
pub(crate) fn backup_doing(job: &BackupJob) -> String {
    let what = match (job.stage, job.work) {
        (Stage::Waiting, _) => "기다리는 중",
        (Stage::Fetching, Work::Pack) => "모드팩 파일 받는 중",
        (Stage::Fetching, _) => "새 코어를 준비하는 중",
        (Stage::Saving, _) => "서버가 월드를 저장하는 중",
        (Stage::Copying, Work::Restore) => "백업을 꺼내는 중",
        (Stage::Copying, Work::Export) => "내보내는 중",
        (Stage::Copying, Work::Move) => "옮기는 중",
        (Stage::Copying, _) => "담는 중",
        (Stage::Checking, _) => "확인하는 중",
        (Stage::Tidying, _) => "정리하는 중",
        (Stage::Stopping, _) => "서버를 끄는 중",
        (Stage::Swapping, Work::Core) => "코어를 바꾸는 중",
        (Stage::Swapping, Work::Pack) => "모드팩을 바꾸는 중",
        (Stage::Swapping, _) => "서버 폴더에 넣는 중",
    };
    match job.total {
        Some(total) if total > 0 => format!("{what}, {}", amounts(job.done, total)),
        _ => what.to_string(),
    }
}

/// Something that is being done with the backups of a server.
fn backup_entry(shell: &Shell, job: &BackupJob, cx: &mut Context<Shell>) -> AnyElement {
    let id = job.id;
    let name = shell.model().read(cx).name_of(&job.server_id);
    let title: SharedString = backup_title(job, &name).into();
    let fraction = job
        .total
        .filter(|total| *total > 0)
        .map(|total| job.done as f32 / total as f32);
    let text_block = div()
        .flex_1()
        .min_w_0()
        .child(div().text(text::LABEL).truncate().child(title.clone()))
        .child(
            div()
                .text(text::CAPTION)
                .opacity(tokens::POPUP_CAPTION_OPACITY)
                .child(line(
                    SharedString::from(format!("backup-{id}")),
                    backup_doing(job),
                )),
        );
    let model = shell.model().clone();
    let row = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(size::DOWNLOAD_GAP)
        .child(text_block)
        .children(can_cancel(job).then(|| {
            icon_button(
                SharedString::from(format!("cancel-backup-{id}")),
                IconName::X,
                &format!("{title} 취소"),
            )
            .tiny()
            .on_raised()
            .on_click(move |_, _, cx| {
                model.update(cx, |model, cx| model.cancel_backup(id, cx));
            })
        }))
        .into_any_element()
        .pipe_bar(fraction.map(|f| (f, format!("{title} 진행"), u64::MAX - id)));
    div().py(size::DOWNLOAD_PAD).child(row).into_any_element()
}

/// A world that is being put into a server.
fn world_entry(shell: &Shell, put: &WorldPut, cx: &mut Context<Shell>) -> AnyElement {
    let id = put.id;
    let name = shell.model().read(cx).name_of(&put.server);
    let title: SharedString = format!("{name} 월드 넣기").into();
    let total = put.total.filter(|total| *total > 0);
    let doing = match total {
        Some(total) => format!("넣는 중, {}", amounts(put.done, total)),
        None => "넣는 중".to_string(),
    };
    let fraction = total.map(|total| put.done as f32 / total as f32);
    let text_block = div()
        .flex_1()
        .min_w_0()
        .child(div().text(text::LABEL).truncate().child(title.clone()))
        .child(
            div()
                .text(text::CAPTION)
                .opacity(tokens::POPUP_CAPTION_OPACITY)
                .child(line(SharedString::from(format!("world-{id}")), doing)),
        );
    let model = shell.model().clone();
    let row = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(size::DOWNLOAD_GAP)
        .child(text_block)
        .child(
            icon_button(
                SharedString::from(format!("cancel-world-{id}")),
                IconName::X,
                &format!("{title} 취소"),
            )
            .tiny()
            .on_raised()
            .on_click(move |_, _, cx| {
                model.update(cx, |model, cx| model.cancel_world_put(id, cx));
            }),
        )
        .into_any_element()
        .pipe_bar(fraction.map(|f| (f, format!("{title} 진행"), u64::MAX / 2 - id)));
    div().py(size::DOWNLOAD_PAD).child(row).into_any_element()
}

/// The second line of an entry: what it does, or how it ended.
fn second_lines(model: &AppModel, job: &JobView) -> Vec<String> {
    let mut lines = match &job.state {
        JobState::Active => vec![doing(job)],
        JobState::Done => {
            let lines = vec![if job.server_id.is_some() {
                "다 만들었습니다".to_string()
            } else {
                "받았습니다".to_string()
            }];
            lines
        }
        JobState::Failed(error) => {
            let notice = model.job_failure(job.id, error);
            vec![notice.what, notice.fix]
        }
        JobState::Cancelled => vec![explain(&Error::Cancelled).what],
    };
    if !matches!(job.state, JobState::Active) {
        lines.extend(job.warnings.iter().map(|w| {
            let notice = explain_warning(w);
            format!("{} {}", notice.what, notice.fix)
        }));
    }
    lines
}

fn second_line(ix: usize, job: u64, text_: String) -> impl IntoElement {
    div()
        .text(text::CAPTION)
        .opacity(tokens::POPUP_CAPTION_OPACITY)
        .child(line(SharedString::from(format!("job-{job}-{ix}")), text_))
}

fn entry(shell: &Shell, job: &JobView, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let id = job.id;
    let title: SharedString = job.title.clone().into();
    let lines = second_lines(shell.model().read(cx), job);
    let text_block = div()
        .flex_1()
        .min_w_0()
        .child(div().text(text::LABEL).truncate().child(title.clone()))
        .children(
            lines
                .into_iter()
                .enumerate()
                .map(|(ix, text)| second_line(ix, id, text)),
        );

    let row = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(size::DOWNLOAD_GAP);
    let model = shell.model().clone();
    let waits = model.read(cx).asks_rights(&Wanted::Retry(id));
    let element = match &job.state {
        JobState::Active => {
            let fraction = job
                .total
                .filter(|total| *total > 0)
                .map(|total| job.done as f32 / total as f32);
            let bar = match job.step {
                Step::Copy => format!("{title} 복사하는 중"),
                _ => format!("{title} 받는 중"),
            };
            row.child(text_block)
                .children(can_cancel(job).then(|| {
                    icon_button(
                        SharedString::from(format!("cancel-{id}")),
                        IconName::X,
                        &format!("{title} 취소"),
                    )
                    .tiny()
                    .on_raised()
                    .on_click(move |_, _, cx| {
                        model.update(cx, |model, cx| model.cancel_job(id, cx));
                    })
                }))
                .into_any_element()
                .pipe_bar(fraction.map(|f| (f, bar, id)))
        }
        JobState::Done => match shell.model().read(cx).leads_to(job) {
            // The whole entry leads to the server that was made.
            Some(server) => {
                let shell_view = cx.entity();
                let name = format!("{title}, 다 만들었습니다");
                let key = ElementId::from(SharedString::from(format!("open-{id}")));
                let focus = keyed_focus(&key, window, cx);
                Button::new(key)
                    .track_focus(&focus)
                    .accessibility_label(name)
                    .relative()
                    .w_full()
                    .justify_between()
                    .rounded(radius::CONTROL)
                    .cursor_pointer()
                    .gap(size::DOWNLOAD_GAP)
                    .hover(|style| style.bg(color::OVER))
                    .child(text_block)
                    .child(icon(IconName::Check, size::ICON, color::TEXT))
                    .children(focus_mark(&focus, radius::CONTROL, window))
                    .on_click(move |_, window: &mut Window, cx| {
                        model.update(cx, |model, cx| model.show(&server, cx));
                        shell_view.update(cx, |shell, cx| shell.close_downloads(window, cx));
                    })
                    .into_any_element()
            }
            None => row
                .child(text_block)
                .child(icon(IconName::Check, size::ICON, color::TEXT))
                .into_any_element(),
        },
        JobState::Failed(_) | JobState::Cancelled => row
            .child(text_block)
            .child(
                ui_button(
                    SharedString::from(format!("retry-{id}")),
                    retry_label(job),
                    BtnStyle::Secondary,
                )
                .small()
                .on_raised()
                .name(format!("{title} {}", retry_label(job)))
                .turns(waits, WAITS)
                .on_click(move |_, _, cx| {
                    model.update(cx, |model, cx| model.retry_job(id, cx));
                }),
            )
            .into_any_element(),
    };
    div()
        .py(size::DOWNLOAD_PAD)
        .child(element)
        .into_any_element()
}

/// Puts the bar of a download below its line.
trait PipeBar {
    fn pipe_bar(self, bar: Option<(f32, String, u64)>) -> AnyElement;
}

impl PipeBar for AnyElement {
    fn pipe_bar(self, bar: Option<(f32, String, u64)>) -> AnyElement {
        let bar = bar.map(|(fraction, name, id)| {
            div().mt(size::DOWNLOAD_BAR_ABOVE).child(
                progress_bar(fraction, name.into())
                    .id(SharedString::from(format!("bar-{id}")))
                    .on_raised(),
            )
        });
        div().child(self).children(bar).into_any_element()
    }
}

/// The list, and behind it what closes it on a click elsewhere.
pub(crate) fn list(shell: &Shell, window: &mut Window, cx: &mut Context<Shell>) -> Vec<AnyElement> {
    let open = shell.downloads_open();
    let part = coming_or_going("downloads-part", open, window, cx);
    if !open && part <= 0. {
        return Vec::new();
    }
    let model = shell.model().read(cx);
    let jobs: Arc<[JobView]> = model.downloads().cloned().collect();
    let finished = jobs.iter().any(|j| !matches!(j.state, JobState::Active));
    let backups: Vec<BackupJob> = model.backup_jobs().to_vec();
    let puts = model.world_puts().to_vec();
    let backups = backups
        .iter()
        .filter(|job| matches!(job.state, JobState::Active));
    let mut entries: Vec<(SharedString, AnyElement)> = backups
        .map(|job| {
            let key = format!("backup-{}", job.id);
            (key.into(), backup_entry(shell, job, cx))
        })
        .collect();
    entries.extend(puts.iter().map(|put| {
        let key = format!("world-{}", put.id);
        (key.into(), world_entry(shell, put, cx))
    }));
    entries.extend(jobs.iter().map(|job| {
        let key = format!("job-{}", job.id);
        (key.into(), entry(shell, job, window, cx))
    }));
    // A line that comes into the open list fades in.
    let keys = entries.iter().map(|(key, _)| key.clone());
    let came = newcomers("download-came", "downloads", keys, window, cx);
    let entries: Vec<_> = entries
        .into_iter()
        .map(|(key, entry)| {
            let part = came.get(&key).copied().unwrap_or(1.);
            div().flex_none().risen(part, Pixels::ZERO).child(entry)
        })
        .collect();
    // Tab brings what it reaches into view: the list itself has no bar.
    let scroll = window
        .use_keyed_state("download-scroll", cx, |_, _| ScrollHandle::new())
        .read(cx)
        .clone();
    // A list that scrolls cuts at its edges, and the mark of the focus reaches
    // past a row: the list gets that much room and gives it back.
    let spill = size::FOCUS_LINE + size::FOCUS_GAP;

    let behind = cx.listener(
        |shell: &mut Shell, _: &gpui_kit::MouseDownEvent, window, cx| {
            shell.close_downloads(window, cx);
        },
    );
    let backdrop = div()
        .absolute()
        .top(size::TITLE_BAR)
        .left_0()
        .right_0()
        .bottom_0()
        .occlude()
        .on_mouse_down(MouseButton::Left, behind)
        .into_any_element();

    let clear = shell.model().clone();
    let panel = div()
        .id("download-list")
        .test_support()
        .role(Role::Dialog)
        .aria_label("받는 파일 목록")
        .when(open, |this| {
            this.track_focus(&shell.downloads_focus()).tab_group()
        })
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
        // It is held by its lower edge, which is what comes up.
        .when(part < 1., |this| {
            this.bottom(size::DOWNLOADS_BOTTOM - size::OPENING * (1. - part))
                .opacity(part)
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .mb(size::DOWNLOADS_TITLE_BELOW)
                .child(div().text(text::HEADING).child("다운로드"))
                .when(finished, |this| {
                    this.child(
                        ui_button("clear-downloads", "끝난 항목 지우기", BtnStyle::Secondary)
                            .small()
                            .on_raised()
                            .on_click(move |_, _, cx| {
                                clear.update(cx, |model, cx| model.clear_finished_jobs(cx));
                            }),
                    )
                }),
        )
        .child(
            Scrollbar::bind_scroll_parent(div(), Rc::new(scroll.clone()), ScrollbarAxis::Vertical)
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("download-entries")
                        .test_support()
                        .flex()
                        .flex_col()
                        .max_h(size::DOWNLOADS_MAX)
                        .px(spill)
                        .mx(-spill)
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .when(entries.is_empty(), |this| {
                            this.child(
                                div()
                                    .py(size::DOWNLOAD_PAD)
                                    .opacity(tokens::POPUP_CAPTION_OPACITY)
                                    .child(line("no-downloads", "받는 파일이 없습니다")),
                            )
                        })
                        .children(entries),
                ),
        );
    let panel = usable("downloads", open, panel, window, cx).into_any_element();
    // What it was over can be pressed as soon as it goes.
    if open {
        vec![backdrop, panel]
    } else {
        vec![panel]
    }
}
