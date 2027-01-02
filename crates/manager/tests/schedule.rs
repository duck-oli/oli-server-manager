//! The page of schedules: listing, templates, inline editing, time dialog,
//! steps (add, edit, drag & keyboard reorder, remove), switching on/off,
//! running and stopping, revert on save failure, concurrent saves, and keyboard
//! operation.

mod common;

use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, Modifiers, MouseButton, Pixels,
    TestAppContext, VisualTestContext, Window, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    plans::{AUTO_BACKUP, Days, LastRun, Plans, Power, RunResult, Schedule, Step, TimeOfDay, When},
    schedule::{Clock as _, Local, Running, WindowsClock},
};
use mcsm_manager::{
    AppModel, BrokenWhy, Desktop, Notification, Page, ScheduleChange, Template,
    demo::{Call, DemoBackend},
    open_main_window,
};

const OAK: &str = "oak";
const LAB: &str = "lab";

#[derive(Default)]
struct FakeDesktop {
    quits: Cell<usize>,
}

impl Desktop for FakeDesktop {
    fn quit(&self, _: &mut App) {
        self.quits.set(self.quits.get() + 1);
    }

    fn notify(&self, _: Notification) {}

    fn set_live(&self, _: usize) {}

    fn has_tray(&self) -> bool {
        true
    }

    fn minimize(&self, _: &mut Window) {}
}

struct Run {
    backend: Rc<DemoBackend>,
    model: Entity<AppModel>,
    desktop: Rc<FakeDesktop>,
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run {
        backend,
        model,
        desktop,
    };
    let window = run.open(cx);
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    run
}

impl Run {
    fn open(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.read(|cx| self.model.read(cx).window())
            .expect("the window is open")
    }

    fn step<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let window = self.open(cx);
        let result = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        result
    }

    fn click(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .try_find_by_label(name)
                .unwrap_or_else(|| panic!("nothing is called {name}"));
            let id = found.path().last().unwrap().clone();
            window.click(id, cx);
        });
    }

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.step(cx, |window, cx| window.press(key, cx));
    }

    fn type_in(&self, cx: &mut TestAppContext, name: &str, text: &str) {
        self.click(cx, name);
        self.press(cx, "ctrl-a");
        self.press(cx, "backspace");
        let window = self.open(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_input(text);
        cx.run_until_parked();
        self.step(cx, |_, _| ());
    }

    fn type_focused(&self, cx: &mut TestAppContext, text: &str) {
        let window = self.open(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_input(text);
        cx.run_until_parked();
        self.step(cx, |_, _| ());
    }

    fn drag(&self, cx: &mut TestAppContext, from_label: &str, to_label: &str) {
        let (from, to) = self.step(cx, |window, _| {
            let from = window.find_by_label(from_label).bounds().center();
            let to = window.find_by_label(to_label).bounds().center();
            (from, to)
        });
        let window = self.open(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        visual.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        self.step(cx, |_, _| ());
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| window.try_find_by_label(name).is_some())
    }

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    fn checked(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).checked() == Some(true)
        })
    }

    fn expanded(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).expanded() == Some(true)
        })
    }

    fn focused(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).focused() == Some(true)
        })
    }

    fn description(&self, cx: &mut TestAppContext, name: &str) -> Option<String> {
        self.step(cx, |window, _| {
            window.find_by_label(name).description().map(str::to_string)
        })
    }

    fn names(&self, cx: &mut TestAppContext) -> Vec<String> {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            let mut names = Vec::new();
            collect(&a11y_tree(window), &mut names);
            names
        })
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
    }

    fn open_schedules(&self, cx: &mut TestAppContext) {
        self.click(cx, "예약");
        assert_eq!(cx.read(|cx| self.model.read(cx).page()), Page::Schedule);
    }

    /// Tabs until the control named `target` has the focus.
    fn tab_to(&self, cx: &mut TestAppContext, target: &str) {
        for _ in 0..120 {
            self.press(cx, "tab");
            if self.focused(cx, target) {
                return;
            }
        }
        panic!("could not reach {target} with Tab");
    }
}

fn a11y_tree(window: &Window) -> serde_json::Value {
    serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
}

fn collect(value: &serde_json::Value, names: &mut Vec<String>) {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let own = map.get("aria").and_then(|aria| aria.get("label"));
            if let Some(own) = own.and_then(Value::as_str) {
                names.push(own.to_string());
            }
            map.values().for_each(|value| collect(value, names));
        }
        Value::Array(list) => list.iter().for_each(|value| collect(value, names)),
        _ => {}
    }
}

fn today_at(hour: u8, minute: u8) -> SystemTime {
    common::stay_within_a_day();
    let now = SystemTime::now();
    let local = Local {
        hour,
        minute,
        second: 0,
        ..WindowsClock.local(now)
    };
    WindowsClock.system(&local).unwrap_or(now)
}

fn tomorrow_at(hour: u8, minute: u8) -> SystemTime {
    common::stay_within_a_day();
    let day = SystemTime::now() + Duration::from_secs(24 * 3600);
    let local = Local {
        hour,
        minute,
        second: 0,
        ..WindowsClock.local(day)
    };
    WindowsClock.system(&local).unwrap_or(day)
}

#[gpui_kit::test]
fn a_template_makes_the_three_steps(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server(OAK, "참나무 마을");
    let run = launch(cx, backend);
    run.open_schedules(cx);

    assert!(run.shows(cx, "예약이 없습니다"));
    run.click(cx, "예약 추가");
    assert!(run.has(cx, "매일 다시 시작"));
    assert!(run.has(cx, "처음부터 만들기"));
    assert!(run.has(cx, "만들기"));

    // Default choice is "매일 다시 시작".
    run.click(cx, "만들기");
    assert!(run.backend.calls().contains(&Call::ChangeSchedules(
        OAK.into(),
        ScheduleChange::Add(Template::DailyRestart)
    )));
    assert!(run.expanded(cx, "매일 다시 시작, 단계 보기"));
    assert!(run.checked(cx, "매일 다시 시작"));
    assert!(run.shows(cx, "매일 06:00"));
    assert!(run.shows(cx, "5분 뒤 서버를 다시 시작합니다"));
    assert!(run.shows(cx, "5분"));
    assert!(run.shows(cx, "다시 시작"));

    let saved = &run.backend.plans_now(OAK).schedules[0];
    assert_eq!(
        saved.when,
        When::Daily {
            at: TimeOfDay { hour: 6, minute: 0 }
        }
    );
    assert_eq!(
        saved.steps,
        vec![
            Step::Say {
                text: "5분 뒤 서버를 다시 시작합니다".into()
            },
            Step::Wait { seconds: 300 },
            Step::Power {
                action: Power::Restart
            },
        ]
    );
}

