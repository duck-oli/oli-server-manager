//! Schedules as the app goes about them, apart from their page: what closing the
//! window leads to while there are some, and what is told when one fails.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::SystemTime,
};

use gpui_kit::{App, AppContext as _, Entity, TestAppContext, Window};
use mcsm_core::store::CloseBehavior;
use mcsm_core::{
    plans::{LastRun, Plans, Power, RunResult, Schedule, Step, TimeOfDay, When},
    schedule::Told,
};
use mcsm_manager::{
    AppModel, CloseAction, Desktop, Notification, Question, demo::DemoBackend, on_close,
    open_main_window,
};

const OAK: &str = "oak";

#[derive(Default)]
struct FakeDesktop {
    quits: Cell<usize>,
    notices: RefCell<Vec<Notification>>,
}

impl Desktop for FakeDesktop {
    fn quit(&self, _: &mut App) {
        self.quits.set(self.quits.get() + 1);
    }

    fn notify(&self, notice: Notification) {
        self.notices.borrow_mut().push(notice);
    }

    fn set_live(&self, _: usize) {}

    fn has_tray(&self) -> bool {
        true
    }

    fn minimize(&self, _: &mut Window) {}
}

struct Run {
    backend: Rc<DemoBackend>,
    desktop: Rc<FakeDesktop>,
    model: Entity<AppModel>,
}

fn launch(cx: &mut TestAppContext) -> Run {
    launch_with(cx, DemoBackend::new().with_server(OAK, "참나무 마을"))
}

fn launch_with(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(mcsm_manager::Page::Overview, cx));
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    Run {
        backend,
        desktop,
        model,
    }
}

impl Run {
    fn has_window(&self, cx: &mut TestAppContext) -> bool {
        cx.read(|cx| self.model.read(cx).window()).is_some()
    }

