//! The opened body of a schedule: its steps, inline value editing, adding and
//! removing steps, and drag or keyboard reordering.

use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Bounds, Context, Div, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render, Role,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    Window,
    base::{Button, ElementExt as _},
    div,
    prelude::FluentBuilder as _,
};
use std::rc::Rc;

use mcsm_core::plans::{Power, Schedule, Step};
use mcsm_ui::{
    BtnStyle, IconName, InputState, Surface, button, focus_mark, icon, icon_button, keyed_focus,
    popover, reveal, switch, text_input, tip,
    tokens::{StyledText as _, color, radius, size, text},
};

use crate::{app::schedule::SchedulePatch, shell::line};

use super::{
    After, EditTarget, OpenPopover, SchedulePage,
    lines::Lines,
    text::{format_wait, parse_wait, power_label},
};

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

/// A step as it is drawn: its number, where it is now, if it is, and whether it
/// has just come.
#[derive(Clone)]
struct StepLine {
    key: u64,
    at: Option<usize>,
    born: bool,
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

impl SchedulePage {
    fn move_step(
        &mut self,
        schedule_id: &str,
        from: usize,
        to: usize,
        keep_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from == to {
            return;
        }
        self.open_popover = None;
        // A value that cannot be taken stays in its field, and nothing moves.
        let refused = self.edit.as_ref().is_some_and(|edit| {
            matches!(edit.target, EditTarget::CustomWait { .. })
                && parse_wait(edit.input.read(cx).value().trim()).is_none()
        });
        if refused {
            self.commit_edit(true, window, cx);
            return;
        }
        // What is being typed is saved first, on the step it was typed on.
        self.commit_edit(false, window, cx);
        self.edit = None;
        if keep_focus {
            self.focus_step = Some((schedule_id.to_string(), to));
        }
        self.patch(schedule_id, SchedulePatch::MoveStep { from, to }, cx);
    }

    fn remove_step(
        &mut self,
        schedule_id: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_popover = None;
        self.edit = None;
        let Some(server) = self.server.clone() else {
            return;
        };
        let schedules = self.model.read(cx).schedules_of(&server);
        let before = schedules.and_then(|all| all.iter().find(|one| one.id == schedule_id));
        let back = before.and_then(|before| {
            Some(SchedulePatch::RestoreStep {
                index,
                step: before.steps.get(index)?.clone(),
                on: before.on,
                only_running: before.only_running,
            })
        });
        let Some(back) = back else {
            return;
        };
        if window.last_input_was_keyboard() {
            let steps = before.map_or(0, |before| before.steps.len());
            let of = schedule_id.to_string();
            self.focus_after = Some(match steps {
                0 | 1 => After::Add(of),
                steps => After::Remove(of, index.min(steps - 2)),
            });
        }
        self.patch(schedule_id, SchedulePatch::RemoveStep(index), cx);
        let of = schedule_id.to_string();
        self.say_step_gone(server, of, index + 1, back, window, cx);
    }