#[gpui_kit::test]
fn steps_are_added_edited_moved_and_removed(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server(OAK, "참나무 마을");
    let run = launch(cx, backend);
    run.open_schedules(cx);

    // Create an empty schedule via the templates window.
    run.click(cx, "예약 추가");
    run.click(cx, "처음부터 만들기");
    run.click(cx, "만들기");
    assert!(run.expanded(cx, "새 예약, 단계 보기"));

    // Rename inline with Enter.
    run.click(cx, "새 예약, 이름 바꾸기");
    run.type_in(cx, "새 예약, 이름 입력", "밤 점검");
    run.press(cx, "enter");
    assert_eq!(run.backend.plans_now(OAK).schedules[0].name, "밤 점검");

    // Add Message step, type text, save with Enter.
    run.click(cx, "밤 점검, 단계 추가");
    run.click(cx, "단계 추가, 메시지");
    run.type_focused(cx, "곧 닫습니다");
    run.press(cx, "enter");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps,
        vec![Step::Say {
            text: "곧 닫습니다".into()
        }]
    );

    // Edit the message step in place and save by moving focus away (blur via Tab).
    run.click(cx, "밤 점검, 1단계 메시지: 곧 닫습니다");
    run.type_in(cx, "밤 점검, 1단계 메시지 입력", "1분 뒤 닫습니다");
    run.press(cx, "tab");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[0],
        Step::Say {
            text: "1분 뒤 닫습니다".into()
        }
    );

    // Add Wait step, change via preset list, then via custom input (1s..2h).
    run.click(cx, "밤 점검, 단계 추가");
    run.click(cx, "단계 추가, 기다리기");
    run.click(cx, "밤 점검, 2단계 기다리기: 1분");
    run.click(cx, "10초");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[1],
        Step::Wait { seconds: 10 }
    );
    run.click(cx, "밤 점검, 2단계 기다리기: 10초");
    run.click(cx, "직접 입력");
    // Out-of-range value is refused.
    run.type_in(cx, "밤 점검, 2단계 기다리기 입력", "3시간");
    run.press(cx, "enter");
    assert!(run.shows(cx, "1초에서 2시간 사이로 정하세요."));
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[1],
        Step::Wait { seconds: 10 }
    );
    // Valid custom wait saves.
    run.type_in(cx, "밤 점검, 2단계 기다리기 입력", "90초");
    run.press(cx, "enter");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[1],
        Step::Wait { seconds: 90 }
    );

    // Add Command step, type text, save with Enter.
    run.click(cx, "밤 점검, 단계 추가");
    run.click(cx, "단계 추가, 명령어");
    run.type_focused(cx, "save-all");
    run.press(cx, "enter");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[2],
        Step::Command {
            text: "save-all".into()
        }
    );

    // Add Power step and edit it to Stop.
    run.click(cx, "밤 점검, 단계 추가");
    run.click(cx, "단계 추가, 전원");
    run.click(cx, "밤 점검, 4단계 전원: 다시 시작");
    run.click(cx, "전원, 끄기");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[3],
        Step::Power {
            action: Power::Stop
        }
    );

    // Add Backup step.
    run.click(cx, "밤 점검, 단계 추가");
    run.click(cx, "단계 추가, 자동 백업");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[4],
        Step::Backup
    );

    // Move step 1 (Wait 90s) down to index 2 with keyboard Alt+Down.
    run.tab_to(cx, "밤 점검, 2단계 기다리기");
    run.press(cx, "alt-down");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[1],
        Step::Command {
            text: "save-all".into()
        }
    );
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[2],
        Step::Wait { seconds: 90 }
    );

    // Move it back up with Alt+Up.
    run.press(cx, "alt-up");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[1],
        Step::Wait { seconds: 90 }
    );

    // Move step 0 (Say) onto step 2 (Command) with mouse drag.
    run.drag(cx, "밤 점검, 1단계 순서 바꾸기", "밤 점검, 3단계 명령어");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[0],
        Step::Wait { seconds: 90 }
    );
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[2],
        Step::Say {
            text: "1분 뒤 닫습니다".into()
        }
    );

    // Remove a step.
    run.click(cx, "밤 점검, 1단계 지우기");
    assert_eq!(run.backend.plans_now(OAK).schedules[0].steps.len(), 4);
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[0],
        Step::Command {
            text: "save-all".into()
        }
    );
}

#[gpui_kit::test]
fn a_first_step_that_starts_switches_only_running_off(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let run = launch(cx, backend);
    run.open_schedules(cx);

    // Open "매일 다시 시작" (Say, Wait, Restart; only_running = true).
    run.click(cx, "매일 다시 시작, 단계 보기");
    assert!(run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));

    // Change step 3 from Restart to Start: not first yet, so only_running stays on.
    run.click(cx, "매일 다시 시작, 3단계 전원: 다시 시작");
    run.click(cx, "전원, 켜기");
    assert!(run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));

    // Move step 3 (Start) to step 1 with Alt+Up twice -> switches only_running off.
    run.tab_to(cx, "매일 다시 시작, 3단계 전원");
    run.press(cx, "alt-up");
    assert!(run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));
    run.press(cx, "alt-up");
    assert!(!run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));
    assert!(!run.backend.plans_now(OAK).schedules[0].only_running);
}

#[gpui_kit::test]
fn the_time_is_checked_before_it_is_saved(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let run = launch(cx, backend);
    run.open_schedules(cx);

    let before_calls = run.backend.calls().len();
    run.click(cx, "매일 다시 시작, 매일 06:00");
    assert!(run.shows(cx, "언제"));

    // Invalid time "25:00" is refused before saving.
    run.type_in(cx, "시각", "25:00");
    run.click(cx, "저장");
    assert!(run.shows(cx, "0:00부터 23:59 사이로 정하세요."));
    assert_eq!(run.backend.calls().len(), before_calls);

    // Weekly with no days selected is refused before saving.
    run.type_in(cx, "시각", "07:30");
    run.click(cx, "매주");
    run.click(cx, "저장");
    assert!(run.shows(cx, "요일을 하나 이상 고르세요."));
    assert_eq!(run.backend.calls().len(), before_calls);

    // Monthly with invalid day is refused before saving.
    run.click(cx, "매월");
    run.type_in(cx, "날짜", "32");
    run.click(cx, "저장");
    assert!(run.shows(cx, "1일부터 31일 사이로 고르세요."));
    assert_eq!(run.backend.calls().len(), before_calls);

    // Valid weekly saves and updates the row.
    run.click(cx, "매주");
    run.click(cx, "월");
    run.click(cx, "수");
    run.click(cx, "저장");
    assert!(!run.shows(cx, "요일을 하나 이상 고르세요."));
    assert!(run.shows(cx, "매주 월, 수 07:30"));
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].when,
        When::Weekly {
            days: Days((1 << 0) | (1 << 2)),
            at: TimeOfDay {
                hour: 7,
                minute: 30
            },
        }
    );

    // Automatic backup's time can also be changed via #when.
    run.click(cx, "자동 백업, 3시간마다");
    run.click(cx, "6시간");
    run.click(cx, "저장");
    assert!(run.shows(cx, "6시간마다"));
    assert_eq!(
        run.backend.plans_now(OAK).schedules[1].when,
        When::Every { minutes: 360 }
    );
}

#[gpui_kit::test]
fn running_now_and_stopping(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let run = launch(cx, backend);
    run.open_schedules(cx);

    assert!(run.has(cx, "매일 다시 시작, 바로 실행"));
    assert!(!run.has(cx, "매일 다시 시작, 멈추기"));

    run.click(cx, "매일 다시 시작, 바로 실행");
    run.click(cx, "지금 실행");
    assert!(
        run.backend
            .calls()
            .contains(&Call::RunSchedule(OAK.into(), "daily-restart".into()))
    );
    assert!(run.has(cx, "매일 다시 시작, 멈추기"));
    assert!(!run.has(cx, "매일 다시 시작, 바로 실행"));

    // Waiting step shows countdown in place of the next due time.
    run.backend.set_running_schedules(vec![Running {
        server_id: OAK.into(),
        schedule_id: "daily-restart".into(),
        step: 1,
        doing: Step::Wait { seconds: 300 },
        until: Some(SystemTime::now() + Duration::from_secs(3 * 60 + 12)),
    }]);
    cx.run_until_parked();
    assert!(run.shows(cx, "기다리는 중 3:1"));

    // Restart step shows "다시 시작하는 중".
    run.backend.set_running_schedules(vec![Running {
        server_id: OAK.into(),
        schedule_id: "daily-restart".into(),
        step: 2,
        doing: Step::Power {
            action: Power::Restart,
        },
        until: None,
    }]);
    cx.run_until_parked();
    assert!(run.shows(cx, "다시 시작하는 중"));

    // Backup step shows "백업하는 중".
    run.backend.set_running_schedules(vec![
        Running {
            server_id: OAK.into(),
            schedule_id: "daily-restart".into(),
            step: 2,
            doing: Step::Power {
                action: Power::Restart,
            },
            until: None,
        },
        Running {
            server_id: OAK.into(),
            schedule_id: AUTO_BACKUP.into(),
            step: 0,
            doing: Step::Backup,
            until: None,
        },
    ]);
    cx.run_until_parked();
    assert!(run.shows(cx, "백업하는 중"));

    // Stopping restores the run-now button.
    run.click(cx, "매일 다시 시작, 멈추기");
    assert!(
        run.backend
            .calls()
            .contains(&Call::StopSchedule(OAK.into(), "daily-restart".into()))
    );
    assert!(run.has(cx, "매일 다시 시작, 바로 실행"));
    assert!(!run.has(cx, "매일 다시 시작, 멈추기"));
}

#[gpui_kit::test]
fn an_empty_schedule_cannot_be_switched_on(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server(OAK, "참나무 마을");
    let run = launch(cx, backend);
    run.open_schedules(cx);

    assert!(run.shows(cx, "예약이 없습니다"));
    assert!(run.has(cx, "예약 추가"));

    // Create an empty schedule through the templates window.
    run.click(cx, "예약 추가");
    run.click(cx, "처음부터 만들기");
    run.click(cx, "만들기");
    assert!(run.backend.calls().contains(&Call::ChangeSchedules(
        OAK.into(),
        ScheduleChange::Add(Template::Empty)
    )));
    assert!(!run.shows(cx, "예약이 없습니다"));
    assert!(run.expanded(cx, "새 예약, 단계 보기"));
    assert!(!run.checked(cx, "새 예약"));
    assert!(run.disabled(cx, "새 예약"));
    assert!(run.disabled(cx, "새 예약, 바로 실행"));

    // Clicking the switch does not turn it on.
    run.click(cx, "새 예약");
    assert!(!run.checked(cx, "새 예약"));
    assert!(!run.backend.plans_now(OAK).schedules[0].on);
    // Menu badge stays absent when 0 are switched on.
    let desc = run.description(cx, "예약").unwrap_or_default();
    assert!(!desc.contains('개'), "expected no count badge: {desc}");
}