    fn close(&self, cx: &mut TestAppContext) {
        let window = cx.read(|cx| self.model.read(cx).window()).unwrap();
        cx.update_window(window, |_, window, cx| {
            self.model
                .update(cx, |model, cx| model.close_requested(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn show(&self, cx: &mut TestAppContext) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.show_window(cx)));
        cx.run_until_parked();
    }

    fn notices(&self) -> Vec<Notification> {
        self.desktop.notices.borrow().clone()
    }

    /// All that waits to be told, each with its title and what it says.
    fn told(&self, cx: &mut TestAppContext) -> Vec<(String, String)> {
        let mut told = Vec::new();
        loop {
            let next = cx.update(|cx| {
                self.model.update(cx, |model, cx| {
                    let (number, question) = model.question()?;
                    let Question::Failed { title, notices } = question else {
                        panic!("{question:?}");
                    };
                    let said = (title.clone(), notices[0].what.clone());
                    model.answer(number, false, cx);
                    Some(said)
                })
            });
            match next {
                Some(said) => told.push(said),
                None => return told,
            }
        }
    }

    fn tell(&self, cx: &mut TestAppContext, told: Told) {
        self.backend.tell(told);
        cx.run_until_parked();
    }
}

/// A schedule that ended like this the last time.
fn schedule(id: &str, name: &str, steps: Vec<Step>, result: RunResult) -> Schedule {
    Schedule {
        id: id.to_string(),
        name: name.to_string(),
        on: true,
        when: When::Daily {
            at: TimeOfDay { hour: 6, minute: 0 },
        },
        steps,
        only_running: false,
        last: Some(LastRun {
            at: SystemTime::now(),
            result,
        }),
    }
}

fn failed(server: &str, schedule: &str) -> Told {
    Told::Failed {
        server_id: server.to_string(),
        schedule_id: schedule.to_string(),
    }
}

#[gpui_kit::test]
fn closing_the_window_stays_for_a_schedule_that_starts_a_server(cx: &mut TestAppContext) {
    let run = launch(cx);
    run.backend.set_schedules_keep_app(true);
    run.close(cx);
    assert!(!run.has_window(cx));
    assert_eq!(run.desktop.quits.get(), 0, "no server is on, and it stays");
    assert_eq!(run.notices(), [Notification::StaysForSchedules]);
    // It is said once.
    run.show(cx);
    run.close(cx);
    assert_eq!(run.desktop.quits.get(), 0);
    assert_eq!(run.notices().len(), 1);

    // Without such a schedule the app ends with its window.
    run.show(cx);
    run.backend.set_schedules_keep_app(false);
    run.close(cx);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_schedule_that_failed_is_told_with_its_step(cx: &mut TestAppContext) {
    let run = launch(cx);
    let start = Step::Power {
        action: Power::Start,
    };
    let port_busy = RunResult::Failed {
        step: 1,
        kind: "PortBusy".to_string(),
    };
    let no_world = RunResult::Failed {
        step: 0,
        kind: "NoWorld".to_string(),
    };
    run.backend.set_plans(
        OAK,
        Plans {
            schedules: vec![
                schedule(
                    "evening",
                    "저녁에 켜기",
                    vec![Step::Wait { seconds: 5 }, start],
                    port_busy,
                ),
                schedule("nightly", "밤 백업", vec![Step::Backup], no_world),
            ],
            ..Plans::default()
        },
    );
    run.tell(cx, failed(OAK, "evening"));
    assert_eq!(
        run.told(cx),
        [(
            "'참나무 마을'의 예약이 실패했습니다".to_string(),
            "'저녁에 켜기' 2단계: 포트 사용 중".to_string()
        )]
    );
    // A backup that fails is told of as one, and not twice.
    run.tell(cx, failed(OAK, "nightly"));
    assert_eq!(run.told(cx), []);
    // One that was deleted since.
    run.tell(cx, failed(OAK, "gone"));
    assert_eq!(run.told(cx).len(), 1);

    run.tell(
        cx,
        Told::CrashLoop {
            server_id: OAK.to_string(),
        },
    );
    assert_eq!(
        run.told(cx),
        [(
            "'참나무 마을' 서버가 계속 비정상 종료됩니다".to_string(),
            "10분 안에 세 번 꺼져 다시 켜지 않았습니다.".to_string()
        )]
    );
    assert!(
        run.notices().is_empty(),
        "the window was there for all of it"
    );
}

#[gpui_kit::test]
fn a_server_that_is_not_started_after_a_crash_is_told_with_the_reason(cx: &mut TestAppContext) {
    let run = launch(cx);
    let title = "'참나무 마을' 서버를 다시 켜지 못했습니다";
    let not_revived = |kind: &str| Told::NotRevived {
        server_id: OAK.to_string(),
        kind: kind.to_string(),
    };
    for (kind, why) in [
        ("LowMemory", "메모리 부족"),
        ("PortBusy", "포트 사용 중"),
        ("NotRunning", "켜는 중 비정상 종료"),
        ("RestoreUnfinished", "되살리기가 끝나지 않음"),
        ("NameUnkept", "백업할 수 없는 이름이 있음"),
        ("NamesAlike", "같은 이름으로 다뤄지는 파일이 있음"),
    ] {
        run.tell(cx, not_revived(kind));
        assert_eq!(run.told(cx), [(title.to_string(), why.to_string())]);
    }
    assert!(run.notices().is_empty());

    run.backend.set_schedules_keep_app(true);
    run.close(cx);
    run.tell(cx, not_revived("LowMemory"));
    assert_eq!(run.notices()[1..], [Notification::NotRevived]);
}

#[gpui_kit::test]
fn without_a_window_a_schedule_that_failed_is_told_beside_the_icon(cx: &mut TestAppContext) {
    let run = launch(cx);
    run.backend.set_schedules_keep_app(true);
    run.close(cx);
    run.tell(cx, failed(OAK, "gone"));
    run.tell(
        cx,
        Told::CrashLoop {
            server_id: OAK.to_string(),
        },
    );
    assert!(!run.has_window(cx));
    assert_eq!(
        run.notices()[1..],
        [Notification::ScheduleFailed, Notification::CrashLoop]
    );
    // Both wait for the window.
    run.show(cx);
    assert_eq!(run.told(cx).len(), 2);
}

#[gpui_kit::test]
fn with_downloads_too_the_app_stays_for_a_schedule(cx: &mut TestAppContext) {
    let stays = CloseAction::HideToTray { notify: false };
    for behavior in [CloseBehavior::Background, CloseBehavior::StopServers] {
        assert_eq!(on_close(behavior, 0, 1, true, true), stays);
    }
    // No server is on and something is downloaded: closing does not even ask.
    let run = launch(cx);
    run.backend.set_schedules_keep_app(true);
    run.model.update(cx, |model, cx| {
        model.change_settings(|settings| settings.close = CloseBehavior::StopServers, cx);
    });
    cx.run_until_parked();
    let mut job = DemoBackend::mockup().jobs_now().remove(0);
    job.server_id = None;
    run.backend.set_jobs(vec![job]);
    cx.run_until_parked();
    run.close(cx);
    assert!(!run.has_window(cx));
    assert_eq!(run.desktop.quits.get(), 0);
    assert!(cx.read(|cx| run.model.read(cx).question().is_none()));
}

#[gpui_kit::test]
fn the_app_leaves_only_when_the_backend_has_no_backup_in_hand(cx: &mut TestAppContext) {
    let run = launch(cx);
    // One was asked for and has not begun: it is on no list yet.
    run.backend.set_backup_work(1);
    cx.run_until_parked();
    let holds = cx.read(|cx| run.model.read(cx).holds_update(cx));
    assert_eq!(holds, Some("백업이 끝나면 바꿉니다"));
    run.model.update(cx, |model, cx| model.quit_from_tray(cx));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0);

    run.backend.set_backup_work(0);
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_recovery_that_broke_off_as_a_whole_names_no_server(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server(OAK, "참나무 마을");
    let broke_off = mcsm_core::Error::RestoreUnfinished(String::new());
    backend.set_recovered(vec![(String::new(), Err(broke_off))]);
    let run = launch_with(cx, backend);
    let told = run.told(cx);
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].0, "백업을 되살리다 멈췄습니다");
}
