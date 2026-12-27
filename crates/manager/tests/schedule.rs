//! The page of schedules: listing, switching on/off, running and stopping,
//! expanding steps, adding an empty schedule, deleting, and keyboard operation.

use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    plans::{AUTO_BACKUP, Days, LastRun, Plans, Power, RunResult, Schedule, Step, TimeOfDay, When},
    schedule::{Clock as _, Local, Running, WindowsClock},
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Page, ScheduleChange, Template,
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
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop, cx);
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run { backend, model };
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
        for _ in 0..80 {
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
fn running_now_and_stopping(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let run = launch(cx, backend);
    run.open_schedules(cx);

    assert!(run.has(cx, "매일 다시 시작, 바로 실행"));
    assert!(!run.has(cx, "매일 다시 시작, 멈추기"));

    run.click(cx, "매일 다시 시작, 바로 실행");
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
        until: Some(SystemTime::now() + Duration::from_secs(3 * 60 + 12)),
    }]);
    cx.run_until_parked();
    assert!(run.shows(cx, "기다리는 중 3:1"));

    // Restart step shows "다시 시작하는 중".
    run.backend.set_running_schedules(vec![Running {
        server_id: OAK.into(),
        schedule_id: "daily-restart".into(),
        step: 2,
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
            until: None,
        },
        Running {
            server_id: OAK.into(),
            schedule_id: AUTO_BACKUP.into(),
            step: 0,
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

    // Clicking [예약 추가] adds an empty schedule that comes opened and switched off.
    run.click(cx, "예약 추가");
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

    assert!(run.checked(cx, "매일 다시 시작"));
    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.click(cx, "매일 다시 시작");

    // Reverted back to on, menu still counts 3, and failure is told in Korean.
    assert!(run.checked(cx, "매일 다시 시작"));
    assert_eq!(
        run.description(cx, "예약").as_deref(),
        Some("지금 보는 화면, 3개")
    );
    assert!(run.shows(cx, "예약을 저장하지 못했습니다"));
    assert!(run.shows(cx, "디스크에 공간이 부족합니다."));
    run.press(cx, "escape");

    // Same for "켜져 있을 때만" inside an opened row.
    run.click(cx, "매일 다시 시작, 단계 보기");
    assert!(run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));
    run.backend
        .fail_next_schedule_change(Error::DiskFull { need: None });
    run.click(cx, "매일 다시 시작, 켜져 있을 때만");
    assert!(run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));
    assert!(run.shows(cx, "예약을 저장하지 못했습니다"));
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

    // Automatic backup has no "켜져 있을 때만" switch.
    run.click(cx, "자동 백업, 단계 보기");
    assert!(run.expanded(cx, "자동 백업, 단계 보기"));
    assert!(!run.has(cx, "자동 백업, 켜져 있을 때만"));
}

#[gpui_kit::test]
fn everything_works_with_the_keyboard(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    let run = launch(cx, backend);

    // Open the schedules page via keyboard.
    run.tab_to(cx, "예약");
    run.press(cx, "enter");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Schedule);

    // Expand a row via keyboard.
    run.tab_to(cx, "매일 다시 시작, 단계 보기");
    run.press(cx, "enter");
    assert!(run.expanded(cx, "매일 다시 시작, 단계 보기"));

    // Toggle its switch via keyboard.
    run.tab_to(cx, "매일 다시 시작");
    run.press(cx, "space");
    assert!(!run.checked(cx, "매일 다시 시작"));
    run.press(cx, "space");
    assert!(run.checked(cx, "매일 다시 시작"));

    // Run now and stop via keyboard.
    run.tab_to(cx, "매일 다시 시작, 바로 실행");
    run.press(cx, "enter");
    assert!(run.has(cx, "매일 다시 시작, 멈추기"));
    run.tab_to(cx, "매일 다시 시작, 멈추기");
    run.press(cx, "enter");
    assert!(run.has(cx, "매일 다시 시작, 바로 실행"));

    // Toggle "켜져 있을 때만" via keyboard.
    run.tab_to(cx, "매일 다시 시작, 켜져 있을 때만");
    run.press(cx, "space");
    assert!(!run.checked(cx, "매일 다시 시작, 켜져 있을 때만"));

    // Open row menu and cancel via Escape.
    run.tab_to(cx, "매일 다시 시작, 메뉴");
    run.press(cx, "enter");
    assert!(run.has(cx, "매일 다시 시작, 지우기"));
    run.press(cx, "escape");
    assert!(!run.has(cx, "매일 다시 시작, 지우기"));

    // Add an empty schedule via keyboard.
    run.tab_to(cx, "예약 추가");
    run.press(cx, "enter");
    assert!(run.expanded(cx, "새 예약, 단계 보기"));
}
