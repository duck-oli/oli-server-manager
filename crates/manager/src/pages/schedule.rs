//! The schedules of a server: list, switching on and off, running now and
//! stopping, opening a row to inspect its steps, adding an empty schedule, and
//! deleting.

use std::{
    collections::HashSet,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    Anchor, AnyElement, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div,
};
use mcsm_core::{
    plans::{AUTO_BACKUP, LastRun, Power, RunResult, Schedule, Step, TimeOfDay, When},
    schedule::{Clock as _, Local, Running, WindowsClock},
};
use mcsm_ui::{
    BtnStyle, Dot, IconName, button, card, dialog, icon, icon_button, popover, status_dot, switch,
    tokens::{StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use crate::{
    app::{AppModel, Page},
    backend::Template,
    messages::explain_run_failure,
    pages::object,
    shell::line,
};

pub const TITLE: &str = "예약";

/// How often the wait countdown ticks while a schedule is waiting.
const TICK: Duration = Duration::from_secs(1);

const WEEKDAYS: [&str; 7] = ["월", "화", "수", "목", "금", "토", "일"];

pub struct SchedulePage {
    model: Entity<AppModel>,
    /// The server whose schedules are shown.
    server: Option<String>,
    /// Schedule ids whose step list is opened.
    expanded: HashSet<String>,
    /// Which schedule's menu popover is open.
    open_menu: Option<String>,
    /// Sequence number of the last newly added schedule we auto-expanded.
    seen_added: u64,
    scroll: ScrollHandle,
    _tick: Task<()>,
}

impl SchedulePage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, _, cx| page.sync(cx))
            .detach();
        let tick = cx.spawn(async move |page, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let keep = page.update(cx, |page, cx| {
                    let model = page.model.read(cx);
                    let waiting = model.page() == Page::Schedule
                        && page
                            .server
                            .as_deref()
                            .is_some_and(|id| model.has_waiting_schedule(id));
                    if waiting {
                        cx.notify();
                    }
                });
                if keep.is_err() {
                    break;
                }
            }
        });
        let mut page = SchedulePage {
            model,
            server: None,
            expanded: HashSet::new(),
            open_menu: None,
            seen_added: 0,
            scroll: ScrollHandle::new(),
            _tick: tick,
        };
        page.sync(cx);
        page
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let id = model
            .selected()
            .filter(|item| item.view().is_some())
            .map(|item| item.id.clone());
        if id != self.server {
            self.server = id.clone();
            self.expanded.clear();
            self.open_menu = None;
        }
        if let Some((seq, server, sched_id)) = model.added_schedule()
            && seq != self.seen_added
            && self.server.as_deref() == Some(server)
        {
            self.seen_added = seq;
            self.expanded.insert(sched_id.to_string());
        }
        cx.notify();
    }

    /// Click handler for [예약 추가] on both the empty page and the list header.
    /// Part B inserts the templates dialog here.
    fn add_schedule(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        self.model.update(cx, |model, cx| {
            model.add_schedule(&server, Template::Empty, cx)
        });
    }

    fn toggle_expand(&mut self, schedule_id: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(schedule_id) {
            self.expanded.insert(schedule_id.to_string());
        }
        cx.notify();
    }

    fn toggle_on(&mut self, schedule: &Schedule, on: bool, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let mut updated = schedule.clone();
        updated.on = on;
        self.model
            .update(cx, |model, cx| model.save_schedule(&server, updated, cx));
    }

    fn toggle_only_running(
        &mut self,
        schedule: &Schedule,
        only_running: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let mut updated = schedule.clone();
        updated.only_running = only_running;
        self.model
            .update(cx, |model, cx| model.save_schedule(&server, updated, cx));
    }

    fn run_now(&mut self, schedule_id: &str, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        self.model
            .update(cx, |model, cx| model.run_schedule(&server, schedule_id, cx));
    }

    fn stop_run(&mut self, schedule_id: &str, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        self.model.update(cx, |model, cx| {
            model.stop_schedule(&server, schedule_id, cx)
        });
    }

    fn confirm_delete(
        &mut self,
        schedule_id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        self.open_menu = None;
        cx.notify();
        let model = self.model.clone();
        let title = format!("'{name}'{} 지울까요?", object(&name));
        dialog(title)
            .action("지우기", BtnStyle::Danger, move |_, cx| {
                model.update(cx, |model, cx| {
                    model.delete_schedule(&server, &schedule_id, cx);
                });
                true
            })
            .open(window, cx);
    }

    fn schedule_card(
        &self,
        schedule: &Schedule,
        next_at: Option<SystemTime>,
        running: Option<&Running>,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.expanded.contains(&schedule.id);
        let is_auto = schedule.id == AUTO_BACKUP;
        let sched_id = schedule.id.clone();
        let name = schedule.name.clone();

        let toggle_id = SharedString::from(format!("schedule-toggle-{sched_id}"));
        let toggle = icon_button(
            toggle_id,
            if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
            &format!("{name}, 단계 보기"),
        )
        .small()
        .expanded(open)
        .on_click(cx.listener({
            let sched_id = sched_id.clone();
            move |page, _, _, cx| page.toggle_expand(&sched_id, cx)
        }));

        let status_item: Option<AnyElement> = if let Some(run) = running {
            let text = format_running(schedule, run, now);
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(size::SCHEDULE_RUN_GAP)
                    .text_color(color::WAIT)
                    .tabular()
                    .child(status_dot(Dot::Wait))
                    .child(line(
                        SharedString::from(format!("schedule-running-{sched_id}")),
                        text,
                    ))
                    .into_any_element(),
            )
        } else if schedule.on {
            next_at.map(|at| {
                let text = format!("다음 {}", format_relative_time(at, now));
                line(
                    SharedString::from(format!("schedule-next-{sched_id}")),
                    text,
                )
                .into_any_element()
            })
        } else {
            None
        };

        let last_item = schedule.last.as_ref().map(|last| {
            let failed = matches!(last.result, RunResult::Failed { .. });
            div()
                .text_color(if failed { color::FAIL } else { color::DIM })
                .child(line(
                    SharedString::from(format!("schedule-last-{sched_id}")),
                    format_last(last, now),
                ))
        });

        let meta = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(size::SCHEDULE_META_GAP)
            .text(text::CAPTION)
            .text_color(color::DIM)
            .child(div().text_color(color::TEXT).child(line(
                SharedString::from(format!("schedule-when-{sched_id}")),
                format_when(&schedule.when),
            )))
            .children(status_item)
            .children(last_item);

        let info = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(div().text(text::HEADING).truncate().child(name.clone()))
            .child(meta);

        let page_for_on = cx.entity().downgrade();
        let on_switch = switch(
            SharedString::from(format!("schedule-on-{sched_id}")),
            name.clone(),
            schedule.on,
        )
        .disabled(!schedule.on && schedule.steps.is_empty())
        .on_change({
            let schedule = schedule.clone();
            move |on, _, cx| {
                let _ = page_for_on.update(cx, |page, cx| page.toggle_on(&schedule, on, cx));
            }
        });

        let run_or_stop: AnyElement = if running.is_some() {
            button(
                SharedString::from(format!("schedule-stop-{sched_id}")),
                "멈추기",
                BtnStyle::Secondary,
            )
            .small()
            .name(format!("{name}, 멈추기"))
            .on_click(cx.listener({
                let sched_id = sched_id.clone();
                move |page, _, _, cx| page.stop_run(&sched_id, cx)
            }))
            .into_any_element()
        } else {
            icon_button(
                SharedString::from(format!("schedule-run-{sched_id}")),
                IconName::Play,
                &format!("{name}, 바로 실행"),
            )
            .small()
            .disabled(schedule.steps.is_empty())
            .on_click(cx.listener({
                let sched_id = sched_id.clone();
                move |page, _, _, cx| page.run_now(&sched_id, cx)
            }))
            .into_any_element()
        };

        let menu_open = self.open_menu.as_deref() == Some(&sched_id);
        let page_entity = cx.entity().downgrade();
        let menu_trigger = icon_button(
            SharedString::from(format!("schedule-menu-{sched_id}")),
            IconName::Ellipsis,
            &format!("{name}, 메뉴"),
        )
        .small();
        let delete_id = sched_id.clone();
        let delete_name = name.clone();
        let menu = popover(
            SharedString::from(format!("schedule-menu-pop-{sched_id}")),
            menu_trigger,
            move |_, _| {
                let page_for_delete = page_entity.clone();
                let sched_id = delete_id.clone();
                let name = delete_name.clone();
                div().flex().flex_col().child(
                    button(
                        SharedString::from(format!("schedule-delete-{sched_id}")),
                        "지우기",
                        BtnStyle::Danger,
                    )
                    .icon(IconName::Trash)
                    .name(format!("{name}, 지우기"))
                    .on_click(move |_, window, cx| {
                        let _ = page_for_delete.update(cx, |page, cx| {
                            page.confirm_delete(sched_id.clone(), name.clone(), window, cx);
                        });
                    }),
                )
            },
        )
        .anchor(Anchor::TopRight)
        .width(size::SCHEDULE_MENU)
        .open(menu_open)
        .on_open_change({
            let page_for_menu = cx.entity().downgrade();
            let sched_id = sched_id.clone();
            move |opened, _, cx| {
                let _ = page_for_menu.update(cx, |page, cx| {
                    if opened {
                        page.open_menu = Some(sched_id.clone());
                    } else if page.open_menu.as_deref() == Some(&sched_id) {
                        page.open_menu = None;
                    }
                    cx.notify();
                });
            }
        });

        let header = div()
            .min_h(size::SCHEDULE_ROW)
            .px(size::SCHEDULE_PAD_X)
            .flex()
            .items_center()
            .gap(size::SCHEDULE_ROW_GAP)
            .child(toggle)
            .child(info)
            .child(on_switch)
            .child(run_or_stop)
            .child(menu);

        let body = open.then(|| {
            let steps = (!schedule.steps.is_empty()).then(|| {
                div().flex().flex_col().gap(size::STEP_GAP).children(
                    schedule
                        .steps
                        .iter()
                        .enumerate()
                        .map(|(ix, step)| step_row(&sched_id, ix, step)),
                )
            });
            let only_running = (!is_auto).then(|| {
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(size::SCHEDULE_ONLY_GAP)
                    .child(
                        switch(
                            SharedString::from(format!("schedule-only-running-{sched_id}")),
                            format!("{name}, 켜져 있을 때만"),
                            schedule.only_running,
                        )
                        .on_change({
                            let page_for_only = cx.entity().downgrade();
                            let schedule = schedule.clone();
                            move |on, _, cx| {
                                let _ = page_for_only.update(cx, |page, cx| {
                                    page.toggle_only_running(&schedule, on, cx);
                                });
                            }
                        }),
                    )
                    .child(
                        div()
                            .text(text::CAPTION)
                            .text_color(color::DIM)
                            .child("켜져 있을 때만"),
                    )
            });
            div()
                .px(size::SCHEDULE_PAD_X)
                .pb(size::SCHEDULE_PAD_X)
                .flex()
                .flex_col()
                .gap(size::SCHEDULE_MORE_ABOVE)
                .children(steps)
                .children(only_running)
        });

        card().flex_none().child(header).children(body)
    }
}

