//! Dialogs of the schedules page: adding from templates (`#add`) and setting
//! when a schedule runs (`#when`).

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, InteractiveElement as _,
    IntoElement as _, ParentElement as _, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Toggled, Window, base::Button, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::plans::{Days, Schedule, TimeOfDay, When};
use mcsm_ui::{
    BtnStyle, InputState, Surface, dialog, focus_mark, keyed_focus, number_input, radio_rows,
    segmented, text_input,
    tokens::{StyledText as _, color, radius, size, text},
};

use crate::{app::schedule::SchedulePatch, backend::Template};

use super::{
    SchedulePage,
    text::{WEEKDAYS, format_clock, parse_clock},
};

const INTERVALS: [u32; 6] = [15, 30, 60, 180, 360, 720];
const INTERVAL_LABELS: [&str; 6] = ["15분", "30분", "1시간", "3시간", "6시간", "12시간"];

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

impl SchedulePage {
    pub(super) fn open_add_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn open_when_dialog(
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
