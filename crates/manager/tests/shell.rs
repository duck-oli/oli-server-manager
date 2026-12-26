//! The window of the app against a backend that only remembers what it was
//! asked. Nothing here touches the disk, the network or a server.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    config::ParseError,
    files::LockReason,
    install::{InstallWarning, Step},
    jobs::{JobState, JobView},
    model::JavaVendor,
    run::{Orphan, Problem, RunState, StartError},
    store::{AppSettings, CloseBehavior},
};
use mcsm_manager::{
    AppModel, CloseAction, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    explain, explain_broken, explain_problem, explain_start, explain_warning, on_close,
    open_main_window,
};
use mcsm_ui::Dot;

const OAK: &str = "oak";
const LAB: &str = "lab";
const BUILD: &str = "build";

#[derive(Default)]
struct FakeDesktop {
    quits: Cell<usize>,
    notices: RefCell<Vec<Notification>>,
    live: Cell<usize>,
}

impl Desktop for FakeDesktop {
    fn quit(&self, _: &mut App) {
        self.quits.set(self.quits.get() + 1);
    }

    fn notify(&self, notice: Notification) {
        self.notices.borrow_mut().push(notice);
    }

    fn set_live(&self, servers: usize) {
        self.live.set(servers);
    }
}

struct Run {
    backend: Rc<DemoBackend>,
    desktop: Rc<FakeDesktop>,
    model: Entity<AppModel>,
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    launch_on(cx, Rc::new(backend))
}

