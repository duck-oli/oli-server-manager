//! A new version of the app, from the dot on the rail to the end of this one.

use std::{cell::Cell, path::PathBuf, rc::Rc, time::Duration, time::SystemTime};

use gpui_kit::{
    App, AppContext as _, Entity, TestAppContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    backup::{BackupJob, Stage, Work},
    install::Step,
    jobs::{JobState, JobView},
    run::RunState,
    schedule::Running,
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Page, Part, Update,
    demo::{Call, DemoBackend},
    open_main_window,
    update::{Origin, has_come_up},
};

const OAK: &str = "oak";
const DOT: &str = "구동기 설정, 새 버전 있음";
const NEW: &str = "0.2.0";
const MB: u64 = 1024 * 1024;

#[derive(Default)]
struct Ended(Cell<u32>);

impl Desktop for Ended {
    fn quit(&self, _: &mut App) {
        self.0.set(self.0.get() + 1);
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
    desktop: Rc<Ended>,
    model: Entity<AppModel>,
}

fn with_update() -> DemoBackend {
    let backend = DemoBackend::new().with_server(OAK, "참나무 마을");
    backend.set_update(Some(NEW));
    backend
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(Ended::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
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
    fn step<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let window = cx.read(|cx| self.model.read(cx).window()).unwrap();
        let result = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    /// Chooses the part of the app's settings that is about the versions.
    fn about(&self, cx: &mut TestAppContext) {
        cx.update(|cx| {
            let model = &self.model;
            model.update(cx, |model, cx| model.show_part(Part::About, cx));
        });
        cx.run_until_parked();
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| window.try_find_by_label(name).is_some())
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

    fn state(&self, cx: &mut TestAppContext) -> Update {
        cx.read(|cx| self.model.read(cx).update_state().clone())
    }

    fn open(&self, cx: &mut TestAppContext, page: Page) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.open(page, cx)));
        cx.run_until_parked();
    }

    fn pass(&self, cx: &mut TestAppContext, time: Duration) {
        // The clock of the tests runs one timer at a time.
        for _ in 0..time.as_millis() / 500 {
            cx.executor().advance_clock(Duration::from_millis(500));
            cx.run_until_parked();
        }
    }

    fn count(&self, call: &Call) -> usize {
        let calls = self.backend.calls();
        calls.iter().filter(|other| *other == call).count()
    }

    /// Whether the app has ended for the new version, exactly once.
    fn left(&self) -> bool {
        let armed = self.count(&Call::ArmUpdate(NEW.into()));
        assert_eq!(self.desktop.0.get() as usize, armed);
        assert!(armed <= 1);
        armed == 1
    }
}

fn running() -> RunState {
    RunState::Running {
        since: SystemTime::now(),
    }
}

const LONG: Duration = Duration::from_secs(10);

#[gpui_kit::test]
fn a_new_version_is_shown_and_only_taken_when_the_user_says_so(cx: &mut TestAppContext) {
    let run = launch(cx, with_update());
    assert!(run.has(cx, DOT));
    run.pass(cx, LONG);
    assert_eq!(run.count(&Call::FetchUpdate(NEW.into())), 0);

    run.click(cx, DOT);
    assert!(run.has(cx, "새 버전 0.2.0이 나왔습니다"));
    run.click(cx, "업데이트");
    assert_eq!(run.count(&Call::FetchUpdate(NEW.into())), 1);
    assert!(!run.left(), "it is looked at for a while first");
    assert!(run.has(cx, "곧 구동기를 다시 켭니다"));
    assert!(!run.has(cx, DOT));
    run.pass(cx, LONG);
    assert!(run.left());
    assert!(run.has(cx, "새 버전으로 바꾸는 중"));
    assert!(run.has(cx, "곧 구동기가 다시 켜집니다."));
}

#[gpui_kit::test]
fn without_a_new_version_nothing_is_said(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    assert!(run.has(cx, "구동기 설정"));
    run.click(cx, "구동기 설정");
    run.about(cx);
    assert!(run.has(cx, "가장 새 버전입니다"));
    // One comes out while the app runs.
    run.backend.set_update(Some(NEW));
    cx.executor().advance_clock(Duration::from_secs(24 * 3600));
    cx.run_until_parked();
    assert!(run.has(cx, DOT));
}