    pub(super) fn schedule_body(
        &mut self,
        schedule: &Schedule,
        is_auto: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let sched_id = schedule.id.clone();
        let name = schedule.name.clone();

        // New draft message/command step waiting for its initial text.
        let draft = self.edit.as_ref().and_then(|edit| match &edit.target {
            EditTarget::NewStepText {
                schedule_id,
                is_command,
            } if schedule_id == &sched_id => Some((*is_command, edit.input.clone())),
            _ => None,
        });
        let now = (!cx.reduce_motion()).then(|| cx.background_executor().now());
        let lines: Vec<StepLine> = self
            .steps
            .get(&sched_id)
            .into_iter()
            .flat_map(Lines::all)
            .map(|line| StepLine {
                key: line.key,
                at: line.at,
                born: line.born(now),
            })
            .collect();
        let there = draft.is_some() || lines.iter().any(|line| line.at.is_some());
        let shown = there.then(|| (Rc::new(schedule.clone()), lines, draft));

        let page = cx.entity();
        let written = self.written;
        let of = sched_id.clone();
        let steps = reveal(
            SharedString::from(format!("schedule-steps-{sched_id}")),
            shown,
            move |(schedule, lines, draft), _, _| {
                let count = schedule.steps.len();
                let mut rows: Vec<AnyElement> = lines
                    .into_iter()
                    .map(|line| {
                        let (page, schedule) = (page.clone(), schedule.clone());
                        let shown = line.at.map(|at| (schedule, at));
                        reveal(
                            SharedString::from(format!("step-line-{of}-{}", line.key)),
                            shown,
                            move |(schedule, at), window, cx| {
                                page.update(cx, |page, cx| {
                                    let step = schedule.steps[at].clone();
                                    page.step_row(
                                        &schedule, line.key, at, count, &step, is_auto, window, cx,
                                    )
                                    .into_any_element()
                                })
                            },
                        )
                        .born(line.born)
                        .gap(size::STEP_GAP)
                        .into_any_element()
                    })
                    .collect();
                let schedule_id = schedule.id.clone();
                let name = schedule.name.clone();
                let draft_page = page.clone();
                rows.push(
                    reveal(
                        SharedString::from(format!("step-new-{schedule_id}-{written}")),
                        draft,
                        move |(is_command, input), _, cx| {
                            draft_page.update(cx, |page, cx| {
                                page.draft_step_row(&schedule_id, &name, is_command, input, cx)
                            })
                        },
                    )
                    .gap(size::STEP_GAP)
                    .into_any_element(),
                );
                div().flex().flex_col().gap(size::STEP_GAP).children(rows)
            },
        )
        .gap(size::SCHEDULE_MORE_ABOVE);

        let footer = (!is_auto).then(|| {
            let add_open = self.open_popover == Some(OpenPopover::AddStep(sched_id.clone()));
            let add_trigger = button(
                SharedString::from(format!("schedule-add-step-{sched_id}")),
                "단계 추가",
                BtnStyle::Secondary,
            )
            .icon(IconName::Plus)
            .name(format!("{name}, 단계 추가"));
            let add_id = SharedString::from(format!("schedule-add-step-{sched_id}"));
            let add_focus = keyed_focus(&add_id.into(), window, cx);
            if self.focus_after == Some(After::Add(sched_id.clone())) {
                self.focus_after = None;
                add_focus.focus(window, cx);
            }
            let add_trigger = add_trigger.track_focus(&add_focus);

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
                .child(div().text(text::CAPTION).text_color(color::DIM).child(line(
                    SharedString::from(format!("schedule-only-label-{sched_id}")),
                    "켜져 있을 때만",
                )))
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
            .child(steps)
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
            .child(step_icon_box(step_icon))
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
        key: u64,
        ix: usize,
        count: usize,
        step: &Step,
        is_auto: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let sched_id = schedule.id.clone();
        let name = schedule.name.clone();
        let (step_icon, kind_label) = match step {
            Step::Say { .. } => (IconName::MessageSquare, "메시지"),
            Step::Command { .. } => (IconName::Terminal, "명령어"),
            Step::Wait { .. } => (IconName::Clock, "기다리기"),
            Step::Power { .. } => (IconName::Power, "전원"),
            Step::Backup => (IconName::Archive, "자동 백업"),
        };

        let there = self.steps.get(&sched_id).is_some_and(|lines| {
            let mut all = lines.all().iter();
            all.any(|line| line.key == key && line.at.is_some())
        });
        let row_id = SharedString::from(format!("step-row-{sched_id}-{key}"));
        let row_focus: FocusHandle = keyed_focus(&row_id.clone().into(), window, cx)
            .tab_index(0)
            .tab_stop(!is_auto);
        if there && self.focus_step.as_ref() == Some(&(sched_id.clone(), ix)) {
            self.focus_step = None;
            row_focus.focus(window, cx);
        }
        // Once, when it comes to the row: the wheel is free while it stays.
        // gpui brings its buttons into view by itself, but not such a row.
        let mut reached = false;
        let row_of = SharedString::from(format!("{sched_id}-{key}"));
        if there && row_focus.is_focused(window) {
            let at = (row_of, ix);
            reached = self.row_with_keyboard.as_ref() != Some(&at);
            reached &= window.last_input_was_keyboard();
            self.row_with_keyboard = Some(at);
        } else if let Some((had, _)) = &self.row_with_keyboard
            && *had == row_of
        {
            self.row_with_keyboard = None;
        }
        let scroll = self.scroll.clone();

        let grip: AnyElement = if is_auto {
            div().w(size::STEP_GRIP).flex_none().into_any_element()
        } else {
            let drag = DragStep {
                schedule_id: sched_id.clone(),
                index: ix,
                label: SharedString::from(kind_label),
            };
            div()
                .id(SharedString::from(format!("step-grip-{sched_id}-{key}")))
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
            self.step_value(schedule, key, ix, there, step, window, cx)
        };

        let remove_btn = (!is_auto).then(|| {
            let remove_id = SharedString::from(format!("step-remove-{sched_id}-{key}"));
            let focus = keyed_focus(&remove_id.clone().into(), window, cx);
            if there && self.focus_after == Some(After::Remove(sched_id.clone(), ix)) {
                self.focus_after = None;
                focus.focus(window, cx);
            }
            icon_button(
                remove_id,
                IconName::X,
                &format!("{name}, {}단계 지우기", ix + 1),
            )
            .track_focus(&focus)
            .small()
            .on_click(cx.listener({
                let sched_id = sched_id.clone();
                move |page, _, window, cx| page.remove_step(&sched_id, ix, window, cx)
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
            .on_prepaint(move |bounds, window, _| {
                if reached {
                    bring_into(&scroll, bounds, window);
                }
            })
            .when(!is_auto, |this| {
                this.track_focus(&row_focus)
                    .can_drop(|value, _, _| value.downcast_ref::<DragStep>().is_some())
                    .drag_over::<DragStep>(|style, _, _, _| style.bg(color::RAISED))
                    .on_drop::<DragStep>(cx.listener({
                        let sched_id = sched_id.clone();
                        move |page, dragged: &DragStep, window, cx| {
                            if dragged.schedule_id == sched_id && dragged.index != ix {
                                page.move_step(&sched_id, dragged.index, ix, false, window, cx);
                            }
                        }
                    }))
                    .on_key_down(cx.listener({
                        let sched_id = sched_id.clone();
                        move |page, event: &KeyDownEvent, window, cx| {
                            let m = event.keystroke.modifiers;
                            if !m.alt || m.control || m.shift || m.platform {
                                return;
                            }
                            match event.keystroke.key.as_str() {
                                "up" if ix > 0 => {
                                    cx.stop_propagation();
                                    page.move_step(&sched_id, ix, ix - 1, true, window, cx);
                                }
                                "down" if ix + 1 < count => {
                                    cx.stop_propagation();
                                    page.move_step(&sched_id, ix, ix + 1, true, window, cx);
                                }
                                _ => {}
                            }
                        }
                    }))
            })
            .child(grip)
            .child(step_icon_box(step_icon))
            .child(div().flex_none().text(text::LABEL).child(line(
                SharedString::from(format!("step-kind-{sched_id}-{key}")),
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

    #[allow(clippy::too_many_arguments)]
    fn step_value(
        &mut self,
        schedule: &Schedule,
        key: u64,
        ix: usize,
        // A step that is going is edited by nothing and has no menu.
        there: bool,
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
                    } if there && schedule_id == &sched_id && *index == ix => {
                        Some(edit.input.clone())
                    }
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
                let pill_id = SharedString::from(format!("step-val-{sched_id}-{key}"));
                let pill_focus = keyed_focus(&pill_id.clone().into(), window, cx);
                if there && self.focus_after == Some(After::Value(sched_id.clone(), ix)) {
                    self.focus_after = None;
                    pill_focus.focus(window, cx);
                }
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
                    } if there && schedule_id == &sched_id && *index == ix => {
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
                let pill_id = SharedString::from(format!("step-val-{sched_id}-{key}"));
                let pill_focus = keyed_focus(&pill_id.clone().into(), window, cx);
                if there && self.focus_after == Some(After::Value(sched_id.clone(), ix)) {
                    self.focus_after = None;
                    pill_focus.focus(window, cx);
                }
                let open = there
                    && self.open_popover == Some(OpenPopover::StepValue(sched_id.clone(), ix));
                let trigger = value_pill(pill_id, &pill_focus, aria, shown, window);
                let page_entity = cx.entity().downgrade();
                let pop_sched_id = sched_id.clone();
                Some(
                    popover(
                        SharedString::from(format!("step-wait-pop-{sched_id}-{key}")),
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
                let pill_id = SharedString::from(format!("step-val-{sched_id}-{key}"));
                let pill_focus = keyed_focus(&pill_id.clone().into(), window, cx);
                let open = there
                    && self.open_popover == Some(OpenPopover::StepValue(sched_id.clone(), ix));
                let trigger = value_pill(pill_id, &pill_focus, aria, shown, window);
                let page_entity = cx.entity().downgrade();
                let pop_sched_id = sched_id.clone();
                Some(
                    popover(
                        SharedString::from(format!("step-power-pop-{sched_id}-{key}")),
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

/// Scrolls the list of `scroll` until `bounds` is in it.
fn bring_into(scroll: &ScrollHandle, bounds: Bounds<Pixels>, window: &mut Window) {
    let view = scroll.bounds();
    let below = (bounds.bottom() - view.bottom()).max(Pixels::ZERO);
    let above = (view.top() - bounds.top()).max(Pixels::ZERO);
    if below > Pixels::ZERO || above > Pixels::ZERO {
        let mut offset = scroll.offset();
        offset.y += above - below;
        scroll.set_offset(offset);
        window.refresh();
    }
}

/// Dim whatever it does: the colours of states are kept for states.
fn step_icon_box(step_icon: IconName) -> Div {
    div()
        .size(size::STEP_ICON)
        .flex_none()
        .rounded(radius::CHIP)
        .bg(color::RAISED)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(step_icon, size::ICON, color::DIM))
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