#[gpui_kit::test]
fn a_change_that_cannot_be_saved_goes_back(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let run = launch(cx, backend);
    run.open_schedules(cx);

    // 1. Switch on/off fails -> reverts.
    assert!(run.checked(cx, "매일 다시 시작"));
    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.click(cx, "매일 다시 시작");
    assert!(run.checked(cx, "매일 다시 시작"));
    assert_eq!(
        run.description(cx, "예약").as_deref(),
        Some("지금 보는 화면, 3개")
    );
    assert!(run.shows(cx, "예약을 저장하지 못했습니다"));
    assert!(run.shows(cx, "디스크에 공간이 부족합니다."));
    run.press(cx, "escape");

    // 2. "켜져 있을 때만" fails -> reverts.
    run.click(cx, "매일 다시 시작, 단계 보기");
    assert!(run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));
    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.click(cx, "매일 다시 시작, 켜져 있을 때만");
    assert!(run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));
    assert!(run.shows(cx, "예약을 저장하지 못했습니다"));
    run.press(cx, "escape");

    // 3. Step edit fails -> reverts.
    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.click(cx, "매일 다시 시작, 2단계 기다리기: 5분");
    run.click(cx, "10초");
    assert!(run.has(cx, "매일 다시 시작, 2단계 기다리기: 5분"));
    assert!(run.shows(cx, "예약을 저장하지 못했습니다"));
    run.press(cx, "escape");

    // 4. Time edit fails -> reverts.
    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.click(cx, "매일 다시 시작, 매일 06:00");
    run.type_in(cx, "시각", "08:00");
    run.click(cx, "저장");
    assert!(run.has(cx, "매일 다시 시작, 매일 06:00"));
    assert!(run.shows(cx, "예약을 저장하지 못했습니다"));
    run.press(cx, "escape");

    // 5. A change made while a save is under way is not lost.
    run.backend.hold_schedule_saves();
    run.click(cx, "매일 다시 시작"); // Save 1: on -> false (held)
    run.click(cx, "매일 다시 시작, 켜져 있을 때만"); // Save 2: only_running -> false (queued)
    assert!(!run.checked(cx, "매일 다시 시작"));
    assert!(!run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));
    run.backend.stop_holding_schedule_saves();
    cx.run_until_parked();
    let saved = &run.backend.plans_now(OAK).schedules[0];
    assert!(!saved.on && !saved.only_running);
}

// The looks of 1.0

#[gpui_kit::test]
fn a_deleted_step_can_be_taken_back(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, "매일 다시 시작, 단계 보기");
    let before = steps_of(&run, 0);

    run.click(cx, "매일 다시 시작, 2단계 지우기");
    assert_eq!(steps_of(&run, 0).len(), 2);
    assert!(run.has(cx, "2단계를 지웠습니다"));
    run.click(cx, "되돌리기");
    assert_eq!(steps_of(&run, 0), before, "as it was, in its place");
    assert!(!run.has(cx, "2단계를 지웠습니다"));
}

/// What went off with a step comes back with it.
#[gpui_kit::test]
fn what_a_deleted_step_switched_off_comes_back(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let mut plans = backend.plans_now(OAK);
    plans.schedules[0].steps = vec![Step::Backup];
    backend.set_plans(OAK, plans);
    let run = launch(cx, backend);
    run.open_schedules(cx);
    run.click(cx, "매일 다시 시작, 단계 보기");

    // The only step: without one nothing can be on.
    run.click(cx, "매일 다시 시작, 1단계 지우기");
    assert!(!run.backend.plans_now(OAK).schedules[0].on);
    run.click(cx, "되돌리기");
    assert!(run.backend.plans_now(OAK).schedules[0].on);
    assert_eq!(steps_of(&run, 0), [Step::Backup]);

    // Before a step that starts the server, which runs also while it is off.
    let mut plans = run.backend.plans_now(OAK);
    plans.schedules[0].steps = vec![
        Step::Backup,
        Step::Power {
            action: Power::Start,
        },
    ];
    plans.schedules[0].only_running = true;
    run.backend.set_plans(OAK, plans);
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.load_schedules(OAK, cx))
    });
    cx.run_until_parked();
    run.click(cx, "매일 다시 시작, 1단계 지우기");
    assert!(!run.backend.plans_now(OAK).schedules[0].only_running);
    run.click(cx, "되돌리기");
    let saved = &run.backend.plans_now(OAK).schedules[0];
    assert!(saved.only_running);
    assert_eq!(saved.steps[0], Step::Backup);
}

/// The place a step would go back to is another one after a further change,
/// and another server is not the one it was taken from.
#[gpui_kit::test]
fn a_further_change_takes_the_way_back_away(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, "매일 다시 시작, 단계 보기");

    run.click(cx, "매일 다시 시작, 2단계 지우기");
    run.click(cx, "매일 다시 시작, 켜져 있을 때만");
    assert!(!run.has(cx, "되돌리기"));

    run.click(cx, "매일 다시 시작, 1단계 지우기");
    cx.update(|cx| run.model.update(cx, |model, cx| model.select(LAB, cx)));
    cx.run_until_parked();
    assert!(!run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn a_step_that_could_not_be_deleted_has_no_way_back(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, "매일 다시 시작, 단계 보기");
    let before = steps_of(&run, 0);
    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.click(cx, "매일 다시 시작, 2단계 지우기");
    assert_eq!(steps_of(&run, 0), before);
    assert!(!run.has(cx, "2단계를 지웠습니다"));
}

/// The name stands at the left of its switch, as everywhere else.
#[gpui_kit::test]
fn only_while_on_is_named_before_its_switch(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, "매일 다시 시작, 단계 보기");
    let (name, switch) = run.step(cx, |window, _| {
        let name = window.find_by_label("켜져 있을 때만").bounds();
        let switch = window.find_by_label("매일 다시 시작, 켜져 있을 때만");
        (name, switch.bounds())
    });
    assert!(name.right() <= switch.left(), "{name:?} {switch:?}");
}

// [바로 실행] of a schedule that turns the server off, or starts it again,
// while someone is on it: the user is asked first.

const RUN_NOW: &str = "매일 다시 시작, 바로 실행";
const ASK_RUN: &str = "매일 다시 시작을 지금 실행할까요?";
const FOUR_ON: &str = "4명이 접속해 있습니다";

fn ran_the_restart() -> Call {
    Call::RunSchedule(OAK.into(), "daily-restart".into())
}

fn set_players(run: &Run, cx: &mut TestAppContext, online: u32) {
    let overview = mcsm_core::metrics::Overview {
        players: mcsm_core::ping::Players {
            online,
            ..Default::default()
        },
        ..Default::default()
    };
    run.backend.set_overview(OAK, overview);
    cx.run_until_parked();
}

fn set_first_steps(run: &Run, cx: &mut TestAppContext, steps: Vec<Step>) {
    let mut plans = run.backend.plans_now(OAK);
    plans.schedules[0].steps = steps;
    run.backend.set_plans(OAK, plans);
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.load_schedules(OAK, cx))
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn running_now_asks_when_that_puts_players_off(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);

    run.click(cx, RUN_NOW);
    assert!(run.has(cx, ASK_RUN));
    assert!(run.shows(cx, FOUR_ON));
    assert_eq!(count(&run, &ran_the_restart()), 0);
    run.click(cx, "취소");
    assert!(!run.has(cx, ASK_RUN));
    assert_eq!(count(&run, &ran_the_restart()), 0);

    run.click(cx, RUN_NOW);
    run.click(cx, "지금 실행");
    assert!(!run.has(cx, ASK_RUN));
    assert_eq!(count(&run, &ran_the_restart()), 1);
}

/// Turning off puts them off as starting again does; nothing else does.
#[gpui_kit::test]
fn running_now_asks_only_for_a_step_that_turns_the_server_off(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    let power = |action| vec![Step::Backup, Step::Power { action }];

    set_first_steps(&run, cx, power(Power::Stop));
    run.click(cx, RUN_NOW);
    assert!(run.has(cx, ASK_RUN));
    run.click(cx, "취소");

    set_first_steps(&run, cx, power(Power::Start));
    run.click(cx, RUN_NOW);
    assert!(!run.has(cx, ASK_RUN));
    assert_eq!(count(&run, &ran_the_restart()), 1);
}