#[gpui_kit::test]
fn only_the_user_is_told_that_looking_did_not_work(cx: &mut TestAppContext) {
    let backend = DemoBackend::new();
    backend.fail_next_look(Error::Offline);
    let run = launch(cx, backend);
    assert_eq!(run.state(cx), Update::Unknown);
    run.click(cx, "구동기 설정");
    run.about(cx);
    run.backend.fail_next_look(Error::Offline);
    run.click(cx, "지금 확인");
    assert!(matches!(run.state(cx), Update::NotFound(_)));
    run.click(cx, "지금 확인");
    assert_eq!(run.state(cx), Update::Newest);

    // What is known is not forgotten because of the network.
    run.backend.set_update(Some(NEW));
    run.click(cx, "지금 확인");
    run.backend.fail_next_look(Error::Offline);
    cx.executor().advance_clock(Duration::from_secs(24 * 3600));
    cx.run_until_parked();
    assert!(run.has(cx, DOT));
}

#[gpui_kit::test]
fn a_server_that_runs_is_waited_for_and_never_stopped(cx: &mut TestAppContext) {
    let run = launch(cx, with_update());
    run.backend.set_state(OAK, running());
    cx.run_until_parked();
    run.click(cx, DOT);
    run.click(cx, "업데이트");
    run.pass(cx, LONG);
    assert!(!run.left());
    assert!(run.has(cx, "서버가 모두 꺼지면 바꿉니다"));

    // Off for a moment, as in a restart.
    run.backend.set_state(OAK, RunState::Stopped);
    run.pass(cx, Duration::from_secs(1));
    run.backend.set_state(
        OAK,
        RunState::Starting {
            since: SystemTime::now(),
        },
    );
    run.pass(cx, LONG);
    assert!(!run.left());

    run.backend.set_state(OAK, RunState::Stopped);
    run.pass(cx, LONG);
    assert!(run.left());
    assert_eq!(run.count(&Call::Stop(OAK.into())), 0);
    assert_eq!(run.count(&Call::StopAll), 0);
}

#[gpui_kit::test]
fn a_server_an_earlier_run_left_is_waited_for_with_the_friends_on_it(cx: &mut TestAppContext) {
    let run = launch(cx, with_update());
    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Left { since });
    run.backend.set_playing(1);
    cx.run_until_parked();
    run.click(cx, DOT);
    run.click(cx, "업데이트");
    run.pass(cx, LONG);
    assert!(!run.left());
    assert!(run.has(cx, "서버가 모두 꺼지면 바꿉니다"));

    run.backend.set_playing(0);
    run.backend.set_state(OAK, RunState::Stopped);
    run.pass(cx, LONG);
    assert!(run.left());
}

#[gpui_kit::test]
fn what_the_user_is_at_is_waited_for(cx: &mut TestAppContext) {
    let run = launch(cx, with_update());
    run.click(cx, DOT);
    run.click(cx, "업데이트");
    for page in [
        Page::Files,
        Page::Settings,
        Page::AddServer,
        // Their windows hold what is typed and chosen.
        Page::Content,
        Page::Users,
        Page::Connection,
    ] {
        run.open(cx, page);
        run.pass(cx, LONG);
        assert!(!run.left(), "{page:?}");
    }
    run.open(cx, Page::Overview);
    run.backend.set_jobs(vec![JobView {
        id: 1,
        title: "새 서버".into(),
        step: Step::Download,
        done: 0,
        total: None,
        state: JobState::Active,
        server_id: None,
        warnings: Vec::new(),
    }]);
    run.pass(cx, LONG);
    assert!(!run.left(), "a download");
    run.backend.set_jobs(Vec::new());
    // A server that was begun on a page that is left again.
    let form = cx.read(|cx| run.model.read(cx).add_form().clone());
    cx.update(|cx| form.update(cx, |form, cx| form.set_name("새 서버", cx)));
    run.pass(cx, LONG);
    assert!(!run.left(), "a server that is not made yet");
    cx.update(|cx| form.update(cx, |form, cx| form.set_name("", cx)));
    run.pass(cx, LONG);
    assert!(run.left());
}

#[gpui_kit::test]
fn an_update_waits_for_backups_and_schedules(cx: &mut TestAppContext) {
    let run = launch(cx, with_update());
    run.backend.set_backup_jobs(vec![BackupJob {
        id: 1,
        server_id: OAK.into(),
        work: Work::Restore,
        stage: Stage::Swapping,
        done: 0,
        total: None,
        state: JobState::Active,
    }]);
    run.backend.set_running_schedules(vec![Running {
        server_id: OAK.into(),
        schedule_id: "daily".into(),
        step: 1,
        doing: mcsm_core::plans::Step::Wait { seconds: 300 },
        until: Some(SystemTime::now() + Duration::from_secs(300)),
    }]);
    run.click(cx, DOT);
    run.click(cx, "업데이트");
    run.pass(cx, LONG);
    assert!(!run.left());
    assert!(run.has(cx, "백업이 끝나면 바꿉니다"));

    run.backend.set_backup_jobs(Vec::new());
    run.pass(cx, LONG);
    assert!(!run.left(), "a schedule is being done");
    assert!(run.has(cx, "예약이 끝나면 바꿉니다"));

    run.backend.set_running_schedules(Vec::new());
    run.backend.set_schedule_due(true);
    run.pass(cx, LONG);
    assert!(!run.left(), "a schedule is due soon");
    assert!(run.has(cx, "예약이 끝나면 바꿉니다"));

    run.backend.set_schedule_due(false);
    run.backend.set_schedule_due_now(true);
    run.pass(cx, LONG);
    assert!(!run.left(), "one is due by the clock as it is now");

    run.backend.set_schedule_due_now(false);
    run.backend.set_reviving(true);
    run.pass(cx, LONG);
    assert!(!run.left(), "a server that crashed is started again soon");
    assert!(run.has(cx, "서버가 모두 꺼지면 바꿉니다"));

    run.backend.set_reviving(false);
    run.pass(cx, LONG);
    assert!(run.left());
}

