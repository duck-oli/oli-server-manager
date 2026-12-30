//! The schedules of a server: listing, templates dialog, inline name and step
//! editing, time dialog, adding/removing/reordering steps (drag and keyboard),
//! switching on and off, running now and stopping, and deleting.

mod dialogs;
mod lines;
mod steps;
mod text;

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    Anchor, AnyElement, AppContext as _, Context, Div, Entity, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    TestSupportExt as _, Window, base::Button, component::input::InputEvent, div,
};
use mcsm_core::{
    plans::{AUTO_BACKUP, Power, RunResult, Schedule, Step},
    schedule::Running,
};
use mcsm_ui::{
    BtnStyle, Dot, IconName, InputState, Rise as _, Surface, ToastId, arriving_in, button, card,
    close_toast, dialog, focus_mark, icon, icon_button, keyed_focus, popover, reveal, spinner,
    status_dot, switch, text_input, toast,
    tokens::{StyledText as _, color, radius, size, text as text_style},
    with_margin_scrollbar,
};

use crate::{
    app::{
        AppModel, Page,
        schedule::{ScheduleDemo, SchedulePatch},
    },
    pages::object,
    put_off::{self, PutOff},
    shell::line,
};

use self::lines::{Lines, matched_alike, matched_steps};
use self::text::{format_last, format_relative_time, format_running, format_when, parse_wait};

pub const TITLE: &str = "예약";

/// How often the wait countdown ticks while a schedule is waiting.
const TICK: Duration = Duration::from_secs(1);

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

/// What the field of `target` was begun from.
fn opened_by(target: &EditTarget) -> After {
    match target {
        EditTarget::Name { schedule_id, .. } => After::Name(schedule_id.clone()),
        EditTarget::StepText {
            schedule_id, index, ..
        }
        | EditTarget::CustomWait {
            schedule_id, index, ..
        } => After::Value(schedule_id.clone(), *index),
        EditTarget::NewStepText { schedule_id, .. } => After::Add(schedule_id.clone()),
    }
}

/// Where the keyboard goes once what had it is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
enum After {
    /// The step that is where one was taken out: its button to take it out.
    Remove(String, usize),
    /// The way to add a step.
    Add(String),
    /// The name of a schedule, as it is pressed to change it.
    Name(String),
    /// The value of a step, the same.
    Value(String, usize),
}

/// What a card is drawn of.
#[derive(Clone)]
struct CardOf {
    schedule: Rc<Schedule>,
    next_at: Option<SystemTime>,
    running: Option<Running>,
}

/// The notice of a step that was taken out, as the page keeps it.
struct Notified {
    server: String,
    id: ToastId,
    /// How many changes of the server had been begun then. After another one
    /// the place the step came from may be another: there is no way back.
    begun: u64,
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
    /// What takes the keyboard once a step it took out is gone, or a field
    /// that was left.
    focus_after: Option<After>,
    /// The row of a step that has the keyboard, and its place.
    row_with_keyboard: Option<(SharedString, usize)>,
    /// The cards and the steps of each as they are drawn.
    cards: Lines<String>,
    steps: HashMap<String, Lines<Step>>,
    /// How many new messages and commands have become steps. The line that is
    /// written is another one after each, and the step stands in its place.
    written: usize,
    /// Whose new step stands in the place of the line it was written on.
    stands: Option<String>,
    /// Sequence number of the last newly added schedule we auto-expanded.
    seen_added: u64,
    /// The number of the last schedule whose changes were dropped that was seen.
    seen_dropped: u64,
    /// Whether the initial `--demo schedule-*` state has been applied.
    demo_applied: bool,
    /// The notice of the step that was taken out last.
    toast: Option<Notified>,
    scroll: ScrollHandle,
    /// Writes anew how long a wait still takes, while one is seen.
    ticking: Option<Task<()>>,
}