#[gpui_kit::test]
fn running_now_is_at_once_with_nobody_on(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    set_players(&run, cx, 0);
    run.click(cx, RUN_NOW);
    assert!(!run.has(cx, ASK_RUN));
    assert_eq!(count(&run, &ran_the_restart()), 1);
}

/// Its own time can come while the question stands: it runs once.
#[gpui_kit::test]
fn a_schedule_that_began_while_asked_is_not_run_again(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, RUN_NOW);
    run.backend.set_running_schedules(vec![Running {
        server_id: OAK.into(),
        schedule_id: "daily-restart".into(),
        step: 0,
        doing: Step::Wait { seconds: 300 },
        until: None,
    }]);
    cx.run_until_parked();
    run.click(cx, "지금 실행");
    assert_eq!(count(&run, &ran_the_restart()), 0);
}

fn steps_of(run: &Run, schedule: usize) -> Vec<Step> {
    run.backend.plans_now(OAK).schedules[schedule].steps.clone()
}

fn count(run: &Run, call: &Call) -> usize {
    run.backend.calls().iter().filter(|c| *c == call).count()
}

#[gpui_kit::test]
fn what_waits_behind_a_change_that_fails_goes_with_it(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, "매일 다시 시작, 단계 보기");
    let before = steps_of(&run, 0);

    // The message goes below the wait, and then the step that is second on the
    // screen, the message, is removed: in what is saved the second is the wait.
    run.backend.hold_schedule_saves();
    run.tab_to(cx, "매일 다시 시작, 1단계 메시지");
    run.press(cx, "alt-down");
    run.click(cx, "매일 다시 시작, 2단계 지우기");
    run.click(cx, "자동 백업"); // Of another schedule: it stays.
    // Something else was saved meanwhile.
    let mut stored = run.backend.plans_now(OAK);
    stored.schedules[0].name = "밤 다시 시작".into();
    run.backend.set_plans(OAK, stored);

    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.backend.stop_holding_schedule_saves();
    cx.run_until_parked();
    run.step(cx, |_, _| ());
    assert_eq!(steps_of(&run, 0), before, "no step is lost");
    assert!(!run.backend.plans_now(OAK).schedules[1].on);
    let asked = run.backend.calls();
    let saves = asked
        .iter()
        .filter(|call| matches!(call, Call::ChangeSchedules(_, ScheduleChange::Save(_))));
    assert_eq!(saves.count(), 2, "the removal is not even asked for");
    // Told once, and what is saved is shown.
    assert!(run.shows(cx, "예약을 저장하지 못했습니다"));
    run.press(cx, "escape");
    assert!(!run.shows(cx, "예약을 저장하지 못했습니다"));
    assert!(run.has(cx, "밤 다시 시작, 2단계 기다리기: 5분"));
    assert!(!run.checked(cx, "자동 백업"));
}

#[gpui_kit::test]
fn what_is_open_on_a_schedule_whose_changes_are_dropped_is_closed(cx: &mut TestAppContext) {
    let saves = |run: &Run| {
        let asked = run.backend.calls();
        let saves = asked
            .iter()
            .filter(|call| matches!(call, Call::ChangeSchedules(_, ScheduleChange::Save(_))));
        saves.count()
    };
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, "매일 다시 시작, 단계 보기");
    let before = steps_of(&run, 0);

    // The message goes below the wait, and is typed in where it is shown.
    run.backend.hold_schedule_saves();
    run.tab_to(cx, "매일 다시 시작, 1단계 메시지");
    run.press(cx, "alt-down");
    run.click(
        cx,
        "매일 다시 시작, 2단계 메시지: 5분 뒤 서버를 다시 시작합니다",
    );
    run.type_in(
        cx,
        "매일 다시 시작, 2단계 메시지 입력",
        "곧 다시 시작합니다",
    );
    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.backend.stop_holding_schedule_saves();
    cx.run_until_parked();
    run.step(cx, |_, _| ());
    run.press(cx, "escape");
    cx.run_until_parked();
    assert_eq!(saves(&run), 1, "what was typed is not saved");
    assert_eq!(
        steps_of(&run, 0),
        before,
        "nor on the wait, the second again"
    );

    // The same with the choice of how long to wait, which is the first then.
    run.backend.hold_schedule_saves();
    run.tab_to(cx, "매일 다시 시작, 1단계 메시지");
    run.press(cx, "alt-down");
    run.click(cx, "매일 다시 시작, 1단계 기다리기: 5분");
    assert!(run.has(cx, "10초"));
    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.backend.stop_holding_schedule_saves();
    cx.run_until_parked();
    run.step(cx, |_, _| ());
    assert!(!run.has(cx, "10초"), "it would change the message");
}

#[gpui_kit::test]
fn running_now_waits_for_what_is_being_saved(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, "매일 다시 시작, 단계 보기");
    let ran = Call::RunSchedule(OAK.into(), "daily-restart".into());

    run.backend.hold_schedule_saves();
    run.click(cx, "매일 다시 시작, 2단계 기다리기: 5분");
    run.click(cx, "10초");
    run.click(cx, "매일 다시 시작, 바로 실행");
    run.click(cx, "지금 실행");
    assert_eq!(count(&run, &ran), 0, "not with the steps of before");
    run.backend.stop_holding_schedule_saves();
    cx.run_until_parked();
    assert_eq!(steps_of(&run, 0)[1], Step::Wait { seconds: 10 });
    assert_eq!(count(&run, &ran), 1);
    assert_eq!(run.backend.calls().last(), Some(&ran), "after the save");
    run.click(cx, "매일 다시 시작, 멈추기");

    // One that cannot be saved is not run.
    run.backend.hold_schedule_saves();
    run.click(cx, "매일 다시 시작, 켜져 있을 때만");
    run.click(cx, "매일 다시 시작, 바로 실행");
    run.click(cx, "지금 실행");
    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.backend.stop_holding_schedule_saves();
    cx.run_until_parked();
    assert_eq!(count(&run, &ran), 1);
}

#[gpui_kit::test]
fn moving_a_step_with_the_keyboard_saves_its_text_first(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, "매일 다시 시작, 단계 보기");
    run.click(
        cx,
        "매일 다시 시작, 1단계 메시지: 5분 뒤 서버를 다시 시작합니다",
    );
    run.type_in(
        cx,
        "매일 다시 시작, 1단계 메시지 입력",
        "곧 다시 시작합니다",
    );
    run.press(cx, "alt-down");
    assert_eq!(
        steps_of(&run, 0)[..2],
        [
            Step::Wait { seconds: 300 },
            Step::Say {
                text: "곧 다시 시작합니다".into()
            }
        ]
    );
}

#[gpui_kit::test]
fn the_app_leaves_only_once_the_schedules_are_saved(cx: &mut TestAppContext) {
    for fails in [false, true] {
        let backend = DemoBackend::new().with_server(OAK, "참나무 마을");
        let mut plans = DemoBackend::mockup().plans_now(OAK);
        plans.schedules.truncate(1);
        backend.set_plans(OAK, plans);
        let run = launch(cx, backend);
        run.open_schedules(cx);

        run.backend.hold_schedule_saves();
        run.click(cx, "매일 다시 시작");
        let holds = cx.read(|cx| run.model.read(cx).holds_update(cx));
        assert_eq!(holds, Some("잠시 뒤 바꿉니다"));
        run.model.update(cx, |model, cx| model.quit_from_tray(cx));
        cx.run_until_parked();
        assert_eq!(run.desktop.quits.get(), 0, "it is not on the disk yet");

        if fails {
            run.backend
                .fail_next_schedule_change(Error::DiskFull { need: None });
        }
        run.backend.stop_holding_schedule_saves();
        cx.run_until_parked();
        assert_eq!(run.desktop.quits.get(), 1);
        assert_eq!(run.backend.plans_now(OAK).schedules[0].on, fails);
    }
}

#[gpui_kit::test]
fn a_run_is_told_of_by_its_own_steps(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    // The first step on the page is a message: the run is of before an edit.
    run.backend.set_running_schedules(vec![Running {
        server_id: OAK.into(),
        schedule_id: "daily-restart".into(),
        step: 0,
        doing: Step::Power {
            action: Power::Restart,
        },
        until: None,
    }]);
    cx.run_until_parked();
    assert!(run.shows(cx, "다시 시작하는 중"));
}