fn step_row(schedule_id: &str, ix: usize, step: &Step) -> Div {
    let (step_icon, icon_color, kind_label, value, mono) = match step {
        Step::Say { text } => (
            IconName::MessageSquare,
            color::TEXT,
            "메시지",
            Some(text.clone()),
            false,
        ),
        Step::Command { text } => (
            IconName::Terminal,
            color::TEXT,
            "명령어",
            Some(text.clone()),
            true,
        ),
        Step::Wait { seconds } => (
            IconName::Clock,
            color::WAIT,
            "기다리기",
            Some(format_wait(*seconds)),
            false,
        ),
        Step::Power { action } => (
            IconName::Power,
            color::RUN,
            "전원",
            Some(power_label(*action).to_string()),
            false,
        ),
        Step::Backup => (IconName::Archive, color::TEXT, "자동 백업", None, false),
    };

    let icon_box = div()
        .size(size::STEP_ICON)
        .flex_none()
        .rounded(radius::CHIP)
        .bg(color::RAISED)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(step_icon, size::ICON, icon_color));

    let value_pill = value.map(|val| {
        let style = if mono { text::CONSOLE } else { text::BODY };
        div()
            .min_w_0()
            .h(size::STEP_VALUE_HEIGHT)
            .px(size::STEP_VALUE_PAD_X)
            .rounded(radius::TINY)
            .bg(color::OVER)
            .flex()
            .items_center()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text(style)
                    .text_color(color::TEXT)
                    .child(line(
                        SharedString::from(format!("step-val-{schedule_id}-{ix}")),
                        val,
                    )),
            )
    });

    div()
        .min_h(size::STEP_ROW)
        .px(size::STEP_PAD_X)
        .rounded(radius::CONTROL)
        .bg(color::RAIL)
        .flex()
        .items_center()
        .gap(size::SCHEDULE_ROW_GAP)
        .child(icon_box)
        .child(div().flex_none().text(text::LABEL).child(line(
            SharedString::from(format!("step-kind-{schedule_id}-{ix}")),
            kind_label,
        )))
        .children(value_pill)
}

