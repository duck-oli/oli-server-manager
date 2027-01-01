//! Java and the cache in folders the user chose: told if they are not there, and moved
//! from the settings of the app.

use std::{cell::Cell, path::PathBuf, rc::Rc, time::SystemTime};

use gpui_kit::{
    App, AppContext as _, Entity, PathPromptOptions, TestAppContext, VisualTestContext, Window, px,
    size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::plans::Step;
use mcsm_core::schedule::Running;
use mcsm_core::{
    Error,
    backup::{BackupJob, Stage, Work},
    jobs::JobState,
    places::Kind,
    run::RunState,
};
use mcsm_manager::{
    AppModel, Desktop, KeptIn, Notification, Page, Part,
    demo::{Call, DemoBackend},
    open_main_window,
};

const OAK: &str = "oak";
const CHANGE: &str = "Java 폴더 바꾸기";
const MOVES: &str = "바꾸면 받아 둔 것을 옮기고 구동기를 다시 켭니다";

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
    // Tall, so that what is clicked is among what is drawn.
    let window = cx.read(|cx| model.read(cx).window()).unwrap();
    let tall = size(px(1100.), px(1600.));
    VisualTestContext::from_window(window, cx).simulate_resize(tall);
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

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| !window.find_all_by_label(name).is_empty())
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

    /// Closes the dialog, which has its button called like that of the window.
    fn close_dialog(&self, cx: &mut TestAppContext) {
        self.step(cx, |window, cx| {
            let found = window.find_all_by_label("닫기");
            let of_dialog = |path: &str| path.contains("dialog-");
            let button = found
                .iter()
                .find(|found| of_dialog(&format!("{:?}", found.path())));
            let id = button.unwrap().path().last().unwrap().clone();
            window.click(id, cx);
        });
    }

    fn open(&self, cx: &mut TestAppContext, page: Page) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.open(page, cx)));
        cx.run_until_parked();
    }

    /// The part of the app's settings that has the folders.
    fn open_settings(&self, cx: &mut TestAppContext) {
        self.open(cx, Page::AppSettings);
        cx.update(|cx| {
            let model = &self.model;
            model.update(cx, |model, cx| model.show_part(Part::Java, cx));
        });
        cx.run_until_parked();
    }

    fn pick(&self, cx: &mut TestAppContext, dir: &str) {
        self.click(cx, CHANGE);
        cx.simulate_path_prompt_response(|options: &PathPromptOptions| {
            assert!(options.directories && !options.files && !options.multiple);
            Some(vec![PathBuf::from(dir)])
        });
        cx.run_until_parked();
    }

    fn moves(&self) -> Vec<Call> {
        let mut calls = self.backend.calls();
        calls.retain(|call| matches!(call, Call::MovePlace(..) | Call::ArmRestart));
        calls
    }
}

fn demo() -> DemoBackend {
    DemoBackend::new().with_server(OAK, "참나무 마을")
}

#[gpui_kit::test]
fn a_folder_is_moved_and_the_app_starts_again(cx: &mut TestAppContext) {
    let run = launch(cx, demo());
    run.open_settings(cx);
    // Without the name of the user, which they did not choose to show.
    assert!(run.has(cx, r"%LOCALAPPDATA%\mc-server-manager"));
    assert!(run.has(cx, MOVES));
    run.backend.hold_move();
    run.pick(cx, r"D:\내 게임");
    let moved = Call::MovePlace(Kind::Java, r"D:\내 게임".into());
    assert_eq!(run.moves(), std::slice::from_ref(&moved));
    // Meanwhile nothing else is offered, and the app goes on.
    assert!(run.has(cx, "Java 폴더를 옮기는 중"));
    assert!(!run.has(cx, "서버 추가") && !run.has(cx, CHANGE));
    assert_eq!(run.desktop.0.get(), 0);

    run.backend.release_move();
    cx.run_until_parked();
    assert_eq!(run.moves(), [moved, Call::ArmRestart]);
    assert_eq!(run.desktop.0.get(), 1);
    assert!(run.has(cx, "구동기를 다시 켜는 중"));
}