#[gpui_kit::test]
fn a_run_that_ends_during_a_save_is_read_after_it(cx: &mut TestAppContext) {
    for fails in [false, true] {
        let run = launch(cx, DemoBackend::mockup());
        run.open_schedules(cx);
        run.click(cx, "매일 다시 시작, 바로 실행");
        run.click(cx, "지금 실행");
        run.backend.hold_schedule_saves();
        run.click(cx, "자동 백업");

        // The run ends, and how is written with the schedule.
        let mut stored = run.backend.plans_now(OAK);
        stored.schedules[0].last = Some(LastRun {
            at: today_at(6, 0),
            result: RunResult::Stopped,
        });
        run.backend.set_plans(OAK, stored);
        run.backend.set_running_schedules(Vec::new());
        cx.run_until_parked();

        if fails {
            run.backend
                .fail_next_schedule_change(Error::DiskFull { need: None });
        }
        run.backend.stop_holding_schedule_saves();
        cx.run_until_parked();
        run.step(cx, |_, _| ());
        run.press(cx, "escape");
        assert!(run.shows(cx, "오늘 06:00 멈춤"), "fails: {fails}");
    }
}

#[gpui_kit::test]
fn the_list_menu_count_and_last_results_match_the_brief(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server(OAK, "참나무 마을")
        .with_server(LAB, "모드 실험실");
    let at = today_at(6, 0);
    let plans = Plans {
        schedules: vec![
            Schedule {
                id: "s1".into(),
                name: "매일 다시 시작".into(),
                on: true,
                when: When::Daily {
                    at: TimeOfDay { hour: 6, minute: 0 },
                },
                steps: vec![
                    Step::Say {
                        text: "5분 뒤 서버를 다시 시작합니다".into(),
                    },
                    Step::Wait { seconds: 300 },
                    Step::Power {
                        action: Power::Restart,
                    },
                ],
                only_running: true,
                last: Some(LastRun {
                    at,
                    result: RunResult::Done,
                }),
            },
            Schedule {
                id: "s2".into(),
                name: "꺼짐 건너뛰기".into(),
                on: true,
                when: When::Every { minutes: 180 },
                steps: vec![Step::Command {
                    text: "weather clear".into(),
                }],
                only_running: true,
                last: Some(LastRun {
                    at,
                    result: RunResult::SkippedOff,
                }),
            },
            Schedule {
                id: "s3".into(),
                name: "아무도 없음".into(),
                on: false,
                when: When::Every { minutes: 60 },
                steps: vec![Step::Backup],
                only_running: true,
                last: Some(LastRun {
                    at,
                    result: RunResult::SkippedNobody,
                }),
            },
            Schedule {
                id: "s4".into(),
                name: "늦은 예약".into(),
                on: false,
                when: When::Weekly {
                    days: Days((1 << 4) | (1 << 5)),
                    at: TimeOfDay {
                        hour: 19,
                        minute: 0,
                    },
                },
                steps: vec![Step::Power {
                    action: Power::Start,
                }],
                only_running: false,
                last: Some(LastRun {
                    at,
                    result: RunResult::Missed,
                }),
            },
            Schedule {
                id: "s5".into(),
                name: "멈춘 예약".into(),
                on: false,
                when: When::Monthly {
                    day: 1,
                    at: TimeOfDay { hour: 4, minute: 0 },
                },
                steps: vec![Step::Wait { seconds: 60 }],
                only_running: true,
                last: Some(LastRun {
                    at,
                    result: RunResult::Stopped,
                }),
            },
            Schedule {
                id: "s6".into(),
                name: "실패한 예약".into(),
                on: false,
                when: When::Every { minutes: 30 },
                steps: vec![Step::Power {
                    action: Power::Start,
                }],
                only_running: false,
                last: Some(LastRun {
                    at,
                    result: RunResult::Failed {
                        step: 0,
                        kind: "PortBusy".into(),
                    },
                }),
            },
        ],
        ..Plans::default()
    };
    backend.set_plans(OAK, plans);
    backend.set_schedule_next(OAK, HashMap::from([("s1".into(), tomorrow_at(6, 0))]));
    let run = launch(cx, backend);

    // Menu badge shows 2 switched-on schedules even before opening the page.
    assert_eq!(run.description(cx, "예약").as_deref(), Some("2개"));

    run.open_schedules(cx);
    assert_eq!(
        run.description(cx, "예약").as_deref(),
        Some("지금 보는 화면, 2개")
    );

    // Times, next, and every last-result text from the brief.
    assert!(run.shows(cx, "매일 06:00"));
    assert!(run.shows(cx, "다음 내일 06:00"));
    assert!(run.shows(cx, "오늘 06:00 완료"));
    assert!(run.shows(cx, "3시간마다"));
    assert!(run.shows(cx, "매주 금, 토 19:00"));
    assert!(run.shows(cx, "매월 1일 04:00"));
    assert!(run.shows(cx, "30분마다"));
    assert!(run.shows(cx, "건너뜀, 서버가 꺼져 있음"));
    assert!(run.shows(cx, "건너뜀, 접속한 사람 없음"));
    assert!(run.shows(cx, "늦어서 하지 않음"));
    assert!(run.shows(cx, "멈춤"));
    assert!(run.shows(cx, "실패"));
    assert!(run.shows(cx, "포트 사용 중"));
    // No English error kind leaks to screen.
    assert!(!run.shows(cx, "PortBusy"));

    // Expanding shows the steps.
    run.click(cx, "매일 다시 시작, 단계 보기");
    assert!(run.shows(cx, "메시지"));
    assert!(run.shows(cx, "5분 뒤 서버를 다시 시작합니다"));
    assert!(run.shows(cx, "기다리기"));
    assert!(run.shows(cx, "5분"));
    assert!(run.shows(cx, "전원"));
    assert!(run.shows(cx, "다시 시작"));

    // Switching off updates the menu count; at 0 the badge disappears.
    run.click(cx, "매일 다시 시작");
    assert_eq!(
        run.description(cx, "예약").as_deref(),
        Some("지금 보는 화면, 1개")
    );
    run.click(cx, "꺼짐 건너뛰기");
    assert_eq!(
        run.description(cx, "예약").as_deref(),
        Some("지금 보는 화면")
    );

    // Switching to another server with no schedules shows empty page and no badge.
    run.click(cx, "모드 실험실, 꺼짐");
    assert!(run.shows(cx, "예약이 없습니다"));
    assert_eq!(
        run.description(cx, "예약").as_deref(),
        Some("지금 보는 화면")
    );
}

#[gpui_kit::test]
fn deleting_a_schedule_asks_first_and_removes_it(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let run = launch(cx, backend);
    run.open_schedules(cx);

    assert_eq!(
        run.description(cx, "예약").as_deref(),
        Some("지금 보는 화면, 3개")
    );

    // Open row menu and cancel deletion.
    run.click(cx, "매일 다시 시작, 메뉴");
    run.click(cx, "매일 다시 시작, 지우기");
    assert!(run.shows(cx, "'매일 다시 시작'을 지울까요?"));
    run.click(cx, "취소");
    assert!(run.has(cx, "매일 다시 시작"));

    // Confirm deletion removes the row and updates the menu count.
    run.click(cx, "매일 다시 시작, 메뉴");
    run.click(cx, "매일 다시 시작, 지우기");
    run.click(cx, "지우기");
    assert!(run.backend.calls().contains(&Call::ChangeSchedules(
        OAK.into(),
        ScheduleChange::Delete("daily-restart".into())
    )));
    assert!(!run.has(cx, "매일 다시 시작"));
    assert_eq!(
        run.description(cx, "예약").as_deref(),
        Some("지금 보는 화면, 2개")
    );
}

#[gpui_kit::test]
fn only_running_is_saved_and_absent_on_automatic_backup(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let run = launch(cx, backend);
    run.open_schedules(cx);

    // Normal schedule has the switch and saves it at once.
    run.click(cx, "매일 다시 시작, 단계 보기");
    assert!(run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));
    run.click(cx, "매일 다시 시작, 켜져 있을 때만");
    assert!(!run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));
    assert!(!run.backend.plans_now(OAK).schedules[0].only_running);

    // Automatic backup has no "켜져 있을 때만", no [단계 추가], no name edit, no step edit.
    run.click(cx, "자동 백업, 단계 보기");
    assert!(run.expanded(cx, "자동 백업, 단계 보기"));
    assert!(!run.has(cx, "자동 백업, 켜져 있을 때만"));
    assert!(!run.has(cx, "자동 백업, 단계 추가"));
    assert!(!run.has(cx, "자동 백업, 이름 바꾸기"));
    assert!(!run.has(cx, "자동 백업, 1단계 지우기"));
}

