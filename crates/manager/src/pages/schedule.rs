//! The schedules of a server: listing, templates dialog, inline name and step
//! editing, time dialog, adding/removing/reordering steps (drag and keyboard),
//! switching on and off, running now and stopping, and deleting.

use std::{
    collections::HashSet,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Context, Div, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render, Role,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    TestSupportExt as _, Toggled, Window, base::Button, component::input::InputEvent, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    plans::{AUTO_BACKUP, Days, LastRun, Power, RunResult, Schedule, Step, TimeOfDay, When},
    schedule::{Clock as _, Local, Running, WindowsClock},
};
use mcsm_ui::{
    BtnStyle, Dot, IconName, InputState, Surface, button, card, dialog, focus_mark, icon,
    icon_button, keyed_focus, number_input, popover, radio_rows, segmented, status_dot, switch,
    text_input, tip,
    tokens::{StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use crate::{
    app::{
        AppModel, Page,
        schedule::{ScheduleDemo, SchedulePatch},
    },
    backend::Template,
    messages::explain_run_failure,
    pages::object,
    shell::line,
};

pub const TITLE: &str = "예약";

/// How often the wait countdown ticks while a schedule is waiting.
const TICK: Duration = Duration::from_secs(1);

const WEEKDAYS: [&str; 7] = ["월", "화", "수", "목", "금", "토", "일"];
const INTERVALS: [u32; 6] = [15, 30, 60, 180, 360, 720];
const INTERVAL_LABELS: [&str; 6] = ["15분", "30분", "1시간", "3시간", "6시간", "12시간"];
const WAIT_PRESETS: [(u32, &str); 8] = [
    (5, "5초"),
    (10, "10초"),
    (30, "30초"),
    (60, "1분"),
    (120, "2분"),
    (300, "5분"),
    (600, "10분"),
    (900, "15분"),
];
const MAX_WAIT_SECONDS: u32 = 2 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
enum OpenPopover {
    RowMenu(String),
    AddStep(String),
    StepValue(String, usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EditTarget {
    Name {
        schedule_id: String,
        original: String,
    },
    StepText {
        schedule_id: String,
        index: usize,
        is_command: bool,
        original: String,
    },
    NewStepText {
        schedule_id: String,
        is_command: bool,
    },
    CustomWait {
        schedule_id: String,
        index: usize,
        original: u32,
    },
}

struct InlineEdit {
    target: EditTarget,
    input: Entity<InputState>,
    error: Option<&'static str>,
    _heard: Subscription,
}

#[derive(Clone)]
struct DragStep {
    schedule_id: String,
    index: usize,
    label: SharedString,
}

struct DragPreview(SharedString);

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(size::STEP_PAD_X)
            .py(size::FIELD_ERROR_GAP)
            .rounded(radius::CONTROL)
            .bg(color::RAISED)
            .text(text::LABEL)
            .text_color(color::TEXT)
            .child(self.0.clone())
    }
}

struct WhenDialog {
    kind: usize,
    interval: usize,
    days: u8,
    day_input: Entity<InputState>,
    time_input: Entity<InputState>,
    days_error: Option<&'static str>,
    day_error: Option<&'static str>,
    time_error: Option<&'static str>,
}

impl WhenDialog {
    fn new(when: When, window: &mut Window, cx: &mut App) -> Self {
        let (kind, interval, days, day, at) = match when {
            When::Every { minutes } => (
                0,
                INTERVALS.iter().position(|m| *m == minutes).unwrap_or(3),
                0,
                1,
                TimeOfDay { hour: 6, minute: 0 },
            ),
            When::Daily { at } => (1, 3, 0, 1, at),
            When::Weekly { days, at } => (2, 3, days.0, 1, at),
            When::Monthly { day, at } => (3, 3, 0, day, at),
        };
        let day_input = cx.new(|cx| InputState::new(window, cx).default_value(day.to_string()));
        let time_input = cx.new(|cx| InputState::new(window, cx).default_value(format_clock(at)));
        WhenDialog {
            kind,
            interval,
            days,
            day_input,
            time_input,
            days_error: None,
            day_error: None,
            time_error: None,
        }
    }

    fn validate(&mut self, cx: &App) -> Option<When> {
        self.days_error = None;
        self.day_error = None;
        self.time_error = None;
        if self.kind == 0 {
            let minutes = INTERVALS.get(self.interval).copied().unwrap_or(180);
            return Some(When::Every { minutes });
        }
        let at = parse_clock(self.time_input.read(cx).value().trim());
        if at.is_none() {
            self.time_error = Some("0:00부터 23:59 사이로 정하세요.");
        }
        match self.kind {
            1 => at.map(|at| When::Daily { at }),
            2 => {
                if self.days == 0 {
                    self.days_error = Some("요일을 하나 이상 고르세요.");
                    return None;
                }
                at.map(|at| When::Weekly {
                    days: Days(self.days),
                    at,
                })
            }
            _ => {
                let day = self
                    .day_input
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<u8>()
                    .ok()
                    .filter(|d| (1..=31).contains(d));
                if day.is_none() {
                    self.day_error = Some("1일부터 31일 사이로 고르세요.");
                    return None;
                }
                Some(When::Monthly { day: day?, at: at? })
            }
        }
    }
}

pub struct SchedulePage {
    model: Entity<AppModel>,
    /// The server whose schedules are shown.
    server: Option<String>,
    /// Schedule ids whose step list is opened.
    expanded: HashSet<String>,
    /// Which popover is currently open on the page.
    open_popover: Option<OpenPopover>,
    /// Active inline editor, if any.
    edit: Option<InlineEdit>,
    /// Step row to move focus to on the next frame (after Alt+Up / Alt+Down).
    focus_step: Option<(String, usize)>,
    /// Sequence number of the last newly added schedule we auto-expanded.
    seen_added: u64,
    /// Whether the initial `--demo schedule-*` state has been applied.
    demo_applied: bool,
    scroll: ScrollHandle,
    _tick: Task<()>,
}

impl SchedulePage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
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
            open_popover: None,
            edit: None,
            focus_step: None,
            seen_added: 0,
            demo_applied: false,
            scroll: ScrollHandle::new(),
            _tick: tick,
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
            self.server = id.clone();
            self.expanded.clear();
            self.open_popover = None;
            self.edit = None;
            self.focus_step = None;
        }
        if let Some((seq, server, sched_id)) = model.added_schedule()
            && seq != self.seen_added
            && self.server.as_deref() == Some(server)
        {
            self.seen_added = seq;
            self.expanded.insert(sched_id.to_string());
        }
        if !self.demo_applied
            && let Some(demo) = model.schedule_demo()
            && let Some(server) = self.server.as_deref()
            && let Some(first) = model.schedules_of(server).and_then(|s| s.first()).cloned()
        {
            self.demo_applied = true;
            self.expanded.insert(first.id.clone());
            match demo {
                ScheduleDemo::Open => {}
                ScheduleDemo::Menu => {
                    self.open_popover = Some(OpenPopover::AddStep(first.id));
                }
                ScheduleDemo::Add => {
                    cx.defer_in(window, |page, window, cx| {
                        page.open_add_dialog(window, cx);
                    });
                }
                ScheduleDemo::When => {
                    cx.defer_in(window, move |page, window, cx| {
                        page.open_when_dialog(&first, window, cx);
                    });
                }
            }
        }
        cx.notify();
    }

    /// Opens the templates dialog (`#add`).
    fn add_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_add_dialog(window, cx);
    }

    fn open_add_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        self.open_popover = None;
        self.edit = None;
        let choice: Entity<usize> = cx.new(|_| 0usize);
        let model = self.model.clone();
        let body_choice = choice.clone();
        dialog("예약 추가")
            .body(move |_, cx| {
                let selected = *body_choice.read(cx);
                let choice = body_choice.clone();
                radio_rows(
                    "add-template",
                    &[("매일 다시 시작", ""), ("처음부터 만들기", "")],
                    selected,
                )
                .name("예약 틀")
                .on_select(move |ix, window, cx| {
                    choice.update(cx, |slot, cx| {
                        *slot = ix;
                        cx.notify();
                    });
                    window.refresh();
                })
            })
            .action("만들기", BtnStyle::Primary, move |_, cx| {
                let template = match *choice.read(cx) {
                    0 => Template::DailyRestart,
                    _ => Template::Empty,
                };
                model.update(cx, |model, cx| model.add_schedule(&server, template, cx));
                true
            })
            .open(window, cx);
    }

    fn open_when_dialog(
        &mut self,
        schedule: &Schedule,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        self.open_popover = None;
        self.edit = None;
        let sched_id = schedule.id.clone();
        let state = cx.new(|cx| WhenDialog::new(schedule.when, window, cx));
        let model = self.model.clone();
        let body_state = state.clone();
        dialog("언제")
            .wide()
            .body(move |window, cx| render_when_body(&body_state, window, cx))
            .action("저장", BtnStyle::Primary, move |window, cx| {
                let valid = state.update(cx, |state, cx| {
                    let result = state.validate(cx);
                    cx.notify();
                    result
                });
                let Some(when) = valid else {
                    window.refresh();
                    return false;
                };
                model.update(cx, |model, cx| {
                    model.patch_schedule(&server, &sched_id, SchedulePatch::SetWhen(when), cx);
                });
                true
            })
            .open(window, cx);
    }

    fn toggle_expand(&mut self, schedule_id: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(schedule_id) {
            self.expanded.insert(schedule_id.to_string());
        } else if self.edit.as_ref().is_some_and(|e| e.is_of(schedule_id)) {
            self.edit = None;
        }
        cx.notify();
    }

    fn patch(&mut self, schedule_id: &str, patch: SchedulePatch, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        self.model.update(cx, |model, cx| {
            model.patch_schedule(&server, schedule_id, patch, cx);
        });
    }

    fn start_edit(
        &mut self,
        target: EditTarget,
        initial: String,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_popover = None;
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(initial)
                .placeholder(placeholder)
        });
        let heard = cx.subscribe_in(&input, window, |page, _, event, window, cx| match event {
            InputEvent::PressEnter { .. } => page.commit_edit(true, window, cx),
            InputEvent::Blur => page.commit_edit(false, window, cx),
            InputEvent::Change => {
                if let Some(edit) = &mut page.edit
                    && edit.error.is_some()
                {
                    edit.error = None;
                    cx.notify();
                }
            }
            InputEvent::Focus => cx.notify(),
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.edit = Some(InlineEdit {
            target,
            input,
            error: None,
            _heard: heard,
        });
        cx.notify();
    }

    fn cancel_edit(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.edit = None;
        cx.notify();
    }

    fn commit_edit(&mut self, on_enter: bool, _: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.edit else {
            return;
        };
        let raw = edit.input.read(cx).value().trim().to_string();
        match &edit.target {
            EditTarget::CustomWait {
                schedule_id,
                index,
                original,
            } => match parse_wait(&raw) {
                Some(seconds) => {
                    let (schedule_id, index, original) = (schedule_id.clone(), *index, *original);
                    self.edit = None;
                    if seconds != original {
                        self.patch(
                            &schedule_id,
                            SchedulePatch::SetStep {
                                index,
                                step: Step::Wait { seconds },
                            },
                            cx,
                        );
                    }
                    cx.notify();
                }
                None => {
                    if on_enter {
                        if let Some(edit) = &mut self.edit {
                            edit.error = Some("1초에서 2시간 사이로 정하세요.");
                        }
                    } else {
                        self.edit = None;
                    }
                    cx.notify();
                }
            },
            EditTarget::NewStepText {
                schedule_id,
                is_command,
            } => {
                let (schedule_id, is_command) = (schedule_id.clone(), *is_command);
                self.edit = None;
                if !raw.is_empty() {
                    let step = if is_command {
                        Step::Command { text: raw }
                    } else {
                        Step::Say { text: raw }
                    };
                    self.patch(&schedule_id, SchedulePatch::AddStep(step), cx);
                }
                cx.notify();
            }
            EditTarget::Name {
                schedule_id,
                original,
            } => {
                let (schedule_id, original) = (schedule_id.clone(), original.clone());
                self.edit = None;
                if raw != original {
                    self.patch(&schedule_id, SchedulePatch::SetName(raw), cx);
                }
                cx.notify();
            }
            EditTarget::StepText {
                schedule_id,
                index,
                is_command,
                original,
            } => {
                let (schedule_id, index, is_command, original) =
                    (schedule_id.clone(), *index, *is_command, original.clone());
                self.edit = None;
                if raw != original {
                    let step = if is_command {
                        Step::Command { text: raw }
                    } else {
                        Step::Say { text: raw }
                    };
                    self.patch(&schedule_id, SchedulePatch::SetStep { index, step }, cx);
                }
                cx.notify();
            }
        }
    }

    fn move_step(
        &mut self,
        schedule_id: &str,
        from: usize,
        to: usize,
        keep_focus: bool,
        cx: &mut Context<Self>,
    ) {
        if from == to {
            return;
        }
        self.open_popover = None;
        self.edit = None;
        if keep_focus {
            self.focus_step = Some((schedule_id.to_string(), to));
        }
        self.patch(schedule_id, SchedulePatch::MoveStep { from, to }, cx);
    }

    fn remove_step(&mut self, schedule_id: &str, index: usize, cx: &mut Context<Self>) {
        self.open_popover = None;
        self.edit = None;
        self.patch(schedule_id, SchedulePatch::RemoveStep(index), cx);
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
        self.open_popover = None;
        self.edit = None;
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
        &mut self,
        schedule: &Schedule,
        next_at: Option<SystemTime>,
        running: Option<&Running>,
        now: SystemTime,
        window: &mut Window,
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

        let when_text = format_when(&schedule.when);
        let when_id = SharedString::from(format!("schedule-when-{sched_id}"));
        let when_focus = keyed_focus(&when_id.clone().into(), window, cx);
        let when_button = Button::new(when_id)
            .track_focus(&when_focus)
            .accessibility_label(format!("{name}, {when_text}"))
            .relative()
            .rounded(radius::BADGE)
            .cursor_pointer()
            .text(text::CAPTION)
            .text_color(color::TEXT)
            .hover(|style| style.underline())
            .child(when_text)
            .children(focus_mark(&when_focus, radius::BADGE, window))
            .on_click(cx.listener({
                let schedule = schedule.clone();
                move |page, _, window, cx| page.open_when_dialog(&schedule, window, cx)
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
            .child(when_button)
            .children(status_item)
            .children(last_item);

        let editing_name = self.edit.as_ref().and_then(|edit| match &edit.target {
            EditTarget::Name { schedule_id, .. } if schedule_id == &sched_id => {
                Some(edit.input.clone())
            }
            _ => None,
        });
        let name_el: AnyElement = if let Some(input) = editing_name {
            div()
                .w_full()
                .on_key_down(cx.listener(|page, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                        cx.stop_propagation();
                        page.cancel_edit(window, cx);
                    }
                }))
                .child(text_input(
                    &input,
                    format!("{name}, 이름 입력"),
                    Surface::Card,
                ))
                .into_any_element()
        } else if open && !is_auto {
            let name_id = SharedString::from(format!("schedule-name-edit-{sched_id}"));
            let name_focus = keyed_focus(&name_id.clone().into(), window, cx);
            Button::new(name_id)
                .track_focus(&name_focus)
                .accessibility_label(format!("{name}, 이름 바꾸기"))
                .relative()
                .self_start()
                .max_w_full()
                .rounded(radius::BADGE)
                .cursor_pointer()
                .hover(|style| style.bg(color::RAIL))
                .child(div().text(text::HEADING).truncate().child(name.clone()))
                .children(focus_mark(&name_focus, radius::BADGE, window))
                .on_click(cx.listener({
                    let sched_id = sched_id.clone();
                    let name = name.clone();
                    move |page, _, window, cx| {
                        page.start_edit(
                            EditTarget::Name {
                                schedule_id: sched_id.clone(),
                                original: name.clone(),
                            },
                            name.clone(),
                            "예약 이름",
                            window,
                            cx,
                        );
                    }
                }))
                .into_any_element()
        } else {
            div()
                .text(text::HEADING)
                .truncate()
                .child(name.clone())
                .into_any_element()
        };

        let info = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(name_el)
            .child(meta);

        let page_for_on = cx.entity().downgrade();
        let on_switch = switch(
            SharedString::from(format!("schedule-on-{sched_id}")),
            name.clone(),
            schedule.on,
        )
        .disabled(!schedule.on && schedule.steps.is_empty())
        .on_change({
            let sched_id = sched_id.clone();
            move |on, _, cx| {
                let _ = page_for_on.update(cx, |page, cx| {
                    page.patch(&sched_id, SchedulePatch::SetOn(on), cx);
                });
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

        let menu_open = self.open_popover == Some(OpenPopover::RowMenu(sched_id.clone()));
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
            move |window, cx| {
                let page_for_delete = page_entity.clone();
                let sched_id = delete_id.clone();
                let name = delete_name.clone();
                let btn_id = SharedString::from(format!("schedule-delete-{sched_id}"));
                let focus = keyed_focus(&btn_id.clone().into(), window, cx);
                div().flex().flex_col().child(
                    Button::new(btn_id)
                        .track_focus(&focus)
                        .accessibility_label(format!("{name}, 지우기"))
                        .relative()
                        .w_full()
                        .h(size::CONTROL)
                        .px(size::STEP_PAD_X)
                        .gap(size::SCHEDULE_ONLY_GAP)
                        .justify_start()
                        .rounded(radius::TINY)
                        .cursor_pointer()
                        .text(text::BODY)
                        .text_color(color::FAIL)
                        .hover(|s| s.bg(color::FAIL_BG))
                        .child(icon(IconName::Trash, size::ICON, color::FAIL))
                        .child("지우기")
                        .children(focus_mark(&focus, radius::TINY, window))
                        .on_click(move |_, window, cx| {
                            let _ = page_for_delete.update(cx, |page, cx| {
                                page.confirm_delete(sched_id.clone(), name.clone(), window, cx);
                            });
                        }),
                )
            },
        )
        .menu()
        .anchor(Anchor::TopRight)
        .width(size::SCHEDULE_MENU)
        .open(menu_open)
        .on_open_change({
            let page_for_menu = cx.entity().downgrade();
            let sched_id = sched_id.clone();
            move |opened, _, cx| {
                let _ = page_for_menu.update(cx, |page, cx| {
                    let target = OpenPopover::RowMenu(sched_id.clone());
                    if opened {
                        page.open_popover = Some(target);
                    } else if page.open_popover.as_ref() == Some(&target) {
                        page.open_popover = None;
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

        let body = open.then(|| self.schedule_body(schedule, is_auto, window, cx));
        card().flex_none().child(header).children(body)
    }

    fn schedule_body(
        &mut self,
        schedule: &Schedule,
        is_auto: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let sched_id = schedule.id.clone();
        let name = schedule.name.clone();
        let count = schedule.steps.len();

        let mut step_rows: Vec<AnyElement> = schedule
            .steps
            .iter()
            .enumerate()
            .map(|(ix, step)| {
                self.step_row(schedule, ix, count, step, is_auto, window, cx)
                    .into_any_element()
            })
            .collect();

        // New draft message/command step waiting for its initial text.
        if let Some(draft) = self.edit.as_ref().and_then(|edit| match &edit.target {
            EditTarget::NewStepText {
                schedule_id,
                is_command,
            } if schedule_id == &sched_id => Some((*is_command, edit.input.clone())),
            _ => None,
        }) {
            step_rows.push(self.draft_step_row(&sched_id, &name, draft.0, draft.1, cx));
        }

        let steps = (!step_rows.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(size::STEP_GAP)
                .children(step_rows)
        });

        let footer = (!is_auto).then(|| {
            let add_open = self.open_popover == Some(OpenPopover::AddStep(sched_id.clone()));
            let add_trigger = button(
                SharedString::from(format!("schedule-add-step-{sched_id}")),
                "단계 추가",
                BtnStyle::Secondary,
            )
            .icon(IconName::Plus)
            .name(format!("{name}, 단계 추가"));

            let page_for_add = cx.entity().downgrade();
            let add_sched_id = sched_id.clone();
            let add_menu = popover(
                SharedString::from(format!("schedule-add-step-pop-{sched_id}")),
                add_trigger,
                move |window, cx| {
                    let items: [(IconName, &'static str, usize); 5] = [
                        (IconName::MessageSquare, "메시지", 0),
                        (IconName::Terminal, "명령어", 1),
                        (IconName::Clock, "기다리기", 2),
                        (IconName::Power, "전원", 3),
                        (IconName::Archive, "자동 백업", 4),
                    ];
                    div()
                        .flex()
                        .flex_col()
                        .children(items.into_iter().map(|(ic, label, kind)| {
                            let page = page_for_add.clone();
                            let sched_id = add_sched_id.clone();
                            menu_item(
                                SharedString::from(format!("add-step-{sched_id}-{kind}")),
                                ic,
                                label,
                                format!("단계 추가, {label}"),
                                window,
                                cx,
                                move |window, cx| {
                                    let _ = page.update(cx, |page, cx| {
                                        page.open_popover = None;
                                        match kind {
                                            0 => page.start_edit(
                                                EditTarget::NewStepText {
                                                    schedule_id: sched_id.clone(),
                                                    is_command: false,
                                                },
                                                String::new(),
                                                "메시지",
                                                window,
                                                cx,
                                            ),
                                            1 => page.start_edit(
                                                EditTarget::NewStepText {
                                                    schedule_id: sched_id.clone(),
                                                    is_command: true,
                                                },
                                                String::new(),
                                                "명령어",
                                                window,
                                                cx,
                                            ),
                                            2 => page.patch(
                                                &sched_id,
                                                SchedulePatch::AddStep(Step::Wait { seconds: 60 }),
                                                cx,
                                            ),
                                            3 => page.patch(
                                                &sched_id,
                                                SchedulePatch::AddStep(Step::Power {
                                                    action: Power::Restart,
                                                }),
                                                cx,
                                            ),
                                            _ => page.patch(
                                                &sched_id,
                                                SchedulePatch::AddStep(Step::Backup),
                                                cx,
                                            ),
                                        }
                                    });
                                },
                            )
                        }))
                },
            )
            .menu()
            .anchor(Anchor::TopLeft)
            .width(size::SCHEDULE_MENU)
            .open(add_open)
            .on_open_change({
                let page_for_add = cx.entity().downgrade();
                let sched_id = sched_id.clone();
                move |opened, _, cx| {
                    let _ = page_for_add.update(cx, |page, cx| {
                        let target = OpenPopover::AddStep(sched_id.clone());
                        if opened {
                            page.open_popover = Some(target);
                        } else if page.open_popover.as_ref() == Some(&target) {
                            page.open_popover = None;
                        }
                        cx.notify();
                    });
                }
            });

            let only_running = div()
                .flex()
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
                        let sched_id = sched_id.clone();
                        move |on, _, cx| {
                            let _ = page_for_only.update(cx, |page, cx| {
                                page.patch(&sched_id, SchedulePatch::SetOnlyRunning(on), cx);
                            });
                        }
                    }),
                )
                .child(
                    div()
                        .text(text::CAPTION)
                        .text_color(color::DIM)
                        .child("켜져 있을 때만"),
                );

            div()
                .flex()
                .justify_between()
                .items_center()
                .child(add_menu)
                .child(only_running)
        });

        div()
            .px(size::SCHEDULE_PAD_X)
            .pb(size::SCHEDULE_PAD_X)
            .flex()
            .flex_col()
            .gap(size::SCHEDULE_MORE_ABOVE)
            .children(steps)
            .children(footer)
    }

    fn draft_step_row(
        &self,
        schedule_id: &str,
        name: &str,
        is_command: bool,
        input: Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (step_icon, kind_label, aria) = if is_command {
            (
                IconName::Terminal,
                "명령어",
                format!("{name}, 새 명령어 입력"),
            )
        } else {
            (
                IconName::MessageSquare,
                "메시지",
                format!("{name}, 새 메시지 입력"),
            )
        };
        let field = text_input(&input, aria, Surface::Card).when(is_command, |f| f.mono());
        div()
            .id(SharedString::from(format!("step-draft-{schedule_id}")))
            .min_h(size::STEP_ROW)
            .px(size::STEP_PAD_X)
            .rounded(radius::CONTROL)
            .bg(color::RAIL)
            .flex()
            .items_center()
            .gap(size::SCHEDULE_ROW_GAP)
            .child(div().w(size::STEP_GRIP).flex_none())
            .child(step_icon_box(step_icon, color::TEXT))
            .child(div().flex_none().text(text::LABEL).child(kind_label))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .on_key_down(cx.listener(|page, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified()
                        {
                            cx.stop_propagation();
                            page.cancel_edit(window, cx);
                        }
                    }))
                    .child(field),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn step_row(
        &mut self,
        schedule: &Schedule,
        ix: usize,
        count: usize,
        step: &Step,
        is_auto: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let sched_id = schedule.id.clone();
        let name = schedule.name.clone();
        let (step_icon, icon_color, kind_label) = match step {
            Step::Say { .. } => (IconName::MessageSquare, color::TEXT, "메시지"),
            Step::Command { .. } => (IconName::Terminal, color::TEXT, "명령어"),
            Step::Wait { .. } => (IconName::Clock, color::WAIT, "기다리기"),
            Step::Power { .. } => (IconName::Power, color::RUN, "전원"),
            Step::Backup => (IconName::Archive, color::TEXT, "자동 백업"),
        };

        let row_id = SharedString::from(format!("step-row-{sched_id}-{ix}"));
        let row_focus: FocusHandle = keyed_focus(&row_id.clone().into(), window, cx)
            .tab_index(0)
            .tab_stop(!is_auto);
        if self.focus_step.as_ref() == Some(&(sched_id.clone(), ix)) {
            self.focus_step = None;
            row_focus.focus(window, cx);
        }

        let grip: AnyElement = if is_auto {
            div().w(size::STEP_GRIP).flex_none().into_any_element()
        } else {
            let drag = DragStep {
                schedule_id: sched_id.clone(),
                index: ix,
                label: SharedString::from(kind_label),
            };
            div()
                .id(SharedString::from(format!("step-grip-{sched_id}-{ix}")))
                .test_support()
                .role(Role::Button)
                .aria_label(format!("{name}, {}단계 순서 바꾸기", ix + 1))
                .tooltip(|window, cx| tip("끌어서 순서 바꾸기".into(), window, cx))
                .w(size::STEP_GRIP)
                .h(size::STEP_ICON)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_grab()
                .child(icon(IconName::Equal, size::ICON, color::FAINT))
                .on_drag(drag, |drag, _, _, cx| {
                    let label = drag.label.clone();
                    cx.new(|_| DragPreview(label))
                })
                .into_any_element()
        };

        let value_el: Option<AnyElement> = if is_auto {
            None
        } else {
            self.step_value(schedule, ix, step, window, cx)
        };

        let remove_btn = (!is_auto).then(|| {
            icon_button(
                SharedString::from(format!("step-remove-{sched_id}-{ix}")),
                IconName::X,
                &format!("{name}, {}단계 지우기", ix + 1),
            )
            .small()
            .on_click(cx.listener({
                let sched_id = sched_id.clone();
                move |page, _, _, cx| page.remove_step(&sched_id, ix, cx)
            }))
        });

        div()
            .id(row_id)
            .test_support()
            .role(Role::ListItem)
            .aria_label(format!("{name}, {}단계 {kind_label}", ix + 1))
            .relative()
            .min_h(size::STEP_ROW)
            .px(size::STEP_PAD_X)
            .rounded(radius::CONTROL)
            .bg(color::RAIL)
            .flex()
            .items_center()
            .gap(size::SCHEDULE_ROW_GAP)
            .when(!is_auto, |this| {
                this.track_focus(&row_focus)
                    .can_drop(|value, _, _| value.downcast_ref::<DragStep>().is_some())
                    .drag_over::<DragStep>(|style, _, _, _| style.bg(color::RAISED))
                    .on_drop::<DragStep>(cx.listener({
                        let sched_id = sched_id.clone();
                        move |page, dragged: &DragStep, _, cx| {
                            if dragged.schedule_id == sched_id && dragged.index != ix {
                                page.move_step(&sched_id, dragged.index, ix, false, cx);
                            }
                        }
                    }))
                    .on_key_down(cx.listener({
                        let sched_id = sched_id.clone();
                        move |page, event: &KeyDownEvent, _, cx| {
                            let m = event.keystroke.modifiers;
                            if !m.alt || m.control || m.shift || m.platform {
                                return;
                            }
                            match event.keystroke.key.as_str() {
                                "up" if ix > 0 => {
                                    cx.stop_propagation();
                                    page.move_step(&sched_id, ix, ix - 1, true, cx);
                                }
                                "down" if ix + 1 < count => {
                                    cx.stop_propagation();
                                    page.move_step(&sched_id, ix, ix + 1, true, cx);
                                }
                                _ => {}
                            }
                        }
                    }))
            })
            .child(grip)
            .child(step_icon_box(step_icon, icon_color))
            .child(div().flex_none().text(text::LABEL).child(line(
                SharedString::from(format!("step-kind-{sched_id}-{ix}")),
                kind_label,
            )))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .children(value_el),
            )
            .children(remove_btn)
            .when(!is_auto, |this| {
                this.children(focus_mark(&row_focus, radius::CONTROL, window))
            })
    }

    fn step_value(
        &self,
        schedule: &Schedule,
        ix: usize,
        step: &Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let sched_id = schedule.id.clone();
        let name = schedule.name.clone();
        match step {
            Step::Backup => None,
            Step::Say { text: body } | Step::Command { text: body } => {
                let is_command = matches!(step, Step::Command { .. });
                let editing = self.edit.as_ref().and_then(|edit| match &edit.target {
                    EditTarget::StepText {
                        schedule_id, index, ..
                    } if schedule_id == &sched_id && *index == ix => Some(edit.input.clone()),
                    _ => None,
                });
                if let Some(input) = editing {
                    let aria = if is_command {
                        format!("{name}, {}단계 명령어 입력", ix + 1)
                    } else {
                        format!("{name}, {}단계 메시지 입력", ix + 1)
                    };
                    let field =
                        text_input(&input, aria, Surface::Card).when(is_command, |f| f.mono());
                    return Some(
                        div()
                            .flex_1()
                            .min_w_0()
                            .on_key_down(cx.listener(|page, event: &KeyDownEvent, window, cx| {
                                if event.keystroke.key == "escape"
                                    && !event.keystroke.modifiers.modified()
                                {
                                    cx.stop_propagation();
                                    page.cancel_edit(window, cx);
                                }
                            }))
                            .child(field)
                            .into_any_element(),
                    );
                }
                let kind = if is_command { "명령어" } else { "메시지" };
                let aria = format!("{name}, {}단계 {kind}: {body}", ix + 1);
                let pill_id = SharedString::from(format!("step-val-{sched_id}-{ix}"));
                let pill_focus = keyed_focus(&pill_id.clone().into(), window, cx);
                let style = if is_command {
                    text::CONSOLE
                } else {
                    text::BODY
                };
                let body_owned = body.clone();
                let placeholder = if is_command { "명령어" } else { "메시지" };
                Some(
                    Button::new(pill_id)
                        .track_focus(&pill_focus)
                        .accessibility_label(aria)
                        .relative()
                        .max_w_full()
                        .h(size::STEP_VALUE_HEIGHT)
                        .px(size::STEP_VALUE_PAD_X)
                        .rounded(radius::TINY)
                        .bg(color::OVER)
                        .cursor_pointer()
                        .hover(|s| s.bg(color::RAISED))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text(style)
                                .text_color(color::TEXT)
                                .child(body_owned.clone()),
                        )
                        .children(focus_mark(&pill_focus, radius::TINY, window))
                        .on_click(cx.listener(move |page, _, window, cx| {
                            page.start_edit(
                                EditTarget::StepText {
                                    schedule_id: sched_id.clone(),
                                    index: ix,
                                    is_command,
                                    original: body_owned.clone(),
                                },
                                body_owned.clone(),
                                placeholder,
                                window,
                                cx,
                            );
                        }))
                        .into_any_element(),
                )
            }
            Step::Wait { seconds } => {
                let seconds = *seconds;
                let editing = self.edit.as_ref().and_then(|edit| match &edit.target {
                    EditTarget::CustomWait {
                        schedule_id, index, ..
                    } if schedule_id == &sched_id && *index == ix => {
                        Some((edit.input.clone(), edit.error))
                    }
                    _ => None,
                });
                if let Some((input, error)) = editing {
                    let aria = format!("{name}, {}단계 기다리기 입력", ix + 1);
                    let field = text_input(&input, aria, Surface::Card)
                        .narrow()
                        .when_some(error, |f, err| f.invalid(err));
                    return Some(
                        div()
                            .flex_1()
                            .min_w_0()
                            .on_key_down(cx.listener(|page, event: &KeyDownEvent, window, cx| {
                                if event.keystroke.key == "escape"
                                    && !event.keystroke.modifiers.modified()
                                {
                                    cx.stop_propagation();
                                    page.cancel_edit(window, cx);
                                }
                            }))
                            .child(field)
                            .into_any_element(),
                    );
                }
                let shown = format_wait(seconds);
                let aria = format!("{name}, {}단계 기다리기: {shown}", ix + 1);
                let pill_id = SharedString::from(format!("step-val-{sched_id}-{ix}"));
                let pill_focus = keyed_focus(&pill_id.clone().into(), window, cx);
                let open = self.open_popover == Some(OpenPopover::StepValue(sched_id.clone(), ix));
                let trigger = value_pill(pill_id, &pill_focus, aria, shown, window);
                let page_entity = cx.entity().downgrade();
                let pop_sched_id = sched_id.clone();
                Some(
                    popover(
                        SharedString::from(format!("step-wait-pop-{sched_id}-{ix}")),
                        trigger,
                        move |window, cx| {
                            let mut col = div().flex().flex_col();
                            for (secs, label) in WAIT_PRESETS {
                                let page = page_entity.clone();
                                let sched_id = pop_sched_id.clone();
                                col = col.child(plain_menu_item(
                                    SharedString::from(format!("wait-{sched_id}-{ix}-{secs}")),
                                    label,
                                    label,
                                    window,
                                    cx,
                                    move |_, cx| {
                                        let _ = page.update(cx, |page, cx| {
                                            page.open_popover = None;
                                            page.patch(
                                                &sched_id,
                                                SchedulePatch::SetStep {
                                                    index: ix,
                                                    step: Step::Wait { seconds: secs },
                                                },
                                                cx,
                                            );
                                        });
                                    },
                                ));
                            }
                            let page = page_entity.clone();
                            let sched_id = pop_sched_id.clone();
                            col.child(plain_menu_item(
                                SharedString::from(format!("wait-custom-{sched_id}-{ix}")),
                                "직접 입력",
                                "직접 입력",
                                window,
                                cx,
                                move |window, cx| {
                                    let _ = page.update(cx, |page, cx| {
                                        page.start_edit(
                                            EditTarget::CustomWait {
                                                schedule_id: sched_id.clone(),
                                                index: ix,
                                                original: seconds,
                                            },
                                            format_wait(seconds),
                                            "예: 90초, 5분",
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ))
                        },
                    )
                    .menu()
                    .anchor(Anchor::TopLeft)
                    .width(size::SCHEDULE_MENU)
                    .open(open)
                    .on_open_change({
                        let page_for_pop = cx.entity().downgrade();
                        let sched_id = sched_id.clone();
                        move |opened, _, cx| {
                            let _ = page_for_pop.update(cx, |page, cx| {
                                let target = OpenPopover::StepValue(sched_id.clone(), ix);
                                if opened {
                                    page.open_popover = Some(target);
                                } else if page.open_popover.as_ref() == Some(&target) {
                                    page.open_popover = None;
                                }
                                cx.notify();
                            });
                        }
                    })
                    .into_any_element(),
                )
            }
            Step::Power { action } => {
                let shown = power_label(*action).to_string();
                let aria = format!("{name}, {}단계 전원: {shown}", ix + 1);
                let pill_id = SharedString::from(format!("step-val-{sched_id}-{ix}"));
                let pill_focus = keyed_focus(&pill_id.clone().into(), window, cx);
                let open = self.open_popover == Some(OpenPopover::StepValue(sched_id.clone(), ix));
                let trigger = value_pill(pill_id, &pill_focus, aria, shown, window);
                let page_entity = cx.entity().downgrade();
                let pop_sched_id = sched_id.clone();
                Some(
                    popover(
                        SharedString::from(format!("step-power-pop-{sched_id}-{ix}")),
                        trigger,
                        move |window, cx| {
                            let options = [
                                (Power::Start, "켜기"),
                                (Power::Stop, "끄기"),
                                (Power::Restart, "다시 시작"),
                            ];
                            div().flex().flex_col().children(options.into_iter().map(
                                |(choice, label)| {
                                    let page = page_entity.clone();
                                    let sched_id = pop_sched_id.clone();
                                    plain_menu_item(
                                        SharedString::from(format!(
                                            "power-{sched_id}-{ix}-{label}"
                                        )),
                                        label,
                                        format!("전원, {label}"),
                                        window,
                                        cx,
                                        move |_, cx| {
                                            let _ = page.update(cx, |page, cx| {
                                                page.open_popover = None;
                                                page.patch(
                                                    &sched_id,
                                                    SchedulePatch::SetStep {
                                                        index: ix,
                                                        step: Step::Power { action: choice },
                                                    },
                                                    cx,
                                                );
                                            });
                                        },
                                    )
                                },
                            ))
                        },
                    )
                    .menu()
                    .anchor(Anchor::TopLeft)
                    .width(size::SCHEDULE_MENU)
                    .open(open)
                    .on_open_change({
                        let page_for_pop = cx.entity().downgrade();
                        let sched_id = sched_id.clone();
                        move |opened, _, cx| {
                            let _ = page_for_pop.update(cx, |page, cx| {
                                let target = OpenPopover::StepValue(sched_id.clone(), ix);
                                if opened {
                                    page.open_popover = Some(target);
                                } else if page.open_popover.as_ref() == Some(&target) {
                                    page.open_popover = None;
                                }
                                cx.notify();
                            });
                        }
                    })
                    .into_any_element(),
                )
            }
        }
    }
}

impl InlineEdit {
    fn is_of(&self, id: &str) -> bool {
        match &self.target {
            EditTarget::Name { schedule_id, .. }
            | EditTarget::StepText { schedule_id, .. }
            | EditTarget::NewStepText { schedule_id, .. }
            | EditTarget::CustomWait { schedule_id, .. } => schedule_id == id,
        }
    }
}

fn render_when_body(state: &Entity<WhenDialog>, window: &mut Window, cx: &mut App) -> Div {
    let cur = state.read(cx);
    let kind = cur.kind;
    let interval = cur.interval;
    let days = cur.days;
    let day_input = cur.day_input.clone();
    let time_input = cur.time_input.clone();
    let days_error = cur.days_error;
    let day_error = cur.day_error;
    let time_error = cur.time_error;

    let kind_selector = {
        let state = state.clone();
        segmented("when-kind", &["일정한 간격", "매일", "매주", "매월"], kind)
            .name("반복")
            .on_select(move |ix, window, cx| {
                state.update(cx, |s, cx| {
                    s.kind = ix;
                    s.days_error = None;
                    s.day_error = None;
                    s.time_error = None;
                    cx.notify();
                });
                window.refresh();
            })
    };

    let detail: AnyElement = match kind {
        0 => {
            let state = state.clone();
            div()
                .flex()
                .child(
                    segmented("when-interval", &INTERVAL_LABELS, interval)
                        .name("간격")
                        .on_select(move |ix, window, cx| {
                            state.update(cx, |s, cx| {
                                s.interval = ix;
                                cx.notify();
                            });
                            window.refresh();
                        }),
                )
                .into_any_element()
        }
        1 => {
            let time = text_input(&time_input, "시각", Surface::Card)
                .mono()
                .narrow()
                .when_some(time_error, |f, err| f.invalid(err));
            div().w_full().child(time).into_any_element()
        }
        2 => {
            let day_buttons = div()
                .flex()
                .flex_wrap()
                .gap(size::CHOICE_CHIP_GAP)
                .children(WEEKDAYS.iter().enumerate().map(|(ix, day)| {
                    let on = days & (1 << ix) != 0;
                    let id = SharedString::from(format!("when-day-{ix}"));
                    let focus = keyed_focus(&id.clone().into(), window, cx);
                    let state = state.clone();
                    Button::new(id)
                        .track_focus(&focus)
                        .accessibility_label(*day)
                        .aria_toggled(if on { Toggled::True } else { Toggled::False })
                        .relative()
                        .h(size::CONTROL_SMALL)
                        .px(size::SCHEDULE_DAY_PAD)
                        .rounded(radius::CHIP)
                        .cursor_pointer()
                        .text(text::LABEL)
                        .map(|this| {
                            if on {
                                this.bg(color::RAISED).text_color(color::TEXT)
                            } else {
                                this.bg(color::MAIN)
                                    .text_color(color::DIM)
                                    .hover(|s| s.text_color(color::TEXT))
                            }
                        })
                        .child(*day)
                        .children(focus_mark(&focus, radius::CHIP, window))
                        .on_click(move |_, window, cx| {
                            state.update(cx, |s, cx| {
                                s.days ^= 1 << ix;
                                s.days_error = None;
                                cx.notify();
                            });
                            window.refresh();
                        })
                }));
            let time = text_input(&time_input, "시각", Surface::Card)
                .mono()
                .narrow()
                .when_some(time_error, |f, err| f.invalid(err));
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(size::DIALOG_GAP)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(size::FIELD_ERROR_GAP)
                        .child(day_buttons)
                        .when_some(days_error, |this, err| {
                            this.child(
                                div()
                                    .id("when-days-error")
                                    .test_support()
                                    .role(Role::Alert)
                                    .aria_label(err)
                                    .text(text::CAPTION)
                                    .text_color(color::FAIL)
                                    .child(err),
                            )
                        }),
                )
                .child(time)
                .into_any_element()
        }
        _ => {
            let day_field = number_input(&day_input, "날짜", Surface::Card)
                .mono()
                .narrow()
                .when_some(day_error, |f, err| f.invalid(err));
            let day_row = div()
                .flex()
                .items_start()
                .gap(size::CONTROL_GAP)
                .child(div().flex_1().min_w_0().child(day_field))
                .child(
                    div()
                        .h(size::CONTROL)
                        .flex()
                        .items_center()
                        .text_color(color::DIM)
                        .child("일"),
                );
            let time = text_input(&time_input, "시각", Surface::Card)
                .mono()
                .narrow()
                .when_some(time_error, |f, err| f.invalid(err));
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(size::DIALOG_GAP)
                .child(day_row)
                .child(time)
                .into_any_element()
        }
    };

    div()
        .flex()
        .flex_col()
        .gap(size::DIALOG_GAP)
        .child(div().flex().child(kind_selector))
        .child(detail)
}

fn step_icon_box(step_icon: IconName, icon_color: gpui_kit::Rgba) -> Div {
    div()
        .size(size::STEP_ICON)
        .flex_none()
        .rounded(radius::CHIP)
        .bg(color::RAISED)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(step_icon, size::ICON, icon_color))
}

fn value_pill(
    id: SharedString,
    focus: &FocusHandle,
    aria: String,
    label: String,
    window: &Window,
) -> Button {
    Button::new(id)
        .track_focus(focus)
        .accessibility_label(aria)
        .relative()
        .max_w_full()
        .h(size::STEP_VALUE_HEIGHT)
        .px(size::STEP_VALUE_PAD_X)
        .gap(size::STEP_GAP)
        .rounded(radius::TINY)
        .bg(color::OVER)
        .cursor_pointer()
        .hover(|s| s.bg(color::RAISED))
        .text(text::BODY)
        .text_color(color::TEXT)
        .child(div().min_w_0().truncate().child(label))
        .child(icon(IconName::ChevronDown, size::ICON, color::DIM))
        .children(focus_mark(focus, radius::TINY, window))
}

fn menu_item(
    id: SharedString,
    ic: IconName,
    label: &'static str,
    aria: String,
    window: &mut Window,
    cx: &mut App,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Button {
    let focus = keyed_focus(&id.clone().into(), window, cx);
    Button::new(id)
        .track_focus(&focus)
        .accessibility_label(aria)
        .relative()
        .w_full()
        .h(size::CONTROL)
        .px(size::STEP_PAD_X)
        .gap(size::SCHEDULE_ONLY_GAP)
        .justify_start()
        .rounded(radius::TINY)
        .cursor_pointer()
        .text(text::BODY)
        .text_color(color::TEXT)
        .hover(|s| s.bg(color::OVER))
        .child(icon(ic, size::ICON, color::DIM))
        .child(label)
        .children(focus_mark(&focus, radius::TINY, window))
        .on_click(move |_, window, cx| on_click(window, cx))
}

fn plain_menu_item(
    id: SharedString,
    label: &'static str,
    aria: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Button {
    let focus = keyed_focus(&id.clone().into(), window, cx);
    Button::new(id)
        .track_focus(&focus)
        .accessibility_label(aria.into())
        .relative()
        .w_full()
        .h(size::MENU_ITEM)
        .px(size::STEP_PAD_X)
        .justify_start()
        .rounded(radius::TINY)
        .cursor_pointer()
        .text(text::BODY)
        .text_color(color::TEXT)
        .hover(|s| s.bg(color::OVER))
        .child(label)
        .children(focus_mark(&focus, radius::TINY, window))
        .on_click(move |_, window, cx| on_click(window, cx))
}

impl Render for SchedulePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(server) = self.server.clone() else {
            return div().into_any_element();
        };
        let (error, schedules, rows_meta) = {
            let model = self.model.read(cx);
            if let Some(notice) = model.schedules_error(&server).cloned() {
                (Some(notice), None, Vec::new())
            } else if let Some(list) = model.schedules_of(&server).map(|list| list.to_vec()) {
                let meta: Vec<_> = list
                    .iter()
                    .map(|schedule| {
                        let next_at = model.schedule_next_of(&server, &schedule.id);
                        let running = model.running_schedule(&server, &schedule.id).cloned();
                        (next_at, running)
                    })
                    .collect();
                (None, Some(list), meta)
            } else {
                (None, None, Vec::new())
            }
        };

        if let Some(notice) = error {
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
        let Some(schedules) = schedules else {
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
                        .on_click(cx.listener(|page, _, window, cx| page.add_schedule(window, cx))),
                )
                .into_any_element();
        }

        let now = SystemTime::now();
        let cards: Vec<Div> = schedules
            .iter()
            .zip(rows_meta)
            .map(|(schedule, (next_at, running))| {
                self.schedule_card(schedule, next_at, running.as_ref(), now, window, cx)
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
                    .on_click(cx.listener(|page, _, window, cx| page.add_schedule(window, cx))),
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

/// Parses `H:MM` or `HH:MM` within 00:00..=23:59.
fn parse_clock(text: &str) -> Option<TimeOfDay> {
    let (h, m) = text.split_once(':')?;
    if !(1..=2).contains(&h.len())
        || m.len() != 2
        || !h.bytes().all(|b| b.is_ascii_digit())
        || !m.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let hour: u8 = h.parse().ok()?;
    let minute: u8 = m.parse().ok()?;
    (hour <= 23 && minute <= 59).then_some(TimeOfDay { hour, minute })
}

/// Parses a custom wait duration in `1..=7200` seconds (e.g. `"90"`, `"90초"`, `"5분"`, `"1시간 30분"`).
fn parse_wait(input: &str) -> Option<u32> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        let secs: u32 = s.parse().ok()?;
        return (1..=MAX_WAIT_SECONDS).contains(&secs).then_some(secs);
    }
    let mut rest = s;
    let mut total: u32 = 0;
    let mut seen_h = false;
    let mut seen_m = false;
    let mut seen_s = false;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len == 0 {
            return None;
        }
        let value: u32 = rest[..digits_len].parse().ok()?;
        rest = rest[digits_len..].trim_start();
        let unit = if let Some(after) = rest.strip_prefix("시간") {
            if seen_h {
                return None;
            }
            seen_h = true;
            rest = after;
            3600u32
        } else if let Some(after) = rest.strip_prefix('분') {
            if seen_m {
                return None;
            }
            seen_m = true;
            rest = after;
            60u32
        } else {
            let after = rest.strip_prefix('초')?;
            if seen_s {
                return None;
            }
            seen_s = true;
            rest = after;
            1u32
        };
        total = total.checked_add(value.checked_mul(unit)?)?;
        rest = rest.trim_start();
    }
    (1..=MAX_WAIT_SECONDS).contains(&total).then_some(total)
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

    #[test]
    fn clock_and_custom_wait_inputs_are_checked() {
        assert_eq!(parse_clock("06:00"), Some(TimeOfDay { hour: 6, minute: 0 }));
        assert_eq!(
            parse_clock("23:59"),
            Some(TimeOfDay {
                hour: 23,
                minute: 59
            })
        );
        assert_eq!(parse_clock("24:00"), None);
        assert_eq!(parse_clock("25:00"), None);
        assert_eq!(parse_clock("12:60"), None);
        assert_eq!(parse_clock("12:5"), None);

        assert_eq!(parse_wait("1"), Some(1));
        assert_eq!(parse_wait("90초"), Some(90));
        assert_eq!(parse_wait("5분"), Some(300));
        assert_eq!(parse_wait("1시간 30분"), Some(5400));
        assert_eq!(parse_wait("2시간"), Some(7200));
        assert_eq!(parse_wait("0"), None);
        assert_eq!(parse_wait("0초"), None);
        assert_eq!(parse_wait("7201"), None);
        assert_eq!(parse_wait("3시간"), None);
        assert_eq!(parse_wait("abc"), None);
    }
}