#[gpui_kit::test]
fn waiting_and_fetching_can_be_called_off(cx: &mut TestAppContext) {
    let backend = with_update();
    backend.hold_fetch(0);
    let run = launch(cx, backend);
    run.click(cx, DOT);
    run.click(cx, "업데이트");
    run.backend.fetched(22 * MB);
    cx.run_until_parked();
    assert!(run.has(cx, "22 MB / 55 MB"));
    run.click(cx, "업데이트 취소");
    assert_eq!(run.count(&Call::CancelUpdate), 1);
    assert!(matches!(run.state(cx), Update::There(_)));
    // What arrives after that changes nothing.
    run.backend.release_fetch();
    run.pass(cx, LONG);
    assert!(!run.left());
    assert!(matches!(run.state(cx), Update::There(_)));

    run.backend.set_state(OAK, running());
    cx.run_until_parked();
    run.click(cx, "업데이트");
    assert!(matches!(run.state(cx), Update::Waiting(_)));
    run.click(cx, "업데이트 취소");
    run.backend.set_state(OAK, RunState::Stopped);
    run.pass(cx, LONG);
    assert!(!run.left());
}

#[gpui_kit::test]
fn a_version_that_cannot_be_fetched_can_be_tried_again(cx: &mut TestAppContext) {
    let backend = with_update();
    backend.fail_next_fetch(Error::Io {
        path: PathBuf::from("app.exe.update-new"),
        source: std::io::ErrorKind::PermissionDenied.into(),
    });
    let run = launch(cx, backend);
    run.click(cx, DOT);
    run.click(cx, "업데이트");
    assert!(run.has(cx, "새 버전 0.2.0을 받지 못했습니다"));
    assert!(run.has(
        cx,
        "구동기가 있는 폴더에 쓸 수 없습니다. 구동기 파일을 문서나 바탕 화면 같은 폴더로 옮긴 뒤 다시 켜서 해보세요."
    ));
    run.pass(cx, LONG);
    assert!(!run.left());
    run.click(cx, "다시 시도");
    run.pass(cx, LONG);
    assert!(run.left());
}

/// Windows starts it into the tray, where there may be no window for days.
#[gpui_kit::test]
fn a_start_into_the_tray_has_come_up_without_a_window(cx: &mut TestAppContext) {
    cx.update(mcsm_ui::init);
    let model = cx.update(|cx| {
        let backend = Rc::new(DemoBackend::new());
        let model = AppModel::launch(backend, Rc::new(Ended::default()), cx);
        model.update(cx, |model, cx| model.started_hidden(cx));
        model
    });
    cx.run_until_parked();

    cx.update(|cx| assert!(has_come_up(model.read(cx))));
}

/// Without an icon to come back with, a start into the tray opens a window after
/// all: until that is there, nothing has come up.
#[gpui_kit::test]
fn a_start_that_got_no_icon_has_come_up_only_with_its_window(cx: &mut TestAppContext) {
    cx.update(mcsm_ui::init);
    let model = cx.update(|cx| {
        let backend = Rc::new(DemoBackend::new());
        AppModel::launch(backend, Rc::new(Ended::default()), cx)
    });
    cx.run_until_parked();
    cx.update(|cx| assert!(!has_come_up(model.read(cx))));

    cx.update(|cx| open_main_window(&model, cx));
    cx.run_until_parked();
    cx.update(|cx| assert!(has_come_up(model.read(cx))));
}

#[gpui_kit::test]
fn a_start_after_an_update_says_how_it_went(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    let tell = |cx: &mut TestAppContext, origin| {
        cx.update(|cx| {
            run.model
                .update(cx, |model, cx| model.started_as(origin, cx))
        });
        cx.run_until_parked();
    };
    tell(cx, Origin::Updated(1));
    run.click(cx, "구동기 설정");
    run.about(cx);
    assert!(run.has(cx, "새 버전으로 바꿨습니다. 가장 새 버전입니다"));
    tell(cx, Origin::Failed);
    assert!(run.has(cx, "업데이트하지 못했습니다"));
}