impl Render for SchedulePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(server) = self.server.clone() else {
            return div().into_any_element();
        };
        let model = self.model.read(cx);
        if let Some(notice) = model.schedules_error(&server).cloned() {
            return card()
                .p(size::DIALOG_PAD)
                .flex()
                .flex_col()
                .gap(size::DIALOG_GAP)
                .child(line("schedule-error-what", notice.what))
                .child(
                    div()
                        .text_color(color::DIM)
                        .child(line("schedule-error-fix", notice.fix)),
                )
                .into_any_element();
        }
        let Some(schedules) = model.schedules_of(&server).map(|list| list.to_vec()) else {
            return div().into_any_element();
        };

        if schedules.is_empty() {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(size::DIALOG_PAD)
                .child(
                    div()
                        .text(text::SERVER_NAME)
                        .child(line("schedule-empty", "예약이 없습니다")),
                )
                .child(
                    button("add-schedule", "예약 추가", BtnStyle::Primary)
                        .icon(IconName::Plus)
                        .on_click(cx.listener(|page, _, _, cx| page.add_schedule(cx))),
                )
                .into_any_element();
        }

        let now = SystemTime::now();
        let rows: Vec<_> = schedules
            .iter()
            .map(|schedule| {
                let next_at = model.schedule_next_of(&server, &schedule.id);
                let running = model.running_schedule(&server, &schedule.id).cloned();
                (schedule, next_at, running)
            })
            .collect();
        let cards: Vec<Div> = rows
            .into_iter()
            .map(|(schedule, next_at, running)| {
                self.schedule_card(schedule, next_at, running.as_ref(), now, cx)
            })
            .collect();

        let top = div()
            .flex()
            .flex_none()
            .justify_end()
            .mb(size::FILE_BAR_BELOW)
            .child(
                button("add-schedule", "예약 추가", BtnStyle::Primary)
                    .icon(IconName::Plus)
                    .on_click(cx.listener(|page, _, _, cx| page.add_schedule(cx))),
            );

        let list = div()
            .id("schedule-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap(size::SCHEDULE_GAP)
            .children(cards);

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(top)
            .child(
                with_scrollbar(list, "schedule-bar", &self.scroll, Pixels::ZERO)
                    .flex_1()
                    .min_h_0(),
            )
            .into_any_element()
    }
}