fn launch_on(cx: &mut TestAppContext, backend: Rc<DemoBackend>) -> Run {
    cx.update(mcsm_ui::init);
    // Nothing moves, so that a frame shows the end of every change.
    cx.update(|cx| cx.set_reduce_motion(true));
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run {
        backend,
        desktop,
        model,
    };
    if let Some(window) = run.window(cx) {
        cx.update_window(window, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
    }
    run
}

impl Run {
    fn window(&self, cx: &mut TestAppContext) -> Option<AnyWindowHandle> {
        let window = cx.read(|cx| self.model.read(cx).window());
        window.filter(|window| cx.windows().contains(window))
    }

    fn open(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        self.window(cx).expect("the window is open")
    }

    /// Runs `f` on a freshly drawn frame, then lets deferred work finish.
    fn step<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let window = self.open(cx);
        let result = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        if self.window(cx).is_some() {
            cx.update_window(window, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
        result
    }

    /// Presses the one element with this accessible name.
    fn click(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .try_find_by_label(name)
                .unwrap_or_else(|| panic!("nothing is called {name}"));
            let id = found.path().last().unwrap().clone();
            window.click(id, cx);
        });
    }

    fn click_id(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |window, cx| window.click(id, cx));
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| window.try_find_by_label(name).is_some())
    }

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    /// Every accessible name on the screen.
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

    /// Whether some name on the screen contains `text`.
    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
    }

    /// The close button. The test platform cannot be asked through the window
    /// for a close that removes the window, so this asks the model as the
    /// window does; `stop_then_quit_shows_progress` goes through the window.
    fn close(&self, cx: &mut TestAppContext) {
        let window = self.open(cx);
        cx.update_window(window, |_, window, cx| {
            self.model
                .update(cx, |model, cx| model.close_requested(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// The close that Windows asks the window for.
    fn close_by_windows(&self, cx: &mut TestAppContext) {
        let window = self.open(cx);
        let allowed = VisualTestContext::from_window(window, cx).simulate_close();
        assert!(!allowed, "the model does what closing means");
        cx.run_until_parked();
    }

    fn set_state(&self, cx: &mut TestAppContext, id: &str, state: RunState) {
        self.backend.set_state(id, state);
        cx.run_until_parked();
    }

    fn set_jobs(&self, cx: &mut TestAppContext, jobs: Vec<JobView>) {
        self.backend.set_jobs(jobs);
        cx.run_until_parked();
    }

    fn calls(&self) -> Vec<Call> {
        self.backend.calls()
    }

    fn count(&self, call: &Call) -> usize {
        self.calls().iter().filter(|other| *other == call).count()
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

fn running() -> RunState {
    RunState::Running {
        since: SystemTime::now() - Duration::from_secs(3 * 3600 + 12 * 60),
    }
}

fn stopping(overdue: bool) -> RunState {
    RunState::Stopping {
        since: SystemTime::UNIX_EPOCH,
        overdue,
    }
}

/// The servers of the mockup, all stopped.
fn three() -> DemoBackend {
    DemoBackend::new()
        .with_server(OAK, "참나무 마을")
        .with_server(LAB, "모드 실험실")
        .with_server(BUILD, "건축 서버")
}

fn close_stops_servers(backend: &DemoBackend) {
    backend.set_settings(AppSettings {
        close: CloseBehavior::StopServers,
        ..backend.settings_now()
    });
}

fn job(id: u64, title: &str, state: JobState) -> JobView {
    JobView {
        id,
        title: title.to_string(),
        step: Step::Download,
        done: 33 * 1024 * 1024,
        total: Some(53 * 1024 * 1024),
        state,
        server_id: None,
        warnings: Vec::new(),
    }
}

fn downloading(id: u64, title: &str) -> JobView {
    job(id, title, JobState::Active)
}

// What the brief names

#[test]
fn closing_the_window() {
    use {CloseAction::*, CloseBehavior::*};
    assert_eq!(
        on_close(Background, 1, 0, false),
        HideToTray { notify: true }
    );
    assert_eq!(
        on_close(Background, 2, 0, true),
        HideToTray { notify: false }
    );
    assert_eq!(
        on_close(Background, 0, 1, true),
        HideToTray { notify: false }
    ); // finish the download first
    assert_eq!(on_close(StopServers, 1, 0, false), StopThenQuit);
    assert_eq!(on_close(StopServers, 1, 1, false), AskCancelDownloads);
    assert_eq!(on_close(StopServers, 0, 1, false), AskCancelDownloads);
    for b in [Background, StopServers] {
        assert_eq!(on_close(b, 0, 0, false), Quit);
    }
    // There is no server to say anything about.
    assert_eq!(
        on_close(Background, 0, 1, false),
        HideToTray { notify: false }
    );
}

#[test]
fn port_message_matches_design() {
    let n = explain_problem(&Problem::PortBusy { port: 25565 });
    assert_eq!(n.what, "25565 포트를 다른 프로그램이 쓰고 있습니다.");
    assert_eq!(n.fix, "그 프로그램을 끄거나 설정에서 포트를 바꾸세요.");
}

const SECRET: &str = r"C:\Users\hong-gildong\MinecraftServers";

fn every_error() -> Vec<Error> {
    let path = || PathBuf::from(SECRET);
    let name = || "world".to_string();
    let io = |kind| Error::Io {
        path: path(),
        source: std::io::Error::new(kind, format!("os error in {SECRET}")),
    };
    vec![
        Error::MissingEnv("USERPROFILE"),
        io(std::io::ErrorKind::PermissionDenied),
        io(std::io::ErrorKind::NotFound),
        io(std::io::ErrorKind::StorageFull),
        io(std::io::ErrorKind::Other),
        Error::Json {
            path: path(),
            source: serde_json::from_str::<u8>("x").unwrap_err(),
        },
        Error::ChangedOnDisk(path()),
        Error::Parse {
            file: "config/paper-global.yml".into(),
            source: ParseError {
                line: 3,
                message: "bad indent".into(),
            },
        },
        Error::BadValue {
            key: "server-port".into(),
            reason: "it is no number",
        },
        Error::UnknownServer(name()),
        Error::AlreadyListed(name()),
        Error::Nested {
            dir: path(),
            listed: path(),
        },
        Error::ConfigExists(path()),
        Error::Busy(name()),
        Error::AlreadyRunning(name()),
        Error::NotRunning(name()),
        Error::CommandsWaiting(name()),
        Error::ConsoleClosed(name()),
        Error::Trash {
            path: path(),
            reason: format!("os error in {SECRET}"),
        },
        Error::Offline,
        Error::HttpStatus(503),
        Error::Request(format!("bad URL {SECRET}")),
        Error::HashMismatch {
            file: "server.jar".into(),
        },
        Error::DiskFull {
            need: Some(60 * 1024 * 1024),
        },
        Error::DiskFull { need: None },
        Error::Cancelled,
        Error::UnknownVersion("26.4.1".into()),
        Error::UnknownBuild {
            game: "26.4.1".into(),
            build: "90".into(),
        },
        Error::NoBuild("26.4.1".into()),
        Error::BadAnswer {
            url: "https://example.com".into(),
            reason: "no list".into(),
        },
        Error::BadBundle {
            kind: "paper",
            reason: "empty".into(),
        },
        Error::MissingLoader,
        Error::NoJava { major: 25 },
        Error::NotJava(path()),
        Error::BadName("con".into()),
        Error::RootFolder,
        Error::Link { name: name() },
        Error::Exists { name: name() },
        Error::Locked {
            name: name(),
            reason: LockReason::WorldInUse,
        },
        Error::Locked {
            name: name(),
            reason: LockReason::NeededToStart,
        },
        Error::Locked {
            name: name(),
            reason: LockReason::ManagerFile,
        },
        Error::Unconfirmed { name: name() },
        Error::NoRecycleBin { name: name() },
        Error::RootChanged(path()),
        Error::Changed { name: name() },
        Error::OtherFolder,
        Error::NotTakenBack {
            names: vec![name()],
            in_bin: Vec::new(),
            source: Box::new(Error::Offline),
        },
        Error::BinWouldTake { name: name() },
        Error::NotDeleted {
            names: vec![name()],
            source: Box::new(Error::Offline),
        },
        Error::LeftInRecycleBin {
            names: vec![name()],
        },
        Error::InUse { name: name() },
        Error::NotText { name: name() },
        Error::NeedsUtf8 { name: name() },
        Error::IntoItself { name: name() },
        Error::EulaNotAccepted,
        Error::FolderNotWritable(path()),
        Error::PathTooLong(path()),
        Error::UnsafeFolder(path()),
        Error::InstallerFailed {
            code: 1,
            tail: vec![format!("at {SECRET}")],
        },
        Error::StillRunning,
        Error::NothingToStart,
        Error::NotAServer(path()),
        Error::UnsuitableFolder(path()),
    ]
}

fn every_problem() -> Vec<Problem> {
    vec![
        Problem::PortBusy { port: 25565 },
        Problem::PortUsedBy {
            port: 25565,
            server: "건축 서버".into(),
        },
        Problem::LowMemory {
            need_mb: 8192,
            free_mb: 4096,
        },
        Problem::JavaMissing {
            path: PathBuf::from(SECRET).join("java.exe"),
        },
        Problem::FilesMissing {
            file: "server.jar".into(),
        },
        Problem::EulaNotAccepted,
    ]
}

#[test]
fn every_error_has_what_and_fix() {
    let mut notices: Vec<_> = every_error().iter().map(explain).collect();
    notices.extend(every_problem().iter().map(explain_problem));
    notices.extend(
        [
            InstallWarning::SpigotHashDiffers,
            InstallWarning::JavaFromOtherVendor(JavaVendor::Adoptium),
            InstallWarning::NotVerified,
        ]
        .iter()
        .map(explain_warning),
    );
    notices.extend(explain_start(&StartError::Problems(every_problem())));
    notices.extend(explain_start(&StartError::Other(Error::Offline)));
    notices.extend([true, false].map(explain_broken));
    for notice in notices {
        let both = format!("{} {}", notice.what, notice.fix);
        assert!(notice.what.ends_with('.'), "{both}");
        assert!(notice.fix.ends_with('.'), "{both}");
        for leaked in ["hong-gildong", "os error", "Error", "no number", "indent"] {
            assert!(!both.contains(leaked), "{leaked} is in: {both}");
        }
    }
}

#[gpui_kit::test]
fn rail_shows_state_and_selection(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    for name in ["참나무 마을, 켜짐", "모드 실험실, 꺼짐", "건축 서버, 꺼짐"] {
        assert!(run.has(cx, name), "{name}");
    }
    let selected = |run: &Run, cx: &mut TestAppContext, name: &str| {
        run.step(cx, |window, _| window.find_by_label(name).selected())
    };
    assert_eq!(selected(&run, cx, "참나무 마을, 켜짐"), Some(true));
    assert!(run.shows(cx, "참나무 마을 메뉴"));

    run.click(cx, "모드 실험실, 꺼짐");
    assert!(run.shows(cx, "모드 실험실 메뉴"));
    assert!(!run.shows(cx, "참나무 마을 메뉴"));
    assert_eq!(selected(&run, cx, "참나무 마을, 켜짐"), Some(false));
    assert_eq!(selected(&run, cx, "모드 실험실, 꺼짐"), Some(true));
    assert_eq!(
        cx.read(|cx| run.model.read(cx).current().unwrap().config.id.clone()),
        LAB
    );

    run.set_state(
        cx,
        LAB,
        RunState::Starting {
            since: SystemTime::now(),
        },
    );
    assert!(run.has(cx, "모드 실험실, 켜는 중"));
    run.set_state(
        cx,
        LAB,
        RunState::Crashed {
            code: Some(1),
            report: None,
        },
    );
    assert!(run.has(cx, "모드 실험실, 비정상 종료"));
}

#[gpui_kit::test]
fn nav_fold_is_remembered(cx: &mut TestAppContext) {
    let backend = Rc::new(three());
    let run = launch_on(cx, backend.clone());
    run.click(cx, "메뉴 접기");
    assert!(backend.settings_now().nav_folded);
    assert!(run.has(cx, "메뉴 펼치기"));
    // Folded, a line of the menu still has its name.
    assert!(run.has(cx, "성능"));

    let again = launch_on(cx, backend.clone());
    assert!(again.has(cx, "메뉴 펼치기"));
    again.click(cx, "메뉴 펼치기");
    assert!(!backend.settings_now().nav_folded);
}

#[gpui_kit::test]
fn later_pages_are_hidden(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    for name in ["현황", "성능", "파일", "설정"] {
        assert!(run.has(cx, name), "{name}");
    }
    for name in ["콘텐츠", "백업", "예약", "연결", "런처"] {
        assert!(!run.has(cx, name), "{name}");
    }
}

#[gpui_kit::test]
fn empty_state_offers_add(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    assert!(run.shows(cx, "아직 서버가 없습니다"));
    // The one in the rail and the one in the middle of the window.
    assert_eq!(
        run.names(cx).iter().filter(|n| *n == "서버 추가").count(),
        2
    );
    assert!(!run.shows(cx, "메뉴 접기"));
    run.click_id(cx, "empty-add");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::AddServer);
}

#[gpui_kit::test]
fn stop_button_states(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    assert!(run.has(cx, "끄기"));
    assert!(!run.has(cx, "켜기"));
    assert!(!run.disabled(cx, "끄기") && !run.disabled(cx, "다시 시작"));
    run.click(cx, "끄기");
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);

    run.set_state(cx, OAK, stopping(false));
    assert!(run.disabled(cx, "끄기"));
    assert!(run.disabled(cx, "다시 시작"));
    assert!(!run.has(cx, "강제로 끄기"));

    run.set_state(cx, OAK, stopping(true));
    assert!(run.has(cx, "계속 기다리기"));
    assert!(run.has(cx, "강제로 끄기"));
    assert!(run.shows(cx, "월드가 손상될 수 있습니다"));
    // Enter must not be the answer that can damage the world.
    run.step(cx, |window, cx| window.press("enter", cx));
    assert_eq!(run.count(&Call::Kill(OAK.into())), 0);

    run.set_state(cx, OAK, stopping(true));
    if run.has(cx, "계속 기다리기") {
        run.click(cx, "계속 기다리기");
    }
    assert!(!run.has(cx, "강제로 끄기"));
    cx.executor().advance_clock(Duration::from_secs(59));
    cx.run_until_parked();
    assert!(!run.has(cx, "강제로 끄기"));
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert!(run.has(cx, "강제로 끄기"), "it asks again after a minute");
    assert_eq!(run.count(&Call::Kill(OAK.into())), 0);
    run.click(cx, "강제로 끄기");
    assert_eq!(run.count(&Call::Kill(OAK.into())), 1);

    run.set_state(cx, OAK, RunState::Stopped);
    assert!(run.has(cx, "켜기"));
    assert!(!run.has(cx, "끄기"));
    assert!(run.disabled(cx, "다시 시작"));
    run.click(cx, "켜기");
    assert_eq!(run.count(&Call::Start(OAK.into(), false)), 1);
}

#[gpui_kit::test]
fn a_dialog_closes_when_the_server_stops_by_itself(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, stopping(true));
    assert!(run.has(cx, "강제로 끄기"));
    run.set_state(cx, OAK, RunState::Stopped);
    assert!(!run.has(cx, "강제로 끄기"));
    assert!(!run.has(cx, "계속 기다리기"));
}

#[gpui_kit::test]
fn a_starting_server_can_be_told_to_stop(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(
        cx,
        OAK,
        RunState::Starting {
            since: SystemTime::now(),
        },
    );
    assert!(run.has(cx, "끄기"));
    assert!(!run.disabled(cx, "끄기"));
    assert!(run.disabled(cx, "다시 시작"));
}

#[gpui_kit::test]
fn low_memory_dialog_can_continue(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.backend
        .fail_next_start(StartError::Problems(vec![Problem::LowMemory {
            need_mb: 8192,
            free_mb: 4096,
        }]));
    run.click(cx, "켜기");
    assert!(run.shows(cx, "8.0 GB"), "{:?}", run.names(cx));
    run.click(cx, "그래도 켜기");
    assert_eq!(
        run.calls()
            .into_iter()
            .filter(|call| matches!(call, Call::Start(..)))
            .collect::<Vec<_>>(),
        [
            Call::Start(OAK.into(), false),
            Call::Start(OAK.into(), true)
        ]
    );

    // With something else in the way, going on would help nothing.
    run.set_state(cx, OAK, RunState::Stopped);
    run.backend.fail_next_start(StartError::Problems(vec![
        Problem::LowMemory {
            need_mb: 8192,
            free_mb: 4096,
        },
        Problem::PortBusy { port: 25565 },
    ]));
    run.click(cx, "켜기");
    assert!(run.shows(cx, "25565 포트를 다른 프로그램이 쓰고 있습니다."));
    assert!(!run.has(cx, "그래도 켜기"));
}

#[gpui_kit::test]
fn stop_then_quit_shows_progress(cx: &mut TestAppContext) {
    let backend = three();
    close_stops_servers(&backend);
    let run = launch(cx, backend);
    run.set_state(cx, OAK, running());
    run.set_state(cx, LAB, running());

    run.close_by_windows(cx);
    assert!(run.shows(cx, "서버 2개를 저장하고 끄는 중"));
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
    assert_eq!(run.count(&Call::Stop(LAB.into())), 1);
    assert_eq!(run.count(&Call::Stop(BUILD.into())), 0);
    assert_eq!(run.desktop.quits.get(), 0);

    run.set_state(cx, OAK, RunState::Stopped);
    assert!(run.shows(cx, "서버 1개를 저장하고 끄는 중"));
    run.set_state(cx, LAB, stopping(true));
    assert!(run.shows(cx, "모드 실험실"));
    assert!(run.has(cx, "계속 기다리기"));
    assert!(run.has(cx, "강제로 끄기"));
    cx.executor().advance_clock(Duration::from_secs(600));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0, "it waits for the answer");
    assert_eq!(run.count(&Call::Kill(LAB.into())), 0);

    run.click(cx, "강제로 끄기");
    assert_eq!(run.count(&Call::Kill(LAB.into())), 1);
    assert_eq!(run.desktop.quits.get(), 0, "not before the server is gone");
    run.set_state(cx, LAB, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn background_quits_after_last_download(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
    run.close(cx);
    assert!(run.window(cx).is_none());
    assert_eq!(run.desktop.quits.get(), 0);
    run.set_jobs(cx, vec![job(1, "겨울 서버", JobState::Done)]);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_download_that_fails_in_the_background_is_not_lost(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
    run.close(cx);
    run.set_jobs(
        cx,
        vec![job(
            1,
            "겨울 서버",
            JobState::Failed(Arc::new(Error::Offline)),
        )],
    );
    assert_eq!(run.desktop.quits.get(), 0);
    assert_eq!(run.desktop.notices.borrow().len(), 1);
}

#[gpui_kit::test]
fn download_icon_reflects_jobs(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    let dot = |run: &Run, cx: &mut TestAppContext| cx.read(|cx| run.model.read(cx).download_dot());
    assert!(run.has(cx, "다운로드"));
    assert_eq!(dot(&run, cx), None);

    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
    assert!(run.has(cx, "다운로드, 받는 중 62%"), "{:?}", run.names(cx));
    assert_eq!(dot(&run, cx), None);

    let mut unsized_job = downloading(1, "겨울 서버");
    unsized_job.total = None;
    run.set_jobs(cx, vec![unsized_job]);
    assert!(run.has(cx, "다운로드, 받는 중"));

    let failed = job(2, "봄 서버", JobState::Failed(Arc::new(Error::Offline)));
    run.set_jobs(cx, vec![job(1, "겨울 서버", JobState::Done), failed]);
    assert!(run.has(cx, "다운로드"));
    assert_eq!(dot(&run, cx), Some(Dot::Fail));

    run.set_jobs(cx, vec![job(3, "여름 서버", JobState::Done)]);
    assert_eq!(dot(&run, cx), Some(Dot::New));
    run.click(cx, "다운로드");
    assert_eq!(dot(&run, cx), None, "it was looked at");
}

#[gpui_kit::test]
fn download_list_actions(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    let mut done = job(3, "여름 서버", JobState::Done);
    done.server_id = Some(LAB.into());
    run.set_jobs(
        cx,
        vec![
            downloading(1, "겨울 서버"),
            job(2, "봄 서버", JobState::Failed(Arc::new(Error::Offline))),
            done,
        ],
    );
    assert!(!run.has(cx, "겨울 서버 취소"), "the list is closed");
    run.click(cx, "다운로드, 받는 중 62%");
    assert!(run.shows(cx, "33 / 53 MB"));
    assert!(run.shows(cx, "인터넷에 연결하지 못했습니다."));

    run.click(cx, "겨울 서버 취소");
    assert_eq!(run.count(&Call::CancelJob(1)), 1);
    run.click(cx, "봄 서버 다시 시도");
    assert_eq!(run.count(&Call::RetryJob(2)), 1);
    // The failed entry gives way to the new try.
    assert!(!run.has(cx, "봄 서버 다시 시도"));

    run.click(cx, "여름 서버, 다 만들었습니다");
    assert!(!run.has(cx, "겨울 서버 취소"), "the list closed");
    cx.read(|cx| {
        let model = run.model.read(cx);
        assert_eq!(model.page(), Page::Overview);
        assert_eq!(model.current().unwrap().config.id, LAB);
    });

    run.click(cx, "다운로드, 받는 중 62%");
    run.step(cx, |window, cx| window.press("escape", cx));
    assert!(!run.has(cx, "겨울 서버 취소"));
}

#[gpui_kit::test]
fn app_settings_hides_nav(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.click_id(cx, "app-settings");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::AppSettings);
    assert!(!run.shows(cx, "참나무 마을 메뉴"));
    assert!(!run.has(cx, "켜기"));
    let selected = run.step(cx, |window, _| {
        window.find_by_label("참나무 마을, 꺼짐").selected()
    });
    assert_eq!(selected, Some(false), "no white mark beside a server");

    run.click(cx, "참나무 마을, 꺼짐");
    assert!(run.shows(cx, "참나무 마을 메뉴"));
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Overview);
}

#[gpui_kit::test]
fn quit_with_running_servers(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    run.set_state(cx, LAB, running());
    // From the tray, with the window closed.
    run.close(cx);
    assert!(run.window(cx).is_none());

    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    cx.run_until_parked();
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
    assert_eq!(run.count(&Call::Stop(LAB.into())), 1);
    assert_eq!(run.desktop.quits.get(), 0);
    assert!(run.shows(cx, "서버 2개를 저장하고 끄는 중"));

    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 0);
    // A restart that was under way brings it back: it is told again.
    run.set_state(
        cx,
        OAK,
        RunState::Starting {
            since: SystemTime::now(),
        },
    );
    assert_eq!(run.count(&Call::Stop(OAK.into())), 2);
    run.set_state(cx, OAK, RunState::Stopped);
    run.set_state(cx, LAB, stopping(true));
    assert!(run.has(cx, "강제로 끄기"), "it asks after a minute");
    assert_eq!(run.desktop.quits.get(), 0);
    run.set_state(cx, LAB, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 1);
    assert_eq!(run.count(&Call::Kill(LAB.into())), 0);
}

#[gpui_kit::test]
fn an_overdue_stop_brings_the_window_back(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    run.close(cx);
    assert!(run.window(cx).is_none());
    run.set_state(cx, OAK, stopping(true));
    assert!(run.window(cx).is_some());
    assert!(run.has(cx, "강제로 끄기"));
}

// The decisions beside the brief

#[gpui_kit::test]
fn the_start_cleans_up_then_looks_for_orphans_then_reads_the_lists(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    let calls = run.calls();
    assert_eq!(
        calls[..3],
        [Call::CleanLeftovers, Call::Orphans, Call::RefreshCatalog],
        "{calls:?}"
    );
}

#[gpui_kit::test]
fn left_over_servers_are_only_ended_on_request(cx: &mut TestAppContext) {
    let orphan = || Orphan {
        server_id: OAK.into(),
        pid: 4,
        started: SystemTime::UNIX_EPOCH,
    };
    for end in [false, true] {
        let backend = three();
        backend.set_orphans(vec![orphan()]);
        let run = launch(cx, backend);
        assert!(run.shows(cx, "참나무 마을"));
        assert!(run.shows(cx, "월드가 손상될 수 있습니다"));
        assert!(run.has(cx, "그대로 두기"));
        run.click(
            cx,
            if end {
                "강제로 끄기"
            } else {
                "그대로 두기"
            },
        );
        assert_eq!(
            run.count(&Call::KillOrphan(OAK.into())),
            usize::from(end),
            "{end}"
        );
        assert!(!run.has(cx, "그대로 두기"));
    }
}

#[gpui_kit::test]
fn a_broken_server_is_shown_with_its_reason(cx: &mut TestAppContext) {
    let backend = three();
    backend.break_server(LAB, true);
    let run = launch(cx, backend);
    assert!(run.has(cx, "모드 실험실, 열 수 없음"));
    assert!(run.has(cx, "참나무 마을, 꺼짐"), "the others are there");
    run.click(cx, "모드 실험실, 열 수 없음");
    assert!(run.shows(cx, "서버 폴더를 찾을 수 없습니다."));
    assert!(!run.has(cx, "켜기"));
    assert!(!run.shows(cx, "모드 실험실 메뉴"));
}

#[gpui_kit::test]
fn a_running_server_that_can_no_longer_be_read_is_still_stopped(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    run.close(cx);
    run.backend.break_server(OAK, false);
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert!(run.has(cx, "참나무 마을, 켜짐"), "it still runs");

    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    cx.run_until_parked();
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
    assert_eq!(run.desktop.quits.get(), 0, "not while it runs");

    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn the_window_opens_before_the_list_has_loaded(cx: &mut TestAppContext) {
    let backend = three();
    backend.hold_list();
    let run = launch(cx, backend);
    assert!(run.has(cx, "구동기 설정"), "the window is there");
    assert!(
        !run.shows(cx, "아직 서버가 없습니다"),
        "it is not known yet"
    );
    run.backend.release_list();
    cx.run_until_parked();
    assert!(run.has(cx, "참나무 마을, 꺼짐"));
}

#[gpui_kit::test]
fn background_close_hides_and_says_so_once(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    assert_eq!(run.desktop.live.get(), 1);
    run.close(cx);
    assert!(run.window(cx).is_none());
    assert_eq!(*run.desktop.notices.borrow(), [Notification::StillRunning]);
    assert!(run.backend.settings_now().tray_notice_shown);
    assert_eq!(run.desktop.quits.get(), 0);

    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert!(run.has(cx, "참나무 마을, 켜짐"), "the window is back");
    run.close(cx);
    assert_eq!(run.desktop.notices.borrow().len(), 1);
    // A server that ends later must not take the app with it.
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 0);
}

#[gpui_kit::test]
fn closing_without_servers_or_downloads_quits(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.close(cx);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn closing_with_downloads_asks_before_it_stops(cx: &mut TestAppContext) {
    let backend = three();
    close_stops_servers(&backend);
    let run = launch(cx, backend);
    run.set_state(cx, OAK, running());
    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);

    run.close(cx);
    run.click(cx, "계속 받기");
    assert_eq!(run.count(&Call::CancelJob(1)), 0);
    assert_eq!(run.count(&Call::Stop(OAK.into())), 0);

    run.close(cx);
    run.click(cx, "취소하고 끝내기");
    assert_eq!(run.count(&Call::CancelJob(1)), 1);
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 0, "the download still cleans up");
    run.set_jobs(cx, vec![job(1, "겨울 서버", JobState::Cancelled)]);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_shutdown_stops_the_servers_and_shows_it(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    run.close(cx);
    cx.update(|cx| run.model.update(cx, |model, cx| model.session_ending(cx)));
    cx.run_until_parked();
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
    assert!(run.shows(cx, "서버 1개를 저장하고 끄는 중"));

    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.session_cancelled(cx))
    });
    cx.run_until_parked();
    assert!(!run.shows(cx, "끄는 중"));
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 0);
}