#[gpui_kit::test]
fn everything_works_with_the_keyboard(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let run = launch(cx, backend);

    // Open the schedules page via keyboard.
    run.tab_to(cx, "예약");
    run.press(cx, "enter");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Schedule);

    // Open the templates dialog via keyboard, choose "처음부터 만들기", and cancel with Escape.
    run.tab_to(cx, "예약 추가");
    run.press(cx, "enter");
    assert!(run.has(cx, "만들기"));
    run.press(cx, "escape");
    assert!(!run.has(cx, "만들기"));

    // Open the time dialog via keyboard, change to 일정한 간격, and cancel with Escape.
    run.tab_to(cx, "매일 다시 시작, 매일 06:00");
    run.press(cx, "enter");
    assert!(run.has(cx, "저장"));
    run.tab_to(cx, "매일");
    run.press(cx, "left");
    assert!(run.has(cx, "3시간"));
    run.press(cx, "escape");
    assert!(!run.has(cx, "저장"));

    // Expand a row via keyboard.
    run.tab_to(cx, "매일 다시 시작, 단계 보기");
    run.press(cx, "enter");
    assert!(run.expanded(cx, "매일 다시 시작, 단계 보기"));

    // Reorder steps via keyboard Alt+Down / Alt+Up.
    run.tab_to(cx, "매일 다시 시작, 1단계 메시지");
    run.press(cx, "alt-down");
    assert_eq!(
        run.backend.plans_now(OAK).schedules[0].steps[0],
        Step::Wait { seconds: 300 }
    );
    run.press(cx, "alt-up");
    assert!(matches!(
        run.backend.plans_now(OAK).schedules[0].steps[0],
        Step::Say { .. }
    ));

    // Toggle its switch via keyboard.
    run.tab_to(cx, "매일 다시 시작");
    run.press(cx, "space");
    assert!(!run.checked(cx, "매일 다시 시작"));
    run.press(cx, "space");
    assert!(run.checked(cx, "매일 다시 시작"));

    // Run now and stop via keyboard.
    run.tab_to(cx, "매일 다시 시작, 바로 실행");
    run.press(cx, "enter");
    // Players are on: it is asked, and the keyboard starts at [취소].
    run.press(cx, "tab");
    run.press(cx, "enter");
    assert!(run.has(cx, "매일 다시 시작, 멈추기"));
    run.tab_to(cx, "매일 다시 시작, 멈추기");
    run.press(cx, "enter");
    assert!(run.has(cx, "매일 다시 시작, 바로 실행"));

    // Toggle "켜져 있을 때만" via keyboard.
    run.tab_to(cx, "매일 다시 시작, 켜져 있을 때만");
    run.press(cx, "space");
    assert!(!run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));

    // Open [단계 추가] menu and close with Escape.
    run.tab_to(cx, "매일 다시 시작, 단계 추가");
    run.press(cx, "enter");
    assert!(run.has(cx, "단계 추가, 메시지"));
    run.press(cx, "escape");
    assert!(!run.has(cx, "단계 추가, 메시지"));

    // Open row menu and cancel via Escape.
    run.tab_to(cx, "매일 다시 시작, 메뉴");
    run.press(cx, "enter");
    assert!(run.has(cx, "매일 다시 시작, 지우기"));
    run.press(cx, "escape");
    assert!(!run.has(cx, "매일 다시 시작, 지우기"));

    // Open templates dialog and create "매일 다시 시작" via keyboard.
    run.tab_to(cx, "예약 추가");
    run.press(cx, "enter");
    run.tab_to(cx, "만들기");
    run.press(cx, "enter");
    assert_eq!(run.backend.plans_now(OAK).schedules.len(), 4);
}

#[gpui_kit::test]
fn the_cards_of_schedules_stand_as_far_apart_as_cards_do(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    let gaps = run.step(cx, |window, _| common::card_gaps(window));
    assert!(!gaps.is_empty());
    assert!(
        gaps.iter()
            .all(|gap| *gap == mcsm_ui::tokens::size::CARD_GAP),
        "{gaps:?}"
    );
}

// Movements

/// Lets `ms` of the movements go by, and draws.
fn wait(run: &Run, cx: &mut TestAppContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
    run.step(cx, |_, _| ());
}

/// From here on things move, once what is under way has ended.
fn moving(run: &Run, cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(false));
    wait(run, cx, 400);
}

fn bounds_of(run: &Run, cx: &mut TestAppContext, name: &str) -> Bounds<Pixels> {
    run.step(cx, |window, _| window.find_by_label(name).bounds())
}

/// The top of what has `name`.
fn top_of(run: &Run, cx: &mut TestAppContext, name: &str) -> Pixels {
    bounds_of(run, cx, name).top()
}

/// `act` takes `measure` from where it is to where it ends, by way of the
/// places between.
fn glides(
    run: &Run,
    cx: &mut TestAppContext,
    what: &str,
    measure: impl Fn(&Run, &mut TestAppContext) -> Pixels,
    act: impl FnOnce(&Run, &mut TestAppContext),
) {
    let before = measure(run, cx);
    act(run, cx);
    wait(run, cx, 40);
    let between = measure(run, cx);
    wait(run, cx, 400);
    let end = measure(run, cx);
    assert_ne!(before, end, "{what}: nothing changed");
    let (low, high) = (before.min(end), before.max(end));
    assert!(
        between > low && between < high,
        "{what}: {before:?} {between:?} {end:?}"
    );
}

/// The toggle of the schedule after the first one, which is moved by all that
/// changes the height of the first.
const BELOW: &str = "자동 백업, 단계 보기";
const FIRST: &str = "매일 다시 시작, 단계 보기";

fn open_first(cx: &mut TestAppContext) -> Run {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, FIRST);
    moving(&run, cx);
    run
}

#[gpui_kit::test]
fn a_schedule_opens_and_closes_in_height(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    moving(&run, cx);
    let below = |run: &Run, cx: &mut TestAppContext| top_of(run, cx, BELOW);
    glides(&run, cx, "open", below, |run, cx| run.click(cx, FIRST));
    glides(&run, cx, "close", below, |run, cx| run.click(cx, FIRST));

    // Pressed again on the way, it goes on from where it is.
    run.click(cx, FIRST);
    wait(&run, cx, 40);
    let on_the_way = below(&run, cx);
    run.click(cx, FIRST);
    assert_eq!(below(&run, cx), on_the_way);
}

#[gpui_kit::test]
fn a_step_that_is_put_in_taken_out_or_brought_back_moves_what_is_below(cx: &mut TestAppContext) {
    let run = open_first(cx);
    let below = |run: &Run, cx: &mut TestAppContext| top_of(run, cx, BELOW);
    run.click(cx, "매일 다시 시작, 단계 추가");
    wait(&run, cx, 400);
    glides(&run, cx, "put in", below, |run, cx| {
        run.click(cx, "단계 추가, 기다리기")
    });

    let first_row = "매일 다시 시작, 1단계 메시지";
    let at = top_of(&run, cx, first_row);
    let full = bounds_of(&run, cx, first_row).size.height;
    glides(&run, cx, "taken out", below, |run, cx| {
        run.click(cx, "매일 다시 시작, 1단계 지우기");
        wait(run, cx, 40);
        // It is the first that goes, from where it was, and not the last.
        assert_eq!(top_of(run, cx, first_row), at);
        assert_eq!(bounds_of(run, cx, first_row).size.height, full);
        assert!(top_of(run, cx, "매일 다시 시작, 1단계 기다리기") > at);
    });
    assert!(!run.has(cx, first_row));

    glides(&run, cx, "brought back", below, |run, cx| {
        run.click(cx, "되돌리기")
    });
}

#[gpui_kit::test]
fn the_line_for_a_new_message_opens_and_closes(cx: &mut TestAppContext) {
    let run = open_first(cx);
    let below = |run: &Run, cx: &mut TestAppContext| top_of(run, cx, BELOW);
    run.click(cx, "매일 다시 시작, 단계 추가");
    wait(&run, cx, 400);
    glides(&run, cx, "opens", below, |run, cx| {
        run.click(cx, "단계 추가, 메시지")
    });
    glides(&run, cx, "closes", below, |run, cx| run.press(cx, "escape"));

    // Written and entered, it becomes the step where it is.
    run.click(cx, "매일 다시 시작, 단계 추가");
    wait(&run, cx, 400);
    run.click(cx, "단계 추가, 메시지");
    wait(&run, cx, 400);
    run.type_focused(cx, "곧 닫습니다");
    let open = below(&run, cx);
    run.press(cx, "enter");
    assert_eq!(below(&run, cx), open);
    wait(&run, cx, 40);
    assert_eq!(below(&run, cx), open);
}