/// A name can be written beside the tile of a server and in its row.
#[gpui_kit::test]
fn a_name_that_is_written_is_waited_for(cx: &mut TestAppContext) {
    for part in ["server-oak", "home-row-oak"] {
        let run = launch(cx, with_update());
        run.click(cx, DOT);
        run.click(cx, "업데이트");
        run.open(cx, Page::Home);
        run.step(cx, |window, cx| window.right_click(part, cx));
        run.click(cx, "이름 바꾸기");
        run.step(cx, |window, cx| window.input("새 이름", cx));
        run.pass(cx, LONG);
        assert!(!run.left(), "{part}");
        run.step(cx, |window, cx| window.press("enter", cx));
        run.pass(cx, LONG);
        assert!(run.left(), "{part}");
        assert_eq!(cx.read(|cx| run.model.read(cx).name_of(OAK)), "새 이름");
    }
}

/// A notice with a way back that another takes the place of at once.
fn offer_for_a_moment(run: &Run, cx: &mut TestAppContext) {
    run.step(cx, |window, cx| {
        let notice = mcsm_ui::toast("삭제했습니다");
        notice.action("되돌리기", |_, _| {}).show(window, cx);
        mcsm_ui::toast("저장했습니다").show(window, cx);
    });
}

/// None of the looks sees it, and the quiet before it does not count.
#[gpui_kit::test]
fn what_begins_and_ends_between_two_looks_is_waited_for(cx: &mut TestAppContext) {
    for by_name in [true, false] {
        let run = launch(cx, with_update());
        run.click(cx, DOT);
        run.click(cx, "업데이트");
        run.open(cx, Page::Home);
        run.pass(cx, Duration::from_secs(2));
        if by_name {
            run.step(cx, |window, cx| window.right_click("home-row-oak", cx));
            run.click(cx, "이름 바꾸기");
            run.step(cx, |window, cx| window.input("새 이름", cx));
            run.step(cx, |window, cx| window.press("enter", cx));
        } else {
            offer_for_a_moment(&run, cx);
        }
        run.pass(cx, Duration::from_secs(2));
        assert!(!run.left(), "{by_name}");
        run.pass(cx, LONG);
        assert!(run.left(), "{by_name}");
    }
}

#[gpui_kit::test]
fn what_begins_and_ends_while_the_schedules_are_asked_is_waited_for(cx: &mut TestAppContext) {
    let run = launch(cx, with_update());
    let asked = run.backend.hold_schedule_due_now();
    run.click(cx, DOT);
    run.click(cx, "업데이트");
    run.open(cx, Page::Home);
    run.pass(cx, LONG);
    assert!(!run.left());
    assert!(!asked.is_closed(), "they are asked");
    offer_for_a_moment(&run, cx);
    asked.send(()).unwrap();
    cx.run_until_parked();
    assert!(!run.left());
    run.pass(cx, LONG);
    assert!(run.left());
}

/// It goes by itself, and is waited for no longer then.
#[gpui_kit::test]
fn a_way_back_that_a_notice_offers_is_waited_for(cx: &mut TestAppContext) {
    let run = launch(cx, with_update());
    run.click(cx, DOT);
    run.click(cx, "업데이트");
    run.open(cx, Page::Home);
    run.step(cx, |window, cx| {
        let notice = mcsm_ui::toast("삭제했습니다");
        notice.action("되돌리기", |_, _| {}).show(window, cx);
    });
    run.pass(cx, Duration::from_secs(5));
    assert!(!run.left());
    run.pass(cx, Duration::from_secs(5));
    assert!(run.left());
}

/// Whatever is typed or chosen in a window of the app would go with it.
#[gpui_kit::test]
fn the_app_does_not_end_for_its_update_while_a_window_of_it_is_open(cx: &mut TestAppContext) {
    for page in [Page::Home, Page::Schedule, Page::Backup] {
        let run = launch(cx, with_update());
        run.click(cx, DOT);
        run.click(cx, "업데이트");
        run.open(cx, page);
        run.step(cx, |window, cx| {
            mcsm_ui::dialog("언제").cancel_first().open(window, cx)
        });
        run.pass(cx, LONG);
        assert!(!run.left(), "{page:?}");
        let held = cx.read(|cx| run.model.read(cx).holds_update(cx));
        assert_eq!(held, Some("열린 창을 닫으면 바꿉니다"), "{page:?}");

        run.click(cx, "취소");
        run.pass(cx, LONG);
        assert!(run.left(), "{page:?}");
    }
}