#[gpui_kit::test]
fn title_bar_close_can_be_pressed_without_a_mouse(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.names(cx);
    let actions = run.step(cx, |window, _| {
        fn find<'a>(value: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
            match value {
                serde_json::Value::Object(map) => {
                    if map.get("aria").and_then(|aria| aria.get("label"))
                        == Some(&serde_json::Value::from(name))
                    {
                        return Some(value);
                    }
                    map.values().find_map(|value| find(value, name))
                }
                serde_json::Value::Array(list) => list.iter().find_map(|value| find(value, name)),
                _ => None,
            }
        }
        let tree = a11y_tree(window);
        find(&tree, "닫기").expect("닫기")["aria"]["on_action"].clone()
    });
    assert_eq!(actions, serde_json::json!(["Click"]));
}

#[gpui_kit::test]
fn the_keyboard_reaches_every_part(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    let names = [
        "참나무 마을, 꺼짐",
        "모드 실험실, 꺼짐",
        "건축 서버, 꺼짐",
        "서버 추가",
        "다운로드",
        "구동기 설정",
        "메뉴 접기",
        "현황",
        "성능",
        "파일",
        "설정",
        "켜기",
    ];
    let mut reached = std::collections::BTreeSet::new();
    for _ in 0..24 {
        run.step(cx, |window, cx| window.press("tab", cx));
        run.step(cx, |window, _| {
            for name in names {
                if window.find_by_label(name).focused() == Some(true) {
                    reached.insert(name);
                }
            }
        });
    }
    for name in names {
        assert!(reached.contains(name), "{name}: {reached:?}");
    }

    // And Enter presses what has the focus.
    for _ in 0..24 {
        run.step(cx, |window, cx| window.press("tab", cx));
        let at_lab = run.step(cx, |window, _| {
            window.find_by_label("모드 실험실, 꺼짐").focused() == Some(true)
        });
        if at_lab {
            break;
        }
    }
    run.step(cx, |window, cx| window.press("enter", cx));
    assert!(run.shows(cx, "모드 실험실 메뉴"));
}