#[gpui_kit::test]
fn a_schedule_that_is_added_opens_and_one_that_is_deleted_closes(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    moving(&run, cx);
    let below = |run: &Run, cx: &mut TestAppContext| top_of(run, cx, BELOW);
    run.click(cx, "매일 다시 시작, 메뉴");
    wait(&run, cx, 400);
    run.click(cx, "매일 다시 시작, 지우기");
    wait(&run, cx, 400);
    glides(&run, cx, "deleted", below, |run, cx| {
        run.click(cx, "지우기")
    });
    assert!(!run.has(cx, "매일 다시 시작"));

    run.click(cx, "예약 추가");
    wait(&run, cx, 400);
    run.click(cx, "만들기");
    let added = run
        .backend
        .plans_now(OAK)
        .schedules
        .last()
        .unwrap()
        .id
        .clone();
    let line = format!("schedule-line-{added}");
    let height = |run: &Run, cx: &mut TestAppContext| {
        let line = gpui_kit::SharedString::from(line.clone());
        run.step(cx, |window, _| window.find(line).bounds().size.height)
    };
    wait(&run, cx, 40);
    let between = height(&run, cx);
    wait(&run, cx, 400);
    assert!(between < height(&run, cx), "added: {between:?}");
}

#[gpui_kit::test]
fn what_the_choice_of_when_brings_opens_in_its_window(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, "매일 다시 시작, 매일 06:00");
    moving(&run, cx);
    let height = |run: &Run, cx: &mut TestAppContext| {
        bounds_of(run, cx, "저장").bottom() - top_of(run, cx, "반복")
    };
    glides(&run, cx, "days", height, |run, cx| run.click(cx, "매주"));
    glides(&run, cx, "fault", height, |run, cx| run.click(cx, "저장"));
    glides(&run, cx, "fault gone", height, |run, cx| {
        run.click(cx, "월")
    });
    // One part closes while another opens: on the way it is at neither end.
    for kind in ["매월", "일정한 간격"] {
        run.click(cx, kind);
        wait(&run, cx, 40);
        let between = height(&run, cx);
        wait(&run, cx, 400);
        assert_ne!(between, height(&run, cx), "{kind}");
    }
}

#[gpui_kit::test]
fn nothing_moves_when_the_page_is_first_drawn_or_a_step_is_moved(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    cx.update(|cx| cx.set_reduce_motion(false));
    run.open_schedules(cx);
    let apart =
        |run: &Run, cx: &mut TestAppContext| top_of(run, cx, BELOW) - top_of(run, cx, FIRST);
    let at_first = apart(&run, cx);
    wait(&run, cx, 400);
    assert_eq!(apart(&run, cx), at_first);

    run.click(cx, FIRST);
    wait(&run, cx, 400);
    let below = top_of(&run, cx, BELOW);
    run.tab_to(cx, "매일 다시 시작, 1단계 메시지");
    run.press(cx, "alt-down");
    assert_eq!(top_of(&run, cx, BELOW), below);
    let moved = bounds_of(&run, cx, "매일 다시 시작, 2단계 메시지");
    let other = bounds_of(&run, cx, "매일 다시 시작, 1단계 기다리기");
    assert!(moved.top() > other.bottom());
    assert_eq!(moved.size.height, other.size.height);
    assert!(run.focused(cx, "매일 다시 시작, 2단계 메시지"));
    wait(&run, cx, 400);
    assert_eq!(bounds_of(&run, cx, "매일 다시 시작, 2단계 메시지"), moved);
}

#[gpui_kit::test]
fn the_keyboard_stays_at_the_place_of_a_step_that_was_taken_out(cx: &mut TestAppContext) {
    let run = open_first(cx);
    run.tab_to(cx, "매일 다시 시작, 1단계 지우기");
    run.press(cx, "enter");
    wait(&run, cx, 40);
    // At the step that took its place, not at the one that is going.
    wait(&run, cx, 400);
    assert!(run.focused(cx, "매일 다시 시작, 1단계 지우기"));
}

/// A schedule that starts or ends a run changes what its head says, and nothing
/// in it moves.
#[gpui_kit::test]
fn the_head_of_a_running_schedule_does_not_jump(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    let places = |run: &Run, cx: &mut TestAppContext| {
        ["매일 다시 시작", "매일 다시 시작, 메뉴", BELOW].map(|name| bounds_of(run, cx, name))
    };
    set_players(&run, cx, 0);
    let idle = places(&run, cx);
    run.click(cx, "매일 다시 시작, 바로 실행");
    assert!(run.has(cx, "매일 다시 시작, 멈추기"));
    assert_eq!(places(&run, cx), idle);
}

/// The line the keyboard moves to is brought into sight, however far down.
#[gpui_kit::test]
fn the_line_the_keyboard_reaches_is_brought_into_sight(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    let window = run.open(cx);
    let resize = |cx: &mut TestAppContext, width: f32, height: f32| {
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
    };
    resize(cx, 940., 2000.);
    let names: Vec<String> = run.backend.plans_now(OAK).schedules[..]
        .iter()
        .map(|one| one.name.clone())
        .collect();
    for name in &names {
        run.click(cx, &format!("{name}, 단계 보기"));
    }
    resize(cx, 940., 600.);
    // Each thing the list holds, as the keyboard comes to it, down and up.
    let mut inside: Vec<String> = run.names(cx);
    inside.sort();
    inside.dedup();
    // Those named after their schedule, which are each other's.
    inside.retain(|name| name.contains(", "));
    let mut reached = 0;
    for key in ["tab", "shift-tab"] {
        for _ in 0..50 {
            run.press(cx, key);
            let at = run.step(cx, |window, _| {
                let list = window.find("schedule-list").bounds();
                inside.iter().find_map(|name| {
                    let found = window.try_find_by_label(name)?;
                    let of_list = found.path().contains(&"schedule-list".into());
                    (of_list && found.focused() == Some(true)).then(|| {
                        let at = found.bounds();
                        let seen = at.top() >= list.top() && at.bottom() <= list.bottom();
                        (name.clone(), seen, at, list)
                    })
                })
            });
            if let Some((name, seen, at, list)) = at {
                reached += 1;
                assert!(seen, "{key} {name}: {at:?} in {list:?}");
            }
        }
    }
    assert!(reached > 40, "{reached}");
}

/// Cancelled with Escape, the keyboard is where the editing was begun from.
#[gpui_kit::test]
fn escape_gives_the_keyboard_back_to_what_opened_the_field(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, FIRST);
    let message = "매일 다시 시작, 1단계 메시지: 5분 뒤 서버를 다시 시작합니다";
    for (opens, field) in [
        ("매일 다시 시작, 이름 바꾸기", "매일 다시 시작, 이름 입력"),
        (message, "매일 다시 시작, 1단계 메시지 입력"),
    ] {
        run.tab_to(cx, opens);
        run.press(cx, "enter");
        assert!(run.focused(cx, field), "{field}");
        run.press(cx, "escape");
        assert!(run.focused(cx, opens), "{opens}");
    }

    let wait_ = "매일 다시 시작, 2단계 기다리기: 5분";
    run.tab_to(cx, wait_);
    run.press(cx, "enter");
    run.click(cx, "직접 입력");
    run.press(cx, "escape");
    assert!(run.focused(cx, wait_));

    let add = "매일 다시 시작, 단계 추가";
    run.tab_to(cx, add);
    run.press(cx, "enter");
    run.click(cx, "단계 추가, 메시지");
    run.press(cx, "escape");
    assert!(run.focused(cx, add));
}

#[gpui_kit::test]
fn a_list_that_cannot_be_read_is_asked_for_again_where_that_is_said(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let run = launch(cx, backend);
    run.backend.fail_next_plans(Error::BadPack);
    run.open_schedules(cx);
    assert!(!run.has(cx, FIRST));
    run.click(cx, "다시 확인");
    assert!(run.has(cx, FIRST));
}

/// While the drive of a server hangs the list of the servers is read again and again.
#[gpui_kit::test]
fn schedules_that_are_not_read_yet_are_not_asked_for_beside_it(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.backend.break_server(LAB, BrokenWhy::Hangs);
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    run.open_schedules(cx);
    let again = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
    };
    let read = || run.backend.plans_read();
    let plans = run.backend.plans_now(OAK);
    let on = |cx: &mut TestAppContext| {
        let count = cx.read(|cx| run.model.read(cx).active_schedule_count(OAK));
        count > 0
    };
    assert!(on(cx));
    // What is held is another answer than the one that is shown.
    run.backend.set_plans(OAK, Plans::default());
    let held = run.backend.hold_plans();
    again(cx);
    let asked = read();
    again(cx);
    again(cx);
    assert_eq!(read(), asked, "one is under way");
    // Its answer is not one of before only because time has gone by.
    assert!(on(cx));
    held.send_replace(false);
    cx.run_until_parked();
    assert_eq!(read(), asked);
    assert!(!on(cx), "what was held is shown");

    // A change is asked for once it is answered, and that is what is shown.
    let held = run.backend.hold_plans();
    again(cx);
    let asked = read();
    run.backend.set_plans(OAK, plans);
    for _ in 0..3 {
        cx.update(|cx| {
            run.model
                .update(cx, |model, cx| model.load_schedules(OAK, cx))
        });
    }
    cx.run_until_parked();
    assert_eq!(read(), asked);
    held.send_replace(false);
    cx.run_until_parked();
    assert_eq!(read(), asked + 1);
    assert!(on(cx));
}