fn power_label(action: Power) -> &'static str {
    match action {
        Power::Start => "켜기",
        Power::Stop => "끄기",
        Power::Restart => "다시 시작",
    }
}

fn format_when(when: &When) -> String {
    match *when {
        When::Every { minutes } if minutes < 60 => format!("{minutes}분마다"),
        When::Every { minutes } => format!("{}시간마다", minutes / 60),
        When::Daily { at } => format!("매일 {}", format_clock(at)),
        When::Weekly { days, at } => {
            let names: Vec<&str> = WEEKDAYS
                .iter()
                .enumerate()
                .filter_map(|(ix, day)| (days.0 & (1 << ix) != 0).then_some(*day))
                .collect();
            format!("매주 {} {}", names.join(", "), format_clock(at))
        }
        When::Monthly { day, at } => format!("매월 {day}일 {}", format_clock(at)),
    }
}

fn format_clock(at: TimeOfDay) -> String {
    format!("{:02}:{:02}", at.hour, at.minute)
}

fn format_wait(seconds: u32) -> String {
    if seconds < 60 {
        format!("{seconds}초")
    } else if seconds.is_multiple_of(3600) {
        format!("{}시간", seconds / 3600)
    } else if seconds < 3600 && seconds.is_multiple_of(60) {
        format!("{}분", seconds / 60)
    } else if seconds >= 3600 {
        let h = seconds / 3600;
        let m = (seconds % 3600) / 60;
        let s = seconds % 60;
        if s == 0 {
            format!("{h}시간 {m}분")
        } else {
            format!("{h}시간 {m}분 {s}초")
        }
    } else {
        format!("{}분 {}초", seconds / 60, seconds % 60)
    }
}