impl SchedulePage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        let mut page = SchedulePage {
            model,
            server: None,
            expanded: HashSet::new(),
            open_popover: None,
            edit: None,
            focus_step: None,
            focus_after: None,
            row_with_keyboard: None,
            cards: Lines::default(),
            steps: HashMap::new(),
            written: 0,
            stands: None,
            seen_added: 0,
            seen_dropped: 0,
            demo_applied: false,
            toast: None,
            scroll: ScrollHandle::new(),
            ticking: None,
        };
        page.sync(window, cx);
        page
    }

    fn tick(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |page, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if page.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let id = model
            .selected()
            .filter(|item| item.view().is_some())
            .map(|item| item.id.clone());
        // What was drawn before another server or page is not come to.
        if id != self.server || model.page() != Page::Schedule {
            self.cards = Lines::default();
            self.steps.clear();
            self.stands = None;
            self.focus_after = None;
            self.row_with_keyboard = None;
        }
        if id != self.server {
            self.server = id.clone();
            self.expanded.clear();
            self.open_popover = None;
            self.edit = None;
            self.focus_step = None;
        }
        let waits = model.page() == Page::Schedule
            && model.window_seen()
            && id.is_some_and(|id| model.has_waiting_schedule(&id));
        if !waits {
            self.ticking = None;
        } else if self.ticking.is_none() {
            self.ticking = Some(Self::tick(cx));
        }
        let model = self.model.read(cx);
        if let Some((seq, server, sched_id)) = model.added_schedule()
            && seq != self.seen_added
            && self.server.as_deref() == Some(server)
        {
            self.seen_added = seq;
            self.expanded.insert(sched_id.to_string());
        }
        // The way back goes with a further change, over another server, and
        // where the step turned out not to be gone at all.
        let mut is_past = self.toast.as_ref().is_some_and(|toast| {
            self.server.as_ref() != Some(&toast.server)
                || model.schedules_begun(&toast.server) != toast.begun
        });
        if let Some((number, server, dropped)) = model.dropped_schedule()
            && number != self.seen_dropped
        {
            self.seen_dropped = number;
            is_past |= self
                .toast
                .as_ref()
                .is_some_and(|toast| toast.server == server);
            // What is typed or chosen there was begun on steps that are not
            // shown any more: it is closed without saving, so that it lands
            // on no other step.
            if self.server.as_deref() == Some(server) {
                if self.edit.as_ref().is_some_and(|edit| edit.is_of(dropped)) {
                    self.edit = None;
                }
                let is_of = |open: &OpenPopover| match open {
                    OpenPopover::StepValue(id, _) | OpenPopover::AddStep(id) => id == dropped,
                    OpenPopover::RowMenu(_) => false,
                };
                if self.open_popover.as_ref().is_some_and(is_of) {
                    self.open_popover = None;
                }
            }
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
        if is_past && let Some(toast) = self.toast.take() {
            close_toast(toast.id, window, cx);
        }
        cx.notify();
    }

    /// Says that the step was taken out, with the way back: `back` is the change
    /// that undoes it.
    fn say_step_gone(
        &mut self,
        server: String,
        schedule_id: String,
        number: usize,
        back: SchedulePatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let begun = self.model.read(cx).schedules_begun(&server);
        let page = cx.entity().downgrade();
        let of = server.clone();
        let shown = toast(format!("{number}단계를 지웠습니다"))
            .action("되돌리기", move |_, cx| {
                let _ = page.update(cx, |page, cx| {
                    let still = page.server.as_ref() == Some(&of)
                        && page.model.read(cx).schedules_begun(&of) == begun;
                    if still {
                        page.patch(&schedule_id, back.clone(), cx);
                    }
                });
            })
            .show_numbered(window, cx);
        self.toast = shown.map(|id| Notified { server, id, begun });
    }

    /// Opens the templates dialog (`#add`).
    fn add_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_add_dialog(window, cx);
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
        self.focus_after = self.edit.take().map(|edit| opened_by(&edit.target));
        cx.notify();
    }

    fn commit_edit(&mut self, on_enter: bool, _: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.edit else {
            return;
        };
        let raw = edit.input.read(cx).value().trim().to_string();
        // Entered, the keyboard goes where the field was begun from. Left for
        // something else, it stays there.
        let mut back = on_enter.then(|| opened_by(&edit.target));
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
                    // The new step, at the end of the list.
                    if back.take().is_some() {
                        let server = self.server.clone().unwrap_or_default();
                        let schedules = self.model.read(cx).schedules_of(&server);
                        let of =
                            schedules.and_then(|all| all.iter().find(|one| one.id == schedule_id));
                        self.focus_step = of.map(|of| (schedule_id.clone(), of.steps.len()));
                    }
                    let step = if is_command {
                        Step::Command { text: raw }
                    } else {
                        Step::Say { text: raw }
                    };
                    self.written += 1;
                    self.stands = Some(schedule_id.clone());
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
        if self.edit.is_none() {
            self.focus_after = back;
        }
    }

    /// Runs a schedule now. One that turns the server off or starts it again
    /// is asked about while someone is on; by its own time it never asks.
    fn run_now(&mut self, schedule_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let schedules = self.model.read(cx).schedules_of(&server);
        let found = schedules.and_then(|all| all.iter().find(|one| one.id == schedule_id));
        let Some(schedule) = found else {
            return;
        };
        let puts_off = schedule.steps.iter().any(|step| {
            matches!(
                step,
                Step::Power {
                    action: Power::Stop | Power::Restart
                }
            )
        });
        let asked = PutOff {
            title: format!(
                "{}{} 지금 실행할까요?",
                schedule.name,
                object(&schedule.name)
            ),
            yes: "지금 실행".into(),
            more: None,
        };
        let (model, id) = (self.model.clone(), schedule_id.to_string());
        if !puts_off {
            model.update(cx, |model, cx| model.run_schedule(&server, &id, cx));
            return;
        }
        let of = server.clone();
        put_off::ask_if_anyone(&self.model, &server, asked, window, cx, move |_, cx| {
            model.update(cx, |model, cx| {
                // Its own time can have come while this was asked.
                if model.running_schedule(&of, &id).is_none() {
                    model.run_schedule(&of, &id, cx);
                }
            });
        });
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
            .text(text_style::CAPTION)
            .text_color(color::TEXT)
            .hover(|style| style.underline())
            .child(when_text)
            .children(focus_mark(&when_focus, radius::BADGE, window))
            .on_click(cx.listener({
                let schedule = schedule.clone();
                move |page, _, window, cx| page.open_when_dialog(&schedule, window, cx)
            }));

        let status_item: Option<AnyElement> = if let Some(run) = running {
            let text = format_running(run, now);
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
            .text(text_style::CAPTION)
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
            if self.focus_after == Some(After::Name(sched_id.clone())) {
                self.focus_after = None;
                name_focus.focus(window, cx);
            }
            Button::new(name_id)
                .track_focus(&name_focus)
                .accessibility_label(format!("{name}, 이름 바꾸기"))
                .relative()
                .self_start()
                .max_w_full()
                .rounded(radius::BADGE)
                .cursor_pointer()
                .hover(|style| style.bg(color::RAIL))
                .child(
                    div()
                        .text(text_style::HEADING)
                        .truncate()
                        .child(name.clone()),
                )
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
                .text(text_style::HEADING)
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

        let run_id = SharedString::from(format!("schedule-run-or-stop-{sched_id}"));
        let run_focus = keyed_focus(&run_id.into(), window, cx);
        let run_or_stop: AnyElement = if running.is_some() {
            button(
                SharedString::from(format!("schedule-stop-{sched_id}")),
                "멈추기",
                BtnStyle::Secondary,
            )
            .small()
            .track_focus(&run_focus)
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
            .track_focus(&run_focus)
            .disabled(schedule.steps.is_empty())
            .on_click(cx.listener({
                let sched_id = sched_id.clone();
                move |page, _, window, cx| page.run_now(&sched_id, window, cx)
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
                        .text(text_style::BODY)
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
            .child(run_place(run_or_stop))
            .child(menu);

        let page = cx.entity();
        let shown = open.then(|| Rc::new(schedule.clone()));
        let body = reveal(
            SharedString::from(format!("schedule-body-{}", schedule.id)),
            shown,
            move |schedule, window, cx| {
                page.update(cx, |page, cx| {
                    page.schedule_body(&schedule, is_auto, window, cx)
                })
            },
        );
        card().flex_none().child(header).child(body)
    }
}

/// What stands while the list is read for the first time.
fn reading() -> Div {
    const WORDS: &str = "예약을 읽는 중";
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .gap(size::CHIP_GAP)
        .text_color(color::DIM)
        .child(spinner())
        .child(
            div()
                .id("schedule-reading")
                .test_support()
                .role(Role::Status)
                .aria_label(WORDS)
                .child(WORDS),
        )
}

/// As wide as [멈추기] whichever of the two is there, so that nothing beside it
/// moves when a run begins or ends.
fn run_place(button: AnyElement) -> Div {
    // Takes the width of the word without being seen or read.
    let as_wide = div()
        .h(Pixels::ZERO)
        .invisible()
        .px(size::CONTROL_SMALL_PAD)
        .text(text_style::LABEL)
        .child("멈추기");
    div()
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .child(button)
        .child(as_wide)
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
                .child(
                    div().flex().child(
                        button("schedule-again", "다시 확인", BtnStyle::Secondary)
                            .small()
                            .on_click(cx.listener(move |page, _, _, cx| {
                                page.model
                                    .update(cx, |model, cx| model.load_schedules(&server, cx));
                            })),
                    ),
                )
                .into_any_element();
        }
        let Some(schedules) = schedules else {
            return reading().into_any_element();
        };

        let now = (!cx.reduce_motion()).then(|| cx.background_executor().now());
        let ids: Vec<String> = schedules.iter().map(|one| one.id.clone()).collect();
        // Also with none left, while the last card still closes.
        if !ids.is_empty() || !self.cards.all().is_empty() {
            self.cards.follow(&ids, matched_alike, now, false);
        }
        let closing = self.cards.all().iter().any(|card| card.closing(now));
        let none = ids.is_empty() && !closing;
        let arrived = arriving_in("schedule-list", server.clone(), none, window, cx);
        if none {
            self.cards = Lines::default();
            self.steps.clear();
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(size::DIALOG_PAD)
                .risen(arrived, size::ARRIVE)
                .child(
                    div()
                        .text(text_style::SERVER_NAME)
                        .child(line("schedule-empty", "예약이 없습니다")),
                )
                .child(
                    button("add-schedule", "예약 추가", BtnStyle::Primary)
                        .icon(IconName::Plus)
                        .on_click(cx.listener(|page, _, window, cx| page.add_schedule(window, cx))),
                )
                .into_any_element();
        }

        let stands = self.stands.take();
        for one in &schedules {
            let steps = self.steps.entry(one.id.clone()).or_default();
            let stands = stands.as_ref() == Some(&one.id);
            steps.follow(&one.steps, matched_steps, now, stands);
        }
        let cards: Vec<AnyElement> = self
            .cards
            .all()
            .iter()
            .map(|card| {
                let shown = card.at.map(|at| {
                    let (next_at, running) = rows_meta[at].clone();
                    CardOf {
                        schedule: Rc::new(schedules[at].clone()),
                        next_at,
                        running,
                    }
                });
                let page = cx.entity();
                reveal(
                    SharedString::from(format!("schedule-line-{}", card.value)),
                    shown,
                    move |of: CardOf, window, cx| {
                        page.update(cx, |page, cx| {
                            page.schedule_card(
                                &of.schedule,
                                of.next_at,
                                of.running.as_ref(),
                                SystemTime::now(),
                                window,
                                cx,
                            )
                        })
                    },
                )
                .born(card.born(now))
                .measured()
                .gap(size::CARD_GAP)
                .into_any_element()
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
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap(size::CARD_GAP)
            .children(cards);

        div()
            // What is kept of what is drawn here is this server's own: every
            // server has an automatic backup.
            .id(SharedString::from(format!("schedules-of-{server}")))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .risen(arrived, size::ARRIVE)
            .child(top)
            .child(
                with_margin_scrollbar(list, "schedule-bar", &self.scroll)
                    .flex_1()
                    .min_h_0(),
            )
            .into_any_element()
    }
}