#[gpui_kit::test]
fn a_move_that_fails_is_told_and_the_app_goes_on(cx: &mut TestAppContext) {
    let run = launch(cx, demo());
    run.open_settings(cx);
    run.backend.fail_next_move(Error::DiskFull { need: None });
    run.pick(cx, r"D:\a");
    assert!(run.has(cx, "폴더를 바꾸지 못했습니다"));
    assert!(run.has(cx, "디스크에 공간이 부족합니다."));
    assert_eq!(run.moves().len(), 1);
    assert_eq!(run.desktop.0.get(), 0);
    assert!(cx.read(|cx| run.model.read(cx).holds_places(cx).is_none()));
}

#[gpui_kit::test]
fn while_a_server_gets_another_core_the_folders_stay(cx: &mut TestAppContext) {
    let run = launch(cx, demo());
    run.open_settings(cx);
    // Already while the core is fetched: into the cache, with the Java there.
    run.backend.set_backup_jobs(vec![BackupJob {
        id: 7,
        server_id: OAK.to_string(),
        work: Work::Core,
        stage: Stage::Fetching,
        done: 0,
        total: None,
        state: JobState::Active,
    }]);
    cx.run_until_parked();
    assert!(
        run.has(cx, "코어 바꾸기가 끝나면 바꿀 수 있습니다"),
        "{:?}",
        cx.read(|cx| run.model.read(cx).holds_places(cx))
    );
}

#[gpui_kit::test]
fn while_a_server_runs_the_folders_stay(cx: &mut TestAppContext) {
    let run = launch(cx, demo());
    run.open_settings(cx);
    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Running { since });
    cx.run_until_parked();
    assert!(run.has(cx, "서버를 모두 끄면 바꿀 수 있습니다"));
    run.click(cx, CHANGE);
    assert!(!cx.did_prompt_for_paths());
    // One that was started while the folder was picked counts too.
    cx.update(|cx| {
        run.model.update(cx, |model, cx| {
            model.move_place(Kind::Cache, r"D:\a".into(), cx);
        });
    });
    assert_eq!(run.moves(), []);

    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    assert!(run.has(cx, MOVES));
}

#[gpui_kit::test]
fn a_folder_that_is_not_there_is_told_at_the_start(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::away_mockup());
    assert!(run.has(cx, "지금은 서버를 켤 수 없습니다"));
    // Both in one, as the same helps against both.
    assert!(run.has(
        cx,
        "Java 폴더를 찾을 수 없습니다. 캐시 폴더를 찾을 수 없습니다."
    ));
    run.close_dialog(cx);
    run.open_settings(cx);
    assert!(run.has(cx, r"D:\게임\자바"));
    // It is looked at again whenever the page is opened.
    let back = KeptIn {
        chosen: Some(r"D:\게임".into()),
        wrong: None,
    };
    run.backend.set_kept([back.clone(), back]);
    run.open(cx, Page::Overview);
    run.open_settings(cx);
    assert!(run.has(cx, MOVES));
}

/// A schedule may start a server, and so does the app after a crash.
#[gpui_kit::test]
fn while_a_schedule_goes_on_the_folders_stay(cx: &mut TestAppContext) {
    let run = launch(cx, demo());
    run.open_settings(cx);
    let held = |cx: &mut TestAppContext| cx.read(|cx| run.model.read(cx).holds_places(cx));
    run.backend.set_running_schedules(vec![Running {
        server_id: OAK.to_string(),
        schedule_id: "s".to_string(),
        step: 0,
        doing: Step::Backup,
        until: None,
    }]);
    assert_eq!(held(cx), Some("예약이 끝나면 바꿀 수 있습니다"));
    run.backend.set_running_schedules(Vec::new());
    run.backend.set_reviving(true);
    assert_eq!(held(cx), Some("서버를 모두 끄면 바꿀 수 있습니다"));
    run.backend.set_reviving(false);
    assert_eq!(held(cx), None);
}