fn format_running(schedule: &Schedule, run: &Running, now: SystemTime) -> String {
    match schedule.steps.get(run.step) {
        Some(Step::Wait { .. }) => match run.until {
            Some(until) => {
                let left = until.duration_since(now).unwrap_or_default().as_secs();
                if left >= 3600 {
                    format!(
                        "기다리는 중 {}:{:02}:{:02}",
                        left / 3600,
                        (left % 3600) / 60,
                        left % 60
                    )
                } else {
                    format!("기다리는 중 {}:{:02}", left / 60, left % 60)
                }
            }
            None => "기다리는 중".to_string(),
        },
        Some(Step::Power {
            action: Power::Start,
        }) => "켜는 중".to_string(),
        Some(Step::Power {
            action: Power::Stop,
        }) => "끄는 중".to_string(),
        Some(Step::Power {
            action: Power::Restart,
        }) => "다시 시작하는 중".to_string(),
        Some(Step::Backup) => "백업하는 중".to_string(),
        Some(Step::Say { .. }) => "메시지 보내는 중".to_string(),
        Some(Step::Command { .. }) => "명령어 보내는 중".to_string(),
        None => "실행 중".to_string(),
    }
}

fn format_last(last: &LastRun, now: SystemTime) -> String {
    let when = format_relative_time(last.at, now);
    match &last.result {
        RunResult::Done => format!("{when} 완료"),
        RunResult::SkippedOff => format!("{when} 건너뜀, 서버가 꺼져 있음"),
        RunResult::SkippedNobody => format!("{when} 건너뜀, 접속한 사람 없음"),
        RunResult::Missed => format!("{when} 늦어서 하지 않음"),
        RunResult::Stopped => format!("{when} 멈춤"),
        RunResult::Failed { kind, .. } => {
            format!("{when} 실패, {}", explain_run_failure(kind))
        }
    }
}

fn format_relative_time(at: SystemTime, now: SystemTime) -> String {
    let at = WindowsClock.local(at);
    let now = WindowsClock.local(now);
    let diff = day_number(&at) - day_number(&now);
    let clock = format!("{:02}:{:02}", at.hour, at.minute);
    match diff {
        0 => format!("오늘 {clock}"),
        1 => format!("내일 {clock}"),
        -1 => format!("어제 {clock}"),
        -6..=-2 | 2..=6 => format!("{}요일 {clock}", WEEKDAYS[usize::from(at.weekday) % 7]),
        _ if at.year == now.year => format!("{}월 {}일 {clock}", at.month, at.day),
        _ => format!("{}년 {}월 {}일 {clock}", at.year, at.month, at.day),
    }
}

/// Days since 1970-01-01 for a local calendar date.
fn day_number(local: &Local) -> i64 {
    let month = i64::from(local.month);
    let year = i64::from(local.year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + i64::from(local.day) - 1;
    let of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + of_year;
    era * 146_097 + of_era - 719_468
}

#[cfg(test)]
mod tests {
    use mcsm_core::plans::Days;

    use super::*;

    #[test]
    fn when_and_wait_are_formatted_as_in_the_mockup() {
        assert_eq!(format_when(&When::Every { minutes: 15 }), "15분마다");
        assert_eq!(format_when(&When::Every { minutes: 180 }), "3시간마다");
        assert_eq!(
            format_when(&When::Daily {
                at: TimeOfDay { hour: 6, minute: 0 }
            }),
            "매일 06:00"
        );
        assert_eq!(
            format_when(&When::Weekly {
                days: Days((1 << 4) | (1 << 5)),
                at: TimeOfDay {
                    hour: 19,
                    minute: 0
                }
            }),
            "매주 금, 토 19:00"
        );
        assert_eq!(
            format_when(&When::Monthly {
                day: 1,
                at: TimeOfDay { hour: 4, minute: 0 }
            }),
            "매월 1일 04:00"
        );
        assert_eq!(format_wait(5), "5초");
        assert_eq!(format_wait(60), "1분");
        assert_eq!(format_wait(300), "5분");
        assert_eq!(format_wait(3600), "1시간");
        assert_eq!(format_wait(90), "1분 30초");
    }
}