#[gpui_kit::test]
fn a_ring_turns_while_the_list_is_read_for_the_first_time(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let held = backend.hold_plans();
    let run = launch(cx, backend);
    run.open_schedules(cx);
    assert!(run.has(cx, "예약을 읽는 중"));
    held.send_replace(false);
    cx.run_until_parked();
    assert!(!run.has(cx, "예약을 읽는 중"));
    assert!(run.has(cx, FIRST));
}

fn value_of(run: &Run, cx: &mut TestAppContext, name: &str) -> String {
    run.step(cx, |window, _| {
        let found = window.find_by_label(name);
        found.value().unwrap_or_default().to_string()
    })
}

#[gpui_kit::test]
fn a_value_that_cannot_be_taken_keeps_its_step_where_it_is(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, FIRST);
    run.click(cx, "매일 다시 시작, 2단계 기다리기: 5분");
    run.click(cx, "직접 입력");
    let field = "매일 다시 시작, 2단계 기다리기 입력";
    run.type_in(cx, field, "3시간");
    let before = steps_of(&run, 0);
    run.press(cx, "alt-up");
    assert_eq!(steps_of(&run, 0), before);
    assert!(run.focused(cx, field));
    assert_eq!(value_of(&run, cx, field), "3시간");
    assert!(run.shows(cx, "1초에서 2시간 사이로 정하세요."));
}

#[gpui_kit::test]
fn the_last_schedule_that_is_deleted_closes_before_the_empty_page(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let mut plans = backend.plans_now(OAK);
    plans.schedules.truncate(1);
    let line = format!("schedule-line-{}", plans.schedules[0].id);
    backend.set_plans(OAK, plans);
    let run = launch(cx, backend);
    run.open_schedules(cx);
    moving(&run, cx);
    let height = |cx: &mut TestAppContext| {
        let line = gpui_kit::SharedString::from(line.clone());
        run.step(cx, |window, _| {
            window
                .try_find(line)
                .map(|found| found.bounds().size.height)
        })
    };
    let full = height(cx).unwrap();
    run.click(cx, "매일 다시 시작, 메뉴");
    wait(&run, cx, 400);
    run.click(cx, "매일 다시 시작, 지우기");
    wait(&run, cx, 400);
    run.click(cx, "지우기");
    wait(&run, cx, 40);
    let between = height(cx).expect("the card is still seen");
    assert!(
        between > px(0.) && between < full,
        "{between:?} of {full:?}"
    );
    wait(&run, cx, 400);
    assert!(run.shows(cx, "예약이 없습니다"));
    assert_eq!(height(cx), None);
}

/// Every server has an automatic backup: that of one is not that of another.
#[gpui_kit::test]
fn what_is_open_on_one_server_does_not_close_on_another(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let mut plans = backend.plans_now(OAK);
    plans.schedules.retain(|one| one.id == AUTO_BACKUP);
    let name = plans.schedules[0].name.clone();
    backend.set_plans(LAB, plans);
    let run = launch(cx, backend);
    run.open_schedules(cx);
    let toggle = format!("{name}, 단계 보기");
    let step = format!("{name}, 1단계 자동 백업");
    let select = |cx: &mut TestAppContext, id: &str| {
        cx.update(|cx| run.model.update(cx, |model, cx| model.select(id, cx)));
        cx.run_until_parked();
        run.step(cx, |_, _| ());
    };
    // Both lists are read before, so that the other one is there at once.
    select(cx, LAB);
    select(cx, OAK);
    run.click(cx, &toggle);
    assert!(run.has(cx, &step));
    moving(&run, cx);
    select(cx, LAB);
    assert!(!run.expanded(cx, &toggle));
    assert!(
        !run.has(cx, &step),
        "nothing of the other server closes here"
    );
}

#[gpui_kit::test]
fn a_row_that_gets_the_keyboard_again_is_brought_into_sight_again(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    let window = run.open(cx);
    let resize = |cx: &mut TestAppContext, height: f32| {
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(940.), px(height)));
        cx.run_until_parked();
    };
    resize(cx, 2000.);
    let names: Vec<String> = run.backend.plans_now(OAK).schedules[..]
        .iter()
        .map(|one| one.name.clone())
        .collect();
    for name in &names {
        run.click(cx, &format!("{name}, 단계 보기"));
    }
    resize(cx, 600.);
    let row = format!("{}, 1단계 전원", names[names.len() - 1]);
    let in_sight = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            let list = window.find("schedule-list").bounds();
            let at = window.find_by_label(&row).bounds();
            at.top() >= list.top() && at.bottom() <= list.bottom()
        })
    };
    run.tab_to(cx, &row);
    assert!(in_sight(cx));
    run.press(cx, "tab");
    let wheel = |cx: &mut TestAppContext| {
        run.step(cx, |window, cx| {
            let delta = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(2000.)));
            window.scroll("schedule-list", delta, cx);
        });
    };
    wheel(cx);
    assert!(!in_sight(cx), "the wheel took it out of sight");
    run.press(cx, "shift-tab");
    assert!(run.focused(cx, &row));
    assert!(in_sight(cx));
    // While the keyboard stays, the wheel is free.
    wheel(cx);
    assert!(!in_sight(cx));
}

#[gpui_kit::test]
fn enter_leaves_the_keyboard_where_the_field_was(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    run.click(cx, FIRST);

    run.tab_to(cx, "매일 다시 시작, 이름 바꾸기");
    run.press(cx, "enter");
    run.type_focused(cx, " 둘");
    run.press(cx, "enter");
    let name = run.backend.plans_now(OAK).schedules[0].name.clone();
    assert!(run.focused(cx, &format!("{name}, 이름 바꾸기")));
    assert!(!run.has(cx, &format!("{name}, 이름 입력")));

    let message = format!("{name}, 1단계 메시지: 5분 뒤 서버를 다시 시작합니다");
    run.tab_to(cx, &message);
    run.press(cx, "enter");
    run.press(cx, "enter");
    assert!(run.focused(cx, &message));

    let wait_ = format!("{name}, 2단계 기다리기: 5분");
    run.tab_to(cx, &wait_);
    run.press(cx, "enter");
    run.click(cx, "직접 입력");
    run.press(cx, "enter");
    assert!(run.focused(cx, &wait_));

    let add = format!("{name}, 단계 추가");
    run.tab_to(cx, &add);
    run.press(cx, "enter");
    run.click(cx, "단계 추가, 메시지");
    run.type_focused(cx, "곧 닫습니다");
    run.press(cx, "enter");
    assert!(run.focused(cx, &format!("{name}, 4단계 메시지")));

    // Nothing written: back to where it was begun.
    run.tab_to(cx, &add);
    run.press(cx, "enter");
    run.click(cx, "단계 추가, 메시지");
    run.press(cx, "enter");
    assert!(run.focused(cx, &add));
}

#[gpui_kit::test]
fn the_keyboard_stays_on_running_and_stopping(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.open_schedules(cx);
    set_players(&run, cx, 0);
    let (play, stop) = ("매일 다시 시작, 바로 실행", "매일 다시 시작, 멈추기");
    run.tab_to(cx, play);
    run.press(cx, "enter");
    assert!(run.focused(cx, stop));
    run.press(cx, "enter");
    assert!(run.focused(cx, play));
}

// Rest

/// No page looks each second whether there is something for it to do: only the one that
/// is seen, and only while what it shows goes on by itself.
#[gpui_kit::test]
fn an_app_in_which_nothing_happens_is_hardly_woken(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server(OAK, "참나무 마을");
    let run = launch(cx, backend);
    run.open_schedules(cx);
    let wakes = common::timers_in_a_minute(cx);
    // Who came is read every five seconds.
    assert!(wakes <= 20, "{wakes} wakes");
    run.backend.set_running_schedules(vec![Running {
        server_id: OAK.into(),
        schedule_id: "daily-restart".into(),
        step: 1,
        doing: Step::Wait { seconds: 300 },
        until: Some(SystemTime::now() + Duration::from_secs(3 * 60 + 12)),
    }]);
    let waits = common::timers_in_a_minute(cx);
    assert!(
        waits >= 60,
        "how long it takes is written each second: {waits}, {wakes} before"
    );
}
