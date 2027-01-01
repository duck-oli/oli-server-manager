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
    AnyWindowHandle, App, AppContext as _, Background, Context, Entity, Pixels, TestAppContext,
    VisualTestContext, Window, point, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error, Instead,
    backup::place::BadPlace,
    config::ParseError,
    core_change::Why,
    files::LockReason,
    install::{InstallWarning, Step},
    jobs::{JobState, JobView},
    metrics::{Overview, Usage},
    model::{ArclightLoader, JavaChoice, JavaVendor, ServerKind},
    places::{Kind, Refused, Spot},
    plans::BadSchedule,
    reach::NotAllowed,
    rights::{Never, Use},
    run::{Orphan, Problem, RunState, StartError},
    store::{AppSettings, CloseBehavior},
};
use mcsm_manager::{
    AppModel, Backend as _, BrokenWhy, CloseAction, Desktop, Notification, OpenError, Page, Place,
    Question,
    demo::{Call, DemoBackend},
    explain, explain_broken, explain_problem, explain_start, explain_warning, on_close,
    open_main_window, open_main_window_then,
    pages::add_server::{AddForm, Java},
};
use mcsm_ui::{
    Dot,
    tokens::{color, radius, size},
};

const OAK: &str = "oak";
const LAB: &str = "lab";
const BUILD: &str = "build";

#[derive(Default)]
struct FakeDesktop {
    quits: Cell<usize>,
    notices: RefCell<Vec<Notification>>,
    live: Cell<usize>,
    /// Whether the notification area took no icon.
    no_tray: Cell<bool>,
    minimized: Cell<usize>,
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

    fn has_tray(&self) -> bool {
        !self.no_tray.get()
    }

    fn minimize(&self, _: &mut Window) {
        self.minimized.set(self.minimized.get() + 1);
    }
}

struct Run {
    backend: Rc<DemoBackend>,
    desktop: Rc<FakeDesktop>,
    model: Entity<AppModel>,
}

#[gpui_kit::test]
fn whoever_opens_the_window_hears_of_it_once_it_is_there(cx: &mut TestAppContext) {
    cx.update(mcsm_ui::init);
    let heard = Rc::new(RefCell::new(Vec::new()));
    let ask = |model: &Entity<AppModel>, cx: &mut App| {
        let (heard, of) = (heard.clone(), model.clone());
        open_main_window_then(model, cx, move |opened, cx| {
            let there = of.read(cx).window().is_some();
            heard.borrow_mut().push((opened, there));
        });
    };
    let model = cx.update(|cx| {
        let desktop = Rc::new(FakeDesktop::default());
        let model = AppModel::launch(Rc::new(DemoBackend::new()), desktop, cx);
        ask(&model, cx);
        // Not at once: the app is still at what asked for it.
        assert_eq!(*heard.borrow(), []);
        model
    });
    cx.run_until_parked();
    assert_eq!(*heard.borrow(), [(true, true)]);
    // One that is there already is brought forward.
    cx.update(|cx| ask(&model, cx));
    cx.run_until_parked();
    assert_eq!(*heard.borrow(), [(true, true); 2]);
}

/// As one who has gone to the overview of a server.
fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    launch_on(cx, Rc::new(backend))
}

fn launch_on(cx: &mut TestAppContext, backend: Rc<DemoBackend>) -> Run {
    start(cx, backend, Some(Page::Overview))
}

/// As the user starts it, and then opens the page `at`.
fn start(cx: &mut TestAppContext, backend: Rc<DemoBackend>, at: Option<Page>) -> Run {
    cx.update(mcsm_ui::init);
    // Nothing moves, so that a frame shows the end of every change.
    cx.update(|cx| cx.set_reduce_motion(true));
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
        if let Some(page) = at {
            model.update(cx, |model, cx| model.open(page, cx));
        }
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

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.model.read(cx).page())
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

/// The force stops that were asked, each with the stop it was about.
fn kills(run: &Run) -> Vec<(String, SystemTime)> {
    let force = |call| match call {
        Call::KillStopping(id, since) => Some((id, since)),
        _ => None,
    };
    run.calls().into_iter().filter_map(force).collect()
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

// Home comes first

/// With nothing read for the page of a server, which nobody sees.
#[gpui_kit::test]
fn the_app_starts_at_home(cx: &mut TestAppContext) {
    let backend = Rc::new(three());
    backend.hold_list();
    let run = start(cx, backend, None);
    assert_eq!(run.page(cx), Page::Home, "before the list is read");
    run.backend.release_list();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Home);
    assert!(run.shows(cx, "3개"), "{:?}", run.names(cx));
    assert!(!run.has(cx, "켜기"), "no buttons of a server");
    let is_chosen = run.step(cx, |window, _| {
        let tile = window.find_by_label("참나무 마을, 꺼짐");
        tile.description() == Some("고른 서버")
    });
    assert!(!is_chosen, "no white mark beside a server");
    cx.read(|cx| {
        let model = run.model.read(cx);
        assert!(model.address().is_none());
        assert!(model.schedules_of(OAK).is_none());
    });
    assert!(!run.backend.is_watched(OAK));

    // And it is all there once the server is gone to.
    run.click(cx, "참나무 마을, 꺼짐");
    assert_eq!(run.page(cx), Page::Overview);
    cx.read(|cx| {
        let model = run.model.read(cx);
        assert!(model.address().is_some());
        assert!(model.schedules_of(OAK).is_some());
    });
}

/// Windows started it, into the notification area.
#[gpui_kit::test]
fn an_app_that_began_without_a_window_opens_at_home(cx: &mut TestAppContext) {
    cx.update(mcsm_ui::init);
    let model = cx.update(|cx| {
        let desktop = Rc::new(FakeDesktop::default());
        let model = AppModel::launch(Rc::new(three()), desktop, cx);
        model.update(cx, |model, cx| model.started_hidden(cx));
        model
    });
    cx.run_until_parked();
    cx.update(|cx| model.update(cx, |model, cx| model.open_again(cx)));
    cx.run_until_parked();
    assert!(cx.read(|cx| model.read(cx).window()).is_some());
    assert_eq!(cx.read(|cx| model.read(cx).page()), Page::Home);
}

#[gpui_kit::test]
fn a_window_that_was_closed_opens_again_at_home(cx: &mut TestAppContext) {
    for page in [
        Page::Overview,
        Page::Files,
        Page::Settings,
        Page::AddServer,
        Page::AppSettings,
    ] {
        let run = launch(cx, three());
        run.set_state(cx, LAB, running());
        update(&run, cx, |model, cx| model.open(page, cx));
        run.close(cx);
        assert!(run.window(cx).is_none());
        // A second start can come twice.
        update(&run, cx, |model, cx| {
            model.open_again(cx);
            model.open_again(cx);
        });
        assert!(run.window(cx).is_some());
        assert_eq!(run.page(cx), Page::Home, "{page:?}");
        assert!(!run.backend.is_watched(OAK), "{page:?}");
        assert!(cx.read(|cx| run.model.read(cx).address().is_none()));
    }
}

#[gpui_kit::test]
fn a_window_that_was_only_minimized_is_as_it_was(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.desktop.no_tray.set(true);
    run.set_state(cx, OAK, running());
    update(&run, cx, |model, cx| model.open(Page::Files, cx));
    run.close(cx);
    assert_eq!(run.desktop.minimized.get(), 1);
    update(&run, cx, |model, cx| model.open_again(cx));
    assert_eq!(run.page(cx), Page::Files);
}

#[gpui_kit::test]
fn what_is_begun_on_a_page_is_there_when_the_window_opens_again(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    run.click(cx, "서버 명령어");
    run.step(cx, |window, cx| window.input("say", cx));
    run.close(cx);
    update(&run, cx, |model, cx| model.open_again(cx));
    assert_eq!(run.page(cx), Page::Overview);
    run.step(cx, |window, _| {
        let field = window.find_by_label("서버 명령어");
        assert_eq!(field.value(), Some("say"));
    });

    update(&run, cx, |model, cx| {
        model.open(Page::AddServer, cx);
        let form = model.add_form().clone();
        form.update(cx, |form, cx| form.set_name("겨울 서버", cx));
    });
    run.close(cx);
    update(&run, cx, |model, cx| model.open_again(cx));
    assert_eq!(run.page(cx), Page::AddServer);
}

#[gpui_kit::test]
fn whatever_was_changed_in_the_form_for_a_server_counts_as_begun(cx: &mut TestAppContext) {
    type Change = fn(&mut AddForm, &mut Context<AddForm>);
    let changes: [(&str, Change); 9] = [
        ("name", |form, cx| form.set_name("겨울 서버", cx)),
        ("kind", |form, cx| form.set_kind(ServerKind::Fabric, cx)),
        ("loader", |form, cx| {
            form.set_loader(ArclightLoader::Fabric, cx)
        }),
        ("version", |form, cx| form.set_game("1.20.1".into(), cx)),
        ("build", |form, cx| form.set_build("89".into(), cx)),
        ("test versions", |form, cx| form.set_test_versions(true, cx)),
        ("memory", |form, cx| form.set_memory(2048, cx)),
        ("java", |form, cx| {
            let choice = JavaChoice::Vendor(JavaVendor::Adoptium);
            form.set_java(
                Java {
                    choice,
                    major: None,
                },
                cx,
            );
        }),
        ("folder", |form, cx| {
            form.set_parent(PathBuf::from("elsewhere"), None, cx)
        }),
    ];
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    let form = cx.read(|cx| run.model.read(cx).add_form().clone());
    for (what, change) in changes {
        // What the page fills in by itself is nothing of the user's.
        update(&run, cx, |model, cx| model.open(Page::AddServer, cx));
        run.step(cx, |_, _| {});
        assert!(cx.read(|cx| form.read(cx).new.game.is_some()));
        run.close(cx);
        update(&run, cx, |model, cx| model.open_again(cx));
        assert_eq!(run.page(cx), Page::Home, "before the {what}");

        update(&run, cx, |model, cx| model.open(Page::AddServer, cx));
        cx.update(|cx| form.update(cx, change));
        cx.run_until_parked();
        let made = cx.read(|cx| form.read(cx).new.clone());
        run.close(cx);
        update(&run, cx, |model, cx| model.open_again(cx));
        assert_eq!(run.page(cx), Page::AddServer, "{what}");
        assert!(cx.read(|cx| form.read(cx).new == made), "{what}");
        cx.update(|cx| form.update(cx, |form, _| form.new = Default::default()));
    }
}

#[gpui_kit::test]
fn a_question_that_waits_has_its_page_behind_it(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    update(&run, cx, |model, cx| model.open(Page::Files, cx));
    let fail = |cx: &mut TestAppContext| {
        run.backend.fail_next_open(OpenError::Failed);
        update(&run, cx, |model, cx| model.open_place(OAK, Place::Logs, cx));
        assert!(run.shows(cx, "열지 못했습니다"));
    };
    // It was there when the window was closed.
    fail(cx);
    run.close(cx);
    update(&run, cx, |model, cx| model.open_again(cx));
    assert_eq!(run.page(cx), Page::Files);
    assert!(run.shows(cx, "열지 못했습니다"));

    // It comes while there is no window, and opens one.
    update(&run, cx, |model, cx| {
        let asked = model.question().map(|(number, _)| number).unwrap();
        model.answer(asked, false, cx);
    });
    run.close(cx);
    fail(cx);
    assert!(run.window(cx).is_some());
    assert_eq!(run.page(cx), Page::Files);
}

// What the brief names

#[test]
fn closing_the_window() {
    use {CloseAction::*, CloseBehavior::*};
    assert_eq!(
        on_close(Background, 1, 0, false, false),
        HideToTray { notify: true }
    );
    assert_eq!(
        on_close(Background, 2, 0, true, false),
        HideToTray { notify: false }
    );
    assert_eq!(
        on_close(Background, 0, 1, true, false),
        HideToTray { notify: false }
    ); // finish the download first
    assert_eq!(on_close(StopServers, 1, 0, false, false), StopThenQuit);
    assert_eq!(
        on_close(StopServers, 1, 1, false, false),
        AskCancelDownloads
    );
    assert_eq!(
        on_close(StopServers, 0, 1, false, false),
        AskCancelDownloads
    );
    for b in [Background, StopServers] {
        assert_eq!(on_close(b, 0, 0, false, false), Quit);
    }
    // There is no server to say anything about.
    assert_eq!(
        on_close(Background, 0, 1, false, false),
        HideToTray { notify: false }
    );
    // A schedule may start a server, so the app stays although none is on. What
    // the user chose for servers that run still holds.
    for b in [Background, StopServers] {
        assert_eq!(on_close(b, 0, 0, false, true), HideToTray { notify: false });
    }
    assert_eq!(on_close(StopServers, 1, 0, false, true), StopThenQuit);
    assert_eq!(
        on_close(Background, 1, 0, false, true),
        HideToTray { notify: true }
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
        Error::BadPack,
        Error::PackWithoutMods,
        Error::PackKindUnknown,
        Error::BuildGone,
        Error::PackOfAnother,
        Error::ContentWaits(name()),
        Error::PackUnsettled(name()),
        Error::OtherServer(path()),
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
        Error::TooManyRequests,
        Error::Request(format!("bad URL {SECRET}")),
        Error::HashMismatch {
            file: "server.jar".into(),
        },
        Error::DiskFull {
            need: Some(60 * 1024 * 1024),
        },
        Error::DiskFull { need: None },
        Error::Cancelled,
        Error::ScheduleGoesOn,
        Error::SchedulesHeld,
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
        Error::JavaTooOld { has: 17, needs: 25 },
        Error::BadName("con".into()),
        Error::NameUnkept("world/a.".into()),
        Error::NamesAlike("world/i.dat".into()),
        Error::WorldLoadsPrograms("plugins".into()),
        Error::RootFolder,
        Error::Link { name: name() },
        Error::Exists { name: name() },
        Error::PackBlocked { name: name() },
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
        Error::NoSuchChange,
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
        Error::NotContent,
        Error::BadAddress,
        Error::UnsuitableFolder(path()),
        Error::OwnFolder(path()),
        Error::BackupFolder {
            dir: path(),
            holds: false,
        },
        Error::BackupFolder {
            dir: path(),
            holds: true,
        },
        Error::HoldsServer(path()),
        Error::HoldsBackups(path()),
        Error::PlaceAway(Kind::Java),
        Error::PlaceAway(Kind::Cache),
        Error::PlacesDamaged,
        Error::BadPlace(Refused::NotFull(Spot::Java)),
        Error::BadPlace(Refused::Root(Spot::Program)),
        Error::BadPlace(Refused::NoDrive(Spot::Cache)),
        Error::BadPlace(Refused::Locked(Spot::Servers)),
        Error::BadPlace(Refused::Nested(Spot::Java, Spot::App)),
        Error::BadPlace(Refused::Nested(Spot::Program, Spot::Server)),
        Error::BadPlace(Refused::Nested(Spot::Java, Spot::Backups)),
        Error::BadPlace(Refused::Taken(Spot::Java)),
        Error::BadPlace(Refused::Runs("겨울".into())),
        Error::NotSigned,
        Error::NoWorld,
        Error::WorldIsLink(name()),
        Error::WorldChanging(name()),
        Error::BackupDamaged(name()),
        Error::BackupUnsettled(std::io::Error::other(format!("os error in {SECRET}"))),
        Error::BackupKept,
        Error::UnknownBackup(name()),
        Error::NoRoom {
            need: 3 << 30,
            free: 1 << 30,
        },
        Error::CannotPauseSaving(name()),
        Error::NotSaved(name()),
        Error::SavingMayBeOff(name()),
        Error::NoWorldInBackup,
        Error::WorldOfOtherKind(Instead::Whole),
        Error::WorldOfOtherKind(Instead::UndoFirst),
        Error::WorldOfOtherKind(Instead::Export),
        Error::RestoreUnfinished(name()),
        Error::CoreChangeRefused(Why::SpigotWorld),
        Error::CoreChangeRefused(Why::NotTried),
        Error::CoreChangeRefused(Why::InTheWay("world/DIM-1".into())),
        Error::CoreChangeRefused(Why::FolderInTheWay("server.jar".into())),
        Error::CoreChangeRefused(Why::NoWayBack("server.jar".into())),
        Error::CoreChangeRefused(Why::UnknownVersion),
        Error::CoreUnsettled("oak".into()),
        Error::CoreDamaged,
        Error::BadLevelFile(path()),
        Error::ListUnreadable { file: "ops.json" },
        Error::WorldInUse,
        Error::BadArchive(name()),
        Error::Firewall(NotAllowed::Managed),
        Error::Firewall(NotAllowed::AllBlocked),
        Error::Firewall(NotAllowed::OtherRule),
        Error::Firewall(NotAllowed::ThisJava),
        Error::Firewall(NotAllowed::JavaPlace),
        Error::Firewall(NotAllowed::Failed),
        Error::NeedsRights {
            folder: path(),
            what: Use::Servers,
        },
        Error::NoRights(Never::Drive),
        Error::NoRights(Never::System),
        Error::NoRights(Never::OtherUser),
        Error::NoRights(Never::OthersFiles),
        Error::NoRights(Never::Link),
        Error::NoRights(Never::NotThisPc),
        Error::NoRights(Never::Deeper),
        Error::NoRights(Never::Server),
        Error::RightsNotTaken,
        Error::RightsNotPutBack,
        Error::RightsDeclined,
        Error::Changing(name()),
        Error::RunSince(name()),
        Error::RunsElsewhere(name()),
    ]
    .into_iter()
    .chain(
        [
            BadSchedule::Name,
            BadSchedule::Minutes,
            BadSchedule::Time,
            BadSchedule::Day,
            BadSchedule::NoDays,
            BadSchedule::NoSteps,
            BadSchedule::Text,
            BadSchedule::Wait,
            BadSchedule::TooMany,
            BadSchedule::Reserved,
            BadSchedule::Id,
        ]
        .map(Error::BadSchedule),
    )
    .chain(
        [
            BadPlace::InServer,
            BadPlace::HoldsServer,
            BadPlace::AppFolder,
            BadPlace::DriveRoot,
            BadPlace::OtherServer,
            BadPlace::Missing,
            BadPlace::NotWritable,
            BadPlace::Link,
        ]
        .map(Error::BackupPlace),
    )
    .collect()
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
        Problem::Log4jFile {
            file: "oli-log4j2-1.7.xml".into(),
        },
        Problem::EulaNotAccepted,
    ]
}

#[test]
fn a_folder_that_is_in_the_way_is_named() {
    for (spot, name) in [(Spot::Java, " java 폴더"), (Spot::Cache, " cache 폴더")] {
        let notice = explain(&Error::BadPlace(Refused::Taken(spot)));
        assert!(notice.what.contains(name), "{}", notice.what);
    }
}

#[test]
fn what_is_said_about_the_rights_of_a_folder_is_the_table_of_the_design() {
    let said = |error: Error| {
        let notice = explain(&error);
        format!("{} {}", notice.what, notice.fix)
    };
    let not_allowed = Error::NeedsRights {
        folder: PathBuf::from(SECRET),
        what: Use::Java,
    };
    assert_eq!(
        said(not_allowed),
        "관리자 권한을 허용하지 않아 이 폴더를 쓸 수 없습니다. 다시 시도하거나 다른 폴더를 고르세요."
    );
    for why in [
        Never::Drive,
        Never::System,
        Never::OtherUser,
        Never::OthersFiles,
        Never::Link,
        Never::NotThisPc,
        Never::Deeper,
    ] {
        assert_eq!(
            said(Error::NoRights(why)),
            "Windows가 쓰는 폴더입니다. 다른 폴더를 고르세요."
        );
    }
    assert_eq!(
        said(Error::NoRights(Never::Server)),
        "이 폴더에는 쓸 수 없습니다. 서버를 다른 폴더로 옮긴 뒤 불러오세요."
    );
    // What the run could not take back is told by the same words.
    for error in [Error::RightsNotTaken, Error::RightsNotPutBack] {
        assert_eq!(
            said(error),
            "이 폴더의 권한을 바꾸지 못했습니다. 다른 폴더를 고르세요."
        );
    }
    // A no to Windows is not any stop of a piece of work.
    assert_eq!(
        said(Error::RightsDeclined),
        "관리자 권한을 허용하지 않아 이 폴더를 쓸 수 없습니다. 다시 시도하거나 다른 폴더를 고르세요."
    );
    assert_ne!(said(Error::RightsDeclined), said(Error::Cancelled));
}

#[test]
fn a_schedule_that_failed_for_rights_says_so_in_a_few_words() {
    let said = mcsm_manager::messages::explain_run_failure;
    assert_eq!(said("NeedsRights"), "관리자 권한 필요");
    assert_eq!(said("NoRights"), "쓸 수 없는 폴더");
}

#[test]
fn a_file_that_is_no_content_says_what_to_choose() {
    let notice = explain(&Error::NotContent);
    assert_eq!(notice.fix, "jar나 zip 파일을 고르세요.");
}

#[test]
fn every_error_has_what_and_fix() {
    let mut notices: Vec<_> = every_error().iter().map(explain).collect();
    notices.extend(every_error().iter().map(mcsm_manager::explain_copy));
    notices.extend(every_problem().iter().map(explain_problem));
    notices.extend(
        [
            InstallWarning::SpigotHashDiffers,
            InstallWarning::JavaFromOtherVendor(JavaVendor::Adoptium),
            InstallWarning::NotVerified,
            InstallWarning::NoBackupPlan,
            InstallWarning::OldLog4j,
            InstallWarning::LinksLeftOut(2),
            InstallWarning::FilesLeftOut(3),
        ]
        .iter()
        .map(explain_warning),
    );
    notices.extend(explain_start(&StartError::Problems(every_problem())));
    notices.extend(explain_start(&StartError::Other(Error::Offline)));
    notices.extend(
        [
            BrokenWhy::Missing,
            BrokenWhy::Unreadable,
            BrokenWhy::OtherServer,
        ]
        .map(explain_broken),
    );
    for notice in notices {
        let both = format!("{} {}", notice.what, notice.fix);
        assert!(notice.what.ends_with('.'), "{both}");
        assert!(notice.fix.ends_with('.'), "{both}");
        // The program is called the same everywhere.
        assert!(!both.contains('앱'), "{both}");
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
        run.step(cx, |window, _| {
            window.find_by_label(name).description() == Some("고른 서버")
        })
    };
    assert!(selected(&run, cx, "참나무 마을, 켜짐"));
    assert!(run.shows(cx, "참나무 마을 메뉴"));

    run.click(cx, "모드 실험실, 꺼짐");
    assert!(run.shows(cx, "모드 실험실 메뉴"));
    assert!(!run.shows(cx, "참나무 마을 메뉴"));
    assert!(!selected(&run, cx, "참나무 마을, 켜짐"));
    assert!(selected(&run, cx, "모드 실험실, 꺼짐"));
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
    let backend = three();
    // As a real build is, until the launcher is released.
    backend.hide_launcher();
    let run = launch(cx, backend);
    for name in [
        "현황",
        "성능",
        "파일",
        "콘텐츠",
        "설정",
        "백업",
        "예약",
        "연결",
    ] {
        assert!(run.has(cx, name), "{name}");
    }
    assert!(!run.has(cx, "런처"));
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
    assert_eq!(kills(&run), []);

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
    assert_eq!(kills(&run), []);
    run.click(cx, "강제로 끄기");
    assert_eq!(kills(&run), [(OAK.into(), SystemTime::UNIX_EPOCH)]);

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
    assert!(run.shows(cx, "'참나무 마을'을 켜지 않았습니다"));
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
    assert_eq!(kills(&run), []);

    run.click(cx, "강제로 끄기");
    assert_eq!(kills(&run), [(LAB.into(), SystemTime::UNIX_EPOCH)]);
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

    // How large the new try is, is not known yet.
    run.click(cx, "다운로드, 받는 중");
    run.step(cx, |window, cx| window.press("escape", cx));
    assert!(!run.has(cx, "겨울 서버 취소"));
}

/// A window in the notification area costs nothing: what the chosen server uses
/// is not asked for, also when the list is read again meanwhile.
#[gpui_kit::test]
fn a_hidden_window_watches_no_server(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    assert!(run.backend.is_watched(OAK));
    run.set_state(cx, OAK, running());
    run.close(cx);
    assert!(run.window(cx).is_none());
    assert!(!run.backend.is_watched(OAK));

    // Something was made, so the list is read anew.
    let made = JobView {
        server_id: Some(LAB.into()),
        ..job(1, "봄 서버", JobState::Done)
    };
    run.set_jobs(cx, vec![made]);
    assert!(!run.backend.is_watched(OAK));
    assert!(!run.backend.is_watched(LAB));

    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert!(run.window(cx).is_some());
    assert!(run.backend.is_watched(OAK));
}

#[gpui_kit::test]
fn a_reading_is_drawn_only_where_it_shows_something_new(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    let told = Rc::new(Cell::new(0));
    cx.update(|cx| {
        let told = told.clone();
        cx.observe(&run.model, move |_, _| told.set(told.get() + 1))
            .detach();
    });
    let read = |cx: &mut TestAppContext, cpu: f32| {
        let before = told.get();
        let usage = Usage {
            cpu,
            ..Usage::default()
        };
        let overview = Overview {
            usage: Some(usage),
            ..Overview::default()
        };
        run.backend.set_overview(OAK, overview);
        cx.run_until_parked();
        told.get() - before
    };
    let now = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let model = run.model.read(cx);
            model
                .current()
                .unwrap()
                .overview
                .usage
                .map(|usage| usage.cpu)
        })
    };

    assert_eq!(read(cx, 1.0), 1);
    // Told again, the same.
    assert_eq!(read(cx, 1.0), 0);
    assert_eq!(read(cx, 2.0), 1);
    // The performance page shows it too.
    run.click(cx, "성능");
    assert_eq!(read(cx, 3.0), 1);
    // The files and the settings do not, and keep what they show.
    for page in ["파일", "설정"] {
        run.click(cx, page);
        assert_eq!(read(cx, 4.0 + told.get() as f32), 0, "{page}");
    }
    let last = now(cx);
    run.click(cx, "현황");
    assert_eq!(now(cx), last);
    assert!(last.is_some_and(|cpu| cpu > 3.0), "{last:?}");

    // Home shows the players and the memory, and that to a tenth.
    run.click(cx, "홈");
    let read = |cx: &mut TestAppContext, cpu: f32, memory_mb: u32| {
        let before = told.get();
        let usage = Usage {
            cpu,
            memory_mb,
            net: None,
        };
        let overview = Overview {
            usage: Some(usage),
            ..Overview::default()
        };
        run.backend.set_overview(OAK, overview);
        cx.run_until_parked();
        told.get() - before
    };
    assert_eq!(read(cx, 1.0, 2048), 1);
    assert_eq!(read(cx, 9.0, 2048), 0, "the processor");
    assert_eq!(read(cx, 9.0, 2050), 0, "too little to see");
    assert_eq!(read(cx, 9.0, 3072), 1);
}

#[gpui_kit::test]
fn app_settings_hides_nav(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.click_id(cx, "app-settings");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::AppSettings);
    assert!(!run.shows(cx, "참나무 마을 메뉴"));
    assert!(!run.has(cx, "켜기"));
    let selected = run.step(cx, |window, _| {
        let tile = window.find_by_label("참나무 마을, 꺼짐");
        tile.description() == Some("고른 서버")
    });
    assert!(!selected, "no white mark beside a server");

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
    assert_eq!(kills(&run), []);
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
fn a_server_that_is_left_running_stays_so_on_every_page(cx: &mut TestAppContext) {
    let backend = three();
    backend.leave_running(OAK, SystemTime::now());
    let run = launch(cx, backend);
    run.click(cx, "그대로 두기");
    assert!(run.has(cx, "참나무 마을, 구동기 밖에서 켜져 있음"));
    for page in ["현황", "성능", "파일", "설정"] {
        run.click(cx, page);
        assert!(run.has(cx, "구동기 밖에서 켜져 있음"), "{page}");
        assert!(run.shows(cx, "여기서는 저장하고 끌 수 없습니다"), "{page}");
        assert!(!run.has(cx, "켜기") && !run.has(cx, "끄기"), "{page}");
        assert!(run.disabled(cx, "다시 시작"), "{page}");
        assert!(run.has(cx, "강제로 끄기"), "{page}");
    }
    run.click(cx, "서버 실행");
    assert!(run.disabled(cx, "목록에서 빼기"));
    assert!(run.disabled(cx, "휴지통으로 보내기"));
    run.click(cx, "현황");
    let tree = run.step(cx, |window, _| a11y_tree(window).to_string());
    assert!(tree.contains("명령어를 보낼 수 없습니다"), "{tree}");

    // The way back to the question, which does nothing by itself.
    run.click_id(cx, "power");
    assert!(run.has(cx, "그대로 두기"));
    assert_eq!(run.count(&Call::KillOrphan(OAK.into())), 0);
    run.click(cx, "그대로 두기");

    // One that cannot be ended stays what it is.
    run.click_id(cx, "power");
    run.backend.fail_next_kill(Error::NotRunning(OAK.into()));
    answer_yes(&run, cx);
    assert!(run.shows(cx, "남은 서버를 끄지 못했습니다"));
    run.click_id(cx, "dialog-cancel");
    assert!(run.has(cx, "구동기 밖에서 켜져 있음"));

    run.click_id(cx, "power");
    answer_yes(&run, cx);
    assert_eq!(run.count(&Call::KillOrphan(OAK.into())), 2);
    assert!(run.has(cx, "켜기"));
    assert!(!run.shows(cx, "여기서는 저장하고 끌 수 없습니다"));
}

/// Answers the model's question, whose button is called like the one behind it.
fn answer_yes(run: &Run, cx: &mut TestAppContext) {
    let number = number_of_question(run, cx);
    run.model
        .update(cx, |model, cx| model.answer(number, true, cx));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn quitting_neither_waits_for_a_left_server_nor_tells_it_anything(cx: &mut TestAppContext) {
    let backend = three();
    close_stops_servers(&backend);
    backend.leave_running(OAK, SystemTime::now());
    let run = launch(cx, backend);
    run.click(cx, "그대로 두기");
    assert_eq!(run.desktop.live.get(), 0);
    run.set_state(cx, LAB, running());
    run.close(cx);
    assert!(run.shows(cx, "서버 1개를 저장하고 끄는 중"));
    assert_eq!(run.count(&Call::Stop(OAK.into())), 0);
    assert_eq!(run.count(&Call::Stop(LAB.into())), 1);
    run.set_state(cx, LAB, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn the_question_about_a_left_server_goes_when_it_ends(cx: &mut TestAppContext) {
    let backend = three();
    backend.leave_running(OAK, SystemTime::now());
    let run = launch(cx, backend);
    assert!(run.has(cx, "그대로 두기"));
    run.set_state(cx, OAK, RunState::Stopped);
    assert!(!run.has(cx, "그대로 두기"));
    assert!(run.has(cx, "켜기"));
}

#[gpui_kit::test]
fn nothing_is_done_to_a_server_that_is_not_known_yet(cx: &mut TestAppContext) {
    let backend = three();
    backend.set_state(OAK, RunState::Unknown);
    let run = launch(cx, backend);
    assert!(run.has(cx, "참나무 마을, 확인하는 중"));
    assert!(run.disabled(cx, "켜기"));
    assert!(run.disabled(cx, "다시 시작"));
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    assert!(run.disabled(cx, "목록에서 빼기"));
    assert!(run.disabled(cx, "휴지통으로 보내기"));
    run.set_state(cx, OAK, RunState::Stopped);
    assert!(!run.disabled(cx, "켜기"));
}

#[gpui_kit::test]
fn a_broken_server_is_shown_with_its_reason(cx: &mut TestAppContext) {
    let backend = three();
    backend.break_server(LAB, BrokenWhy::Missing);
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
    run.backend.break_server(OAK, BrokenWhy::Unreadable);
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
    // What is said about a folder that cannot be removed yet is true of it.
    assert!(
        run.shows(cx, "새로 만들던 서버는 지웁니다."),
        "{:?}",
        run.names(cx)
    );
    assert!(
        !run.shows(cx, "지금 받는 것은 취소합니다"),
        "the title asks that"
    );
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
    // The one stop of all began with the question of Windows, not here.
    assert_eq!(run.count(&Call::Stop(OAK.into())), 0);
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

/// Presses Tab until everything named here has had the focus.
fn tab_reaches(run: &Run, cx: &mut TestAppContext, names: &[&str]) {
    let mut reached = std::collections::BTreeSet::new();
    for _ in 0..24 {
        run.step(cx, |window, cx| window.press("tab", cx));
        run.step(cx, |window, _| {
            for name in names {
                if window.find_by_label(name).focused() == Some(true) {
                    reached.insert(name.to_string());
                }
            }
        });
    }
    assert_eq!(reached.len(), names.len(), "{names:?}: {reached:?}");
}

/// Presses Tab until the two buttons of the dialog on the screen, or its one,
/// have had the focus.
fn tab_reaches_the_dialog(run: &Run, cx: &mut TestAppContext, what: &str, answers: bool) {
    let (mut cancel, mut action) = (false, false);
    for _ in 0..8 {
        run.step(cx, |window, cx| window.press("tab", cx));
        run.step(cx, |window, _| {
            cancel |= window.find("dialog-cancel").focused() == Some(true);
            if answers {
                action |= window.find(("dialog-action", 0usize)).focused() == Some(true);
            }
        });
    }
    assert!(cancel && action == answers, "{what}: {cancel} {action}");
}

#[gpui_kit::test]
fn the_keyboard_walks_through_the_list_of_downloads(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    let mut done = job(3, "여름 서버", JobState::Done);
    done.server_id = Some(LAB.into());
    let failed = job(2, "봄 서버", JobState::Failed(Arc::new(Error::Offline)));
    run.set_jobs(cx, vec![downloading(1, "겨울 서버"), failed, done]);
    run.click(cx, "다운로드, 받는 중 62%");
    tab_reaches(
        &run,
        cx,
        &[
            "끝난 항목 지우기",
            "겨울 서버 취소",
            "봄 서버 다시 시도",
            "여름 서버, 다 만들었습니다",
        ],
    );
}

#[gpui_kit::test]
fn the_keyboard_walks_through_every_dialog(cx: &mut TestAppContext) {
    // A stop that takes long.
    let run = launch(cx, three());
    run.set_state(cx, OAK, stopping(true));
    tab_reaches_the_dialog(&run, cx, "overdue", true);

    // Too little memory.
    let run = launch(cx, three());
    run.backend
        .fail_next_start(StartError::Problems(vec![Problem::LowMemory {
            need_mb: 8192,
            free_mb: 4096,
        }]));
    run.click(cx, "켜기");
    tab_reaches_the_dialog(&run, cx, "memory", true);

    // Something that did not work.
    let run = launch(cx, three());
    run.backend
        .fail_next_start(StartError::Problems(vec![Problem::PortBusy {
            port: 25565,
        }]));
    run.click(cx, "켜기");
    tab_reaches_the_dialog(&run, cx, "failed", false);

    // Downloads that would be cancelled.
    let backend = three();
    close_stops_servers(&backend);
    let run = launch(cx, backend);
    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
    run.close(cx);
    tab_reaches_the_dialog(&run, cx, "downloads", true);

    // Servers that were left running.
    let backend = three();
    backend.set_orphans(vec![Orphan {
        server_id: OAK.into(),
        pid: 4,
        started: SystemTime::UNIX_EPOCH,
    }]);
    let run = launch(cx, backend);
    tab_reaches_the_dialog(&run, cx, "orphans", true);

    // A window that was only made small.
    let run = launch(cx, three());
    run.desktop.no_tray.set(true);
    run.set_state(cx, OAK, running());
    run.close(cx);
    tab_reaches_the_dialog(&run, cx, "made small", false);
}

// Findings of the review

/// The number of the question on the screen, which its buttons answer by.
fn number_of_question(run: &Run, cx: &mut TestAppContext) -> u64 {
    cx.read(|cx| run.model.read(cx).question().map(|(number, _)| number))
        .expect("a question")
}

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn overdue_since(seconds: u64) -> RunState {
    RunState::Stopping {
        since: at(seconds),
        overdue: true,
    }
}

fn update(
    run: &Run,
    cx: &mut TestAppContext,
    f: impl FnOnce(&mut AppModel, &mut Context<AppModel>),
) {
    cx.update(|cx| run.model.update(cx, f));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_yes_to_forcing_counts_only_for_the_stop_it_was_asked_about(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, overdue_since(1));
    let shown = number_of_question(&run, cx);
    // It ended, was started again, and that stop takes long too.
    run.set_state(cx, OAK, overdue_since(2));
    // The yes of the dialog that was on the screen before comes late.
    update(&run, cx, |model, cx| model.answer(shown, true, cx));
    assert_eq!(kills(&run), []);
    assert!(run.has(cx, "강제로 끄기"), "the new one is still asked");
    run.click(cx, "강제로 끄기");
    assert_eq!(kills(&run), [(OAK.into(), at(2))]);
}

#[gpui_kit::test]
fn a_force_stop_that_failed_is_asked_again_with_the_reason(cx: &mut TestAppContext) {
    let error = || Error::Io {
        path: PathBuf::from("java.exe"),
        source: std::io::ErrorKind::PermissionDenied.into(),
    };
    let run = launch(cx, three());
    run.set_state(cx, OAK, stopping(true));
    run.backend.fail_next_kill(error());
    run.click(cx, "강제로 끄기");
    assert_eq!(kills(&run).len(), 1);
    assert!(run.has(cx, "강제로 끄기"), "it is asked again");
    assert!(run.has(cx, "계속 기다리기"));
    assert!(run.shows(cx, "강제로 끄지 못했습니다"));
    assert!(
        run.shows(cx, &explain(&error()).what),
        "{:?}",
        run.names(cx)
    );
    cx.executor().advance_clock(Duration::from_secs(600));
    cx.run_until_parked();
    assert_eq!(kills(&run).len(), 1, "no yes is assumed");

    run.click(cx, "강제로 끄기");
    assert_eq!(
        kills(&run),
        [
            (OAK.into(), SystemTime::UNIX_EPOCH),
            (OAK.into(), SystemTime::UNIX_EPOCH)
        ]
    );

    // The reason goes with its stop, not with a later one.
    run.set_state(cx, LAB, stopping(true));
    run.backend.fail_next_kill(error());
    run.click(cx, "강제로 끄기");
    assert!(run.shows(cx, "강제로 끄지 못했습니다"));
    run.set_state(cx, LAB, RunState::Stopped);
    run.set_state(cx, OAK, overdue_since(5));
    assert!(
        !run.shows(cx, "강제로 끄지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn a_shutdown_counts_down_the_servers_it_waits_for(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    run.set_state(cx, LAB, running());
    update(&run, cx, |model, cx| model.session_ending(cx));
    assert!(run.shows(cx, "서버 2개를 저장하고 끄는 중"));
    run.set_state(cx, OAK, RunState::Stopped);
    assert!(run.shows(cx, "서버 1개를 저장하고 끄는 중"));
    assert_eq!(run.desktop.quits.get(), 0);
    run.set_state(cx, LAB, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_quit_that_was_asked_for_outlives_a_shutdown_that_is_called_off(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    update(&run, cx, |model, cx| model.quit_from_tray(cx));
    update(&run, cx, |model, cx| model.session_ending(cx));
    update(&run, cx, |model, cx| model.session_cancelled(cx));
    assert!(run.shows(cx, "서버 1개를 저장하고 끄는 중"));
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn no_start_is_let_in_from_the_moment_the_end_is_decided(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    run.close(cx);
    assert!(!run.backend.refuses_starts(), "it only hides");
    update(&run, cx, |model, cx| model.quit_from_tray(cx));
    assert!(run.backend.refuses_starts());

    // Without a server. One that began, unheard, is stopped before the app leaves.
    let run = launch(cx, three());
    run.backend.set_state(OAK, running());
    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    assert!(run.backend.refuses_starts());
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0);
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn without_a_tray_icon_closing_makes_the_window_small(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.desktop.no_tray.set(true);
    run.set_state(cx, OAK, running());
    run.close(cx);
    assert!(run.window(cx).is_some(), "it can be brought back");
    assert_eq!(run.desktop.minimized.get(), 1);
    assert_eq!(*run.desktop.notices.borrow(), []);
    assert!(!run.backend.settings_now().tray_notice_shown);
    assert!(run.shows(cx, "작업 표시줄"), "{:?}", run.names(cx));
    assert!(!run.shows(cx, "알림 영역"), "there is no icon to promise");
    assert_eq!(run.desktop.quits.get(), 0);

    // Explorer takes the icon later.
    run.desktop.no_tray.set(false);
    run.close(cx);
    assert!(run.window(cx).is_none());
    assert_eq!(*run.desktop.notices.borrow(), [Notification::StillRunning]);
    update(&run, cx, |model, cx| model.show_window(cx));
    assert!(!run.shows(cx, "작업 표시줄"), "that is over");
}

#[gpui_kit::test]
fn without_a_tray_icon_a_window_brought_back_stays(cx: &mut TestAppContext) {
    for brought_back in [false, true] {
        let run = launch(cx, DemoBackend::new());
        run.desktop.no_tray.set(true);
        run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
        run.close(cx);
        assert_eq!(run.desktop.minimized.get(), 1);
        if brought_back {
            let window = run.open(cx);
            VisualTestContext::from_window(window, cx).deactivate_window();
            cx.update_window(window, |_, window, _| window.activate_window())
                .unwrap();
            cx.run_until_parked();
        }
        run.set_jobs(cx, vec![job(1, "겨울 서버", JobState::Done)]);
        assert_eq!(run.desktop.quits.get(), usize::from(!brought_back));
    }
}

#[gpui_kit::test]
fn only_the_list_asked_for_last_counts(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.backend.hold_list();
    update(&run, cx, |model, cx| model.reload(cx));
    let older = run.backend.gate_of_lists().unwrap();
    run.backend.stop_holding_lists();
    run.backend.add_server("new", "새 서버");
    update(&run, cx, |model, cx| model.reload(cx));
    assert!(run.has(cx, "새 서버, 꺼짐"));

    older.send_replace(false);
    cx.run_until_parked();
    assert!(
        run.has(cx, "새 서버, 꺼짐"),
        "the older list is out of date"
    );
}

#[gpui_kit::test]
fn a_server_chosen_before_it_is_listed_stays_chosen(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    let selected = |cx: &mut TestAppContext| {
        cx.read(|cx| run.model.read(cx).selected().map(|item| item.id.clone()))
    };
    // A list without it is on its way when it is chosen.
    run.backend.hold_list();
    update(&run, cx, |model, cx| model.reload(cx));
    run.backend.add_server("new", "새 서버");
    update(&run, cx, |model, cx| model.select("new", cx));
    run.backend.release_list();
    cx.run_until_parked();
    run.backend.gate_of_lists().unwrap().send_replace(false);
    cx.run_until_parked();
    assert_eq!(selected(cx).as_deref(), Some("new"));

    // One that no list read since has is given up.
    run.backend.stop_holding_lists();
    update(&run, cx, |model, cx| model.select("gone", cx));
    assert_eq!(selected(cx).as_deref(), Some(OAK));
}

#[gpui_kit::test]
fn a_running_server_that_cannot_be_read_says_why(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, running());
    run.backend.break_server(OAK, BrokenWhy::Unreadable);
    update(&run, cx, |model, cx| model.reload(cx));
    let why = explain_broken(BrokenWhy::Unreadable);
    assert!(run.has(cx, "참나무 마을, 켜짐"));
    assert!(run.shows(cx, &why.what), "{:?}", run.names(cx));
    assert!(run.has(cx, "끄기"));
    assert!(!run.has(cx, "다시 시작"));
    assert!(!run.shows(cx, "참나무 마을 메뉴"));

    run.set_state(cx, OAK, RunState::Stopped);
    assert!(run.has(cx, "참나무 마을, 열 수 없음"), "as any broken one");
    assert!(run.shows(cx, &why.what));
    assert!(!run.has(cx, "켜기"));
    assert!(!run.has(cx, "끄기"));
}

#[gpui_kit::test]
fn a_folder_with_another_server_can_be_added_anew(cx: &mut TestAppContext) {
    let backend = three();
    backend.break_server(OAK, BrokenWhy::OtherServer);
    let run = launch(cx, backend);
    assert!(run.shows(cx, "이 폴더에 다른 서버가 있습니다"));
    assert!(!run.has(cx, "켜기"));
    assert!(run.has(cx, "목록에서 빼기"));
    let dir = cx.read(|cx| run.model.read(cx).servers()[0].dir.clone());

    run.click(cx, "목록에서 빼고 새로 추가");

    let calls = run.calls();
    assert!(calls.contains(&Call::Forget(OAK.into())), "{calls:?}");
    assert!(calls.contains(&Call::InspectFolder(dir)), "{calls:?}");
    cx.read(|cx| assert_eq!(run.model.read(cx).page(), Page::AddServer));
}

#[gpui_kit::test]
fn a_download_that_failed_before_does_not_keep_the_app(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    let failed = || job(1, "봄 서버", JobState::Failed(Arc::new(Error::Offline)));
    run.set_jobs(cx, vec![failed(), downloading(2, "겨울 서버")]);
    run.close(cx);
    run.set_jobs(cx, vec![failed(), job(2, "겨울 서버", JobState::Done)]);
    assert_eq!(run.desktop.quits.get(), 1);
    assert_eq!(*run.desktop.notices.borrow(), []);
}

#[gpui_kit::test]
fn the_last_settings_are_written_before_the_app_ends(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.backend.hold_saves();
    update(&run, cx, |model, cx| model.toggle_fold(cx));
    update(&run, cx, |model, cx| model.quit_from_tray(cx));
    assert_eq!(run.desktop.quits.get(), 0, "not before it is written");
    run.backend.release_saves();
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
    assert!(run.backend.settings_now().nav_folded);
}

#[gpui_kit::test]
fn a_save_that_hangs_holds_the_end_up_for_two_seconds_at_most(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.backend.hold_saves();
    update(&run, cx, |model, cx| model.toggle_fold(cx));
    run.close(cx);
    cx.executor().advance_clock(Duration::from_millis(1900));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0);
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
}

/// The line that shows where the keyboard is goes around the control, and none
/// of it is cut off.
fn assert_focus_shows(run: &Run, cx: &mut TestAppContext, name: &str) {
    let mut found = false;
    for _ in 0..40 {
        run.step(cx, |window, cx| window.press("tab", cx));
        found = run.step(cx, |window, _| {
            window.find_by_label(name).focused() == Some(true)
        });
        if found {
            break;
        }
    }
    assert!(found, "{name}");
    run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let control = window.find_by_label(name).bounds();
        let mut around = None;
        for quad in window.painted_quads() {
            let widths = &quad.border_widths;
            if [widths.top, widths.right, widths.bottom, widths.left]
                .iter()
                .all(|width| width.0 == 0.)
            {
                continue;
            }
            // The line is painted in pieces, each clipped to its own part and
            // to what is around it. What is seen of them has to close.
            let seen = quad.bounds.intersect(&quad.content_mask.bounds);
            if seen.size.width.0 <= 0. || seen.size.height.0 <= 0. {
                continue;
            }
            let seen = seen.map(|part| px(part.0 / scale));
            around = Some(around.map_or(seen, |all: gpui_kit::Bounds<_>| all.union(&seen)));
        }
        assert_eq!(around, Some(control.dilate(px(4.))), "{name}");
    });
}

#[gpui_kit::test]
fn the_keyboard_focus_shows_in_the_list_of_downloads(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    let mut done = job(3, "여름 서버", JobState::Done);
    done.server_id = Some(LAB.into());
    run.set_jobs(cx, vec![downloading(1, "겨울 서버"), done]);
    run.click(cx, "다운로드, 받는 중 62%");
    assert_focus_shows(&run, cx, "여름 서버, 다 만들었습니다");
    assert_focus_shows(&run, cx, "겨울 서버 취소");
}

#[gpui_kit::test]
fn focus_stays_with_its_server_when_the_list_changes(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    for _ in 0..24 {
        run.step(cx, |window, cx| window.press("tab", cx));
        if run.step(cx, |window, _| {
            window.find_by_label("건축 서버, 꺼짐").focused() == Some(true)
        }) {
            break;
        }
    }
    drop(run.backend.forget(OAK));
    update(&run, cx, |model, cx| model.reload(cx));
    let focused = run.step(cx, |window, _| {
        window.find_by_label("건축 서버, 꺼짐").focused()
    });
    assert_eq!(focused, Some(true));
}

// Findings of the second review

fn io_error() -> Error {
    Error::Io {
        path: PathBuf::from("java.exe"),
        source: std::io::ErrorKind::PermissionDenied.into(),
    }
}

#[gpui_kit::test]
fn a_renewed_question_is_another_even_if_it_says_the_same(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_state(cx, OAK, stopping(true));
    run.backend.fail_next_kill(io_error());
    run.click(cx, "강제로 끄기");
    // The question is back with the reason. It is answered, and fails alike.
    let shown = number_of_question(&run, cx);
    run.backend.fail_next_kill(io_error());
    update(&run, cx, |model, cx| model.answer(shown, true, cx));
    assert_eq!(kills(&run).len(), 2);
    assert_ne!(number_of_question(&run, cx), shown);
    // The same answer once more, to the question that is gone.
    update(&run, cx, |model, cx| model.answer(shown, true, cx));
    assert_eq!(kills(&run).len(), 2);
    assert!(run.has(cx, "강제로 끄기"), "the renewed one still waits");
}

/// The end is decided while the last settings are still being written.
fn ending(cx: &mut TestAppContext) -> Run {
    let run = launch(cx, three());
    run.backend.hold_saves();
    update(&run, cx, |model, cx| model.toggle_fold(cx));
    update(&run, cx, |model, cx| model.quit_from_tray(cx));
    assert_eq!(run.desktop.quits.get(), 0);
    run
}

#[gpui_kit::test]
fn the_shell_takes_no_orders_once_the_end_is_decided(cx: &mut TestAppContext) {
    let run = ending(cx);
    assert!(!run.has(cx, "켜기"));
    assert!(!run.has(cx, "서버 추가"));
    assert!(run.shows(cx, "설정을 저장하는 중"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn the_end_names_the_settings_when_a_later_download_is_not_waited_for(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
    run.close(cx);
    run.backend.hold_saves();
    update(&run, cx, |model, cx| model.toggle_fold(cx));
    let done = job(1, "겨울 서버", JobState::Done);
    run.set_jobs(cx, vec![done, downloading(2, "봄 서버")]);
    assert_eq!(run.desktop.quits.get(), 0);
    update(&run, cx, |model, cx| model.show_window(cx));
    assert!(run.shows(cx, "설정을 저장하는 중"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn the_end_names_the_settings_when_windows_does_not_wait_for_a_download(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
    run.backend.hold_saves();
    update(&run, cx, |model, cx| model.toggle_fold(cx));
    run.set_state(cx, OAK, running());
    update(&run, cx, |model, cx| model.session_ending(cx));
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(run.desktop.quits.get(), 0);
    assert!(run.shows(cx, "설정을 저장하는 중"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn the_end_names_the_download_it_waits_for(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
    update(&run, cx, |model, cx| model.quit_from_tray(cx));
    let asked = number_of_question(&run, cx);
    update(&run, cx, |model, cx| model.answer(asked, true, cx));
    assert_eq!(run.desktop.quits.get(), 0);
    assert!(
        run.shows(cx, "받던 파일을 정리하는 중"),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn a_start_does_not_slip_into_the_end(cx: &mut TestAppContext) {
    let run = ending(cx);
    update(&run, cx, |model, cx| model.start(OAK, false, cx));
    update(&run, cx, |model, cx| model.restart(OAK, cx));
    update(&run, cx, |model, cx| model.retry_job(1, cx));
    let ordered = run
        .calls()
        .into_iter()
        .filter(|call| matches!(call, Call::Start(..) | Call::Restart(_) | Call::RetryJob(_)));
    assert_eq!(ordered.count(), 0);
    run.backend.release_saves();
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn the_end_looks_again_for_a_server_that_came_up(cx: &mut TestAppContext) {
    for written in [true, false] {
        let run = ending(cx);
        run.set_state(
            cx,
            OAK,
            RunState::Starting {
                since: SystemTime::now(),
            },
        );
        if written {
            run.backend.release_saves();
        }
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(run.desktop.quits.get(), 0, "written: {written}");
        assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
        run.set_state(cx, OAK, RunState::Stopped);
        assert_eq!(run.desktop.quits.get(), 1);
    }
}

#[gpui_kit::test]
fn the_end_looks_again_for_a_download_that_began(cx: &mut TestAppContext) {
    let run = ending(cx);
    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
    run.backend.release_saves();
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0);
    run.set_jobs(cx, vec![job(1, "겨울 서버", JobState::Done)]);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_shutdown_called_off_while_settings_are_written_keeps_the_app(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    run.backend.hold_saves();
    update(&run, cx, |model, cx| model.toggle_fold(cx));
    run.set_state(cx, OAK, running());
    update(&run, cx, |model, cx| model.session_ending(cx));
    run.set_state(cx, OAK, RunState::Stopped);
    update(&run, cx, |model, cx| model.session_cancelled(cx));
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0, "no one asked for the end");
    assert!(run.has(cx, "켜기"));
}

#[gpui_kit::test]
fn only_the_downloads_of_the_close_are_waited_for(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
    run.close(cx);
    let done = job(1, "겨울 서버", JobState::Done);
    run.set_jobs(cx, vec![done, downloading(2, "봄 서버")]);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn without_a_tray_icon_a_failed_download_is_told_in_the_window(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    run.desktop.no_tray.set(true);
    run.set_jobs(cx, vec![downloading(1, "겨울 서버")]);
    run.close(cx);
    let failed = JobState::Failed(Arc::new(Error::Offline));
    run.set_jobs(cx, vec![job(1, "겨울 서버", failed)]);
    assert_eq!(run.desktop.quits.get(), 0);
    assert_eq!(*run.desktop.notices.borrow(), [], "nobody would see it");
    cx.read(|cx| {
        let asked = run.model.read(cx).question().map(|(_, question)| question);
        assert!(
            matches!(asked, Some(Question::Failed { title, .. }) if title == "받지 못한 것이 있습니다"),
            "{asked:?}"
        );
    });
    assert!(run.shows(cx, &explain(&Error::Offline).what));
}

/// How far the upper left corner of the ground of the page is rounded, or
/// `None` while a menu stands beside the rail.
fn page_corner(run: &Run, cx: &mut TestAppContext) -> Option<Pixels> {
    run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let at = point(size::RAIL, size::TITLE_BAR);
        let ground = Background::from(color::MAIN);
        // A round shape is painted in pieces, of which some are square.
        window
            .painted_quads()
            .iter()
            .filter(|quad| {
                let origin = quad.bounds.origin.map(|part| px(part.0 / scale));
                quad.background == ground && origin == at
            })
            .map(|quad| px(quad.corner_radii.top_left.0 / scale))
            .reduce(|one, other| one.max(other))
    })
}

#[gpui_kit::test]
fn every_page_without_a_menu_has_a_round_corner(cx: &mut TestAppContext) {
    let backend = three();
    backend.break_server(LAB, BrokenWhy::Missing);
    let run = launch(cx, backend);
    for page in [Page::Home, Page::AddServer, Page::AppSettings] {
        cx.update(|cx| run.model.update(cx, |model, cx| model.open(page, cx)));
        cx.run_until_parked();
        assert_eq!(page_corner(&run, cx), Some(radius::NAV), "{page:?}");
    }
    // A server that cannot be read has no menu either.
    run.click(cx, "모드 실험실, 열 수 없음");
    assert_eq!(page_corner(&run, cx), Some(radius::NAV), "a broken server");
    // With a menu the corner is its, and the page lies against it.
    run.click(cx, "참나무 마을, 꺼짐");
    assert_eq!(page_corner(&run, cx), None, "the menu is there");
}

#[gpui_kit::test]
fn the_head_of_a_page_without_buttons_is_as_high_as_one_with_them(cx: &mut TestAppContext) {
    let run = launch(cx, three());
    let heights = [Page::Home, Page::AddServer, Page::AppSettings].map(|page| {
        cx.update(|cx| run.model.update(cx, |model, cx| model.open(page, cx)));
        cx.run_until_parked();
        run.step(cx, |window, _| {
            window.find("page-head").bounds().size.height
        })
    });
    assert_eq!(heights, [size::CONTROL; 3]);
}

// [끄기] and [다시 시작] with players on the server: the user is asked first.

const ASK_STOP: &str = "'참나무 마을' 서버를 끌까요?";
const ASK_RESTART: &str = "'참나무 마을' 서버를 다시 시작할까요?";
const FOUR: &str = "4명이 접속해 있습니다";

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

fn answer(run: &Run, cx: &mut TestAppContext) {
    run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
}

fn running_with(cx: &mut TestAppContext, online: u32) -> Run {
    let run = launch(cx, three());
    run.set_state(
        cx,
        OAK,
        RunState::Running {
            since: SystemTime::now(),
        },
    );
    set_players(&run, cx, online);
    run
}

#[gpui_kit::test]
fn stop_of_the_head_asks_while_someone_is_on(cx: &mut TestAppContext) {
    let run = running_with(cx, 4);
    run.click_id(cx, "power");
    assert!(run.has(cx, ASK_STOP));
    assert!(run.has(cx, FOUR));
    assert_eq!(run.count(&Call::Stop(OAK.into())), 0);

    run.click_id(cx, "dialog-cancel");
    assert!(!run.has(cx, ASK_STOP));
    assert_eq!(run.count(&Call::Stop(OAK.into())), 0);

    run.click_id(cx, "power");
    answer(&run, cx);
    assert!(!run.has(cx, ASK_STOP));
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
}

#[gpui_kit::test]
fn restart_of_the_head_asks_too(cx: &mut TestAppContext) {
    let run = running_with(cx, 4);
    run.click_id(cx, "restart");
    assert!(run.has(cx, ASK_RESTART));
    assert!(run.has(cx, FOUR));
    assert_eq!(run.count(&Call::Restart(OAK.into())), 0);
    answer(&run, cx);
    assert_eq!(run.count(&Call::Restart(OAK.into())), 1);
}

#[gpui_kit::test]
fn with_nobody_on_both_act_at_once(cx: &mut TestAppContext) {
    let run = running_with(cx, 0);
    run.click_id(cx, "restart");
    assert!(!run.has(cx, ASK_RESTART));
    assert_eq!(run.count(&Call::Restart(OAK.into())), 1);
    run.set_state(
        cx,
        OAK,
        RunState::Running {
            since: SystemTime::now(),
        },
    );
    run.click_id(cx, "power");
    assert!(!run.has(cx, ASK_STOP));
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
}

#[gpui_kit::test]
fn the_menu_of_a_server_asks_too(cx: &mut TestAppContext) {
    let run = running_with(cx, 4);
    run.step(cx, |window, cx| window.right_click("server-oak", cx));
    run.click_id(cx, "menu-stop");
    assert!(run.has(cx, ASK_STOP));
    assert_eq!(run.count(&Call::Stop(OAK.into())), 0);
    run.click_id(cx, "dialog-cancel");

    run.step(cx, |window, cx| window.right_click("server-oak", cx));
    run.click_id(cx, "menu-restart");
    assert!(run.has(cx, ASK_RESTART));
    assert_eq!(run.count(&Call::Restart(OAK.into())), 0);
}

#[gpui_kit::test]
fn home_asks_about_a_server_whose_page_is_not_shown(cx: &mut TestAppContext) {
    let run = running_with(cx, 4);
    run.model.update(cx, |model, cx| model.open(Page::Home, cx));
    cx.run_until_parked();
    run.click(cx, "참나무 마을 끄기");
    assert!(run.has(cx, ASK_STOP));
    assert!(run.has(cx, FOUR));
    assert_eq!(run.count(&Call::Stop(OAK.into())), 0);
}

#[gpui_kit::test]
fn the_line_goes_when_the_last_one_leaves_and_a_second_press_asks_once(cx: &mut TestAppContext) {
    let run = running_with(cx, 1);
    // Pressed twice before the question is there.
    run.step(cx, |window, cx| {
        window.click("power", cx);
        window.click("power", cx);
    });
    assert!(run.has(cx, "1명이 접속해 있습니다"));
    set_players(&run, cx, 0);
    assert!(run.has(cx, ASK_STOP));
    assert!(!run.has(cx, "1명이 접속해 있습니다"));

    answer(&run, cx);
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
    // No second question lay behind the first.
    assert!(!run.has(cx, ASK_STOP));
}

#[gpui_kit::test]
fn an_answer_for_a_server_that_is_off_by_then_does_nothing(cx: &mut TestAppContext) {
    let run = running_with(cx, 4);
    run.click_id(cx, "restart");
    run.set_state(cx, OAK, RunState::Stopped);
    answer(&run, cx);
    assert_eq!(run.count(&Call::Restart(OAK.into())), 0);
}

/// The server ends and is run anew.
fn run_anew(run: &Run, cx: &mut TestAppContext) {
    run.set_state(cx, OAK, RunState::Stopped);
    run.set_state(cx, OAK, running());
}

#[gpui_kit::test]
fn a_yes_stops_or_restarts_no_later_run_than_the_one_asked_about(cx: &mut TestAppContext) {
    let run = running_with(cx, 4);
    run.click_id(cx, "power");
    run_anew(&run, cx);
    answer(&run, cx);
    assert_eq!(run.count(&Call::Stop(OAK.into())), 0);

    // The answer let the server go, so the next press is heard.
    run.click_id(cx, "restart");
    assert!(run.has(cx, ASK_RESTART));
    run_anew(&run, cx);
    answer(&run, cx);
    assert_eq!(run.count(&Call::Restart(OAK.into())), 0);
}

#[gpui_kit::test]
fn a_run_that_ends_while_who_is_on_is_looked_up_is_left_alone(cx: &mut TestAppContext) {
    let run = running_with(cx, 0);
    run.backend.hold_overview();
    run.click_id(cx, "power");
    run_anew(&run, cx);
    run.backend.release_overview();
    cx.run_until_parked();
    assert_eq!(run.count(&Call::Stop(OAK.into())), 0);
}

#[gpui_kit::test]
fn a_second_press_while_who_is_on_is_looked_up_does_nothing(cx: &mut TestAppContext) {
    let run = running_with(cx, 0);
    run.backend.hold_overview();
    run.click_id(cx, "power");
    run.click_id(cx, "power");
    run.click_id(cx, "restart");
    run.backend.release_overview();
    cx.run_until_parked();
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
    assert_eq!(run.count(&Call::Restart(OAK.into())), 0);
}

#[gpui_kit::test]
fn a_window_opened_meanwhile_leaves_the_server_alone(cx: &mut TestAppContext) {
    for online in [0, 4] {
        let run = running_with(cx, online);
        run.backend.hold_overview();
        run.click_id(cx, "power");
        run.step(cx, |window, cx| {
            mcsm_ui::dialog("다른 창").cancel_first().open(window, cx)
        });
        run.backend.release_overview();
        cx.run_until_parked();
        assert!(!run.has(cx, ASK_STOP));
        assert_eq!(run.count(&Call::Stop(OAK.into())), 0);

        // Nothing is left waiting: the next press is heard.
        run.click_id(cx, "dialog-cancel");
        run.click_id(cx, "power");
        assert_eq!(run.has(cx, ASK_STOP), online > 0);
        assert_eq!(run.count(&Call::Stop(OAK.into())), usize::from(online == 0));
    }
}

#[gpui_kit::test]
fn a_server_that_is_new_in_the_list_of_the_running_fades_in(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.step(cx, |window, cx| window.click("home", cx));
    run.click(cx, "켜짐");
    cx.update(|cx| cx.set_reduce_motion(false));
    let asks_for_frames = |cx: &mut TestAppContext| {
        let window = run.open(cx);
        cx.update_window(window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            window.simulate_next_frame(cx) > 0
        })
        .unwrap()
    };
    let rest = |cx: &mut TestAppContext| {
        for _ in 0..2 {
            cx.executor().advance_clock(Duration::from_secs(1));
            run.step(cx, |_, _| ());
        }
    };
    rest(cx);
    assert!(!asks_for_frames(cx));
    let since = SystemTime::now();
    run.backend.set_state(LAB, RunState::Running { since });
    cx.run_until_parked();
    assert!(asks_for_frames(cx));
    rest(cx);
    assert!(!asks_for_frames(cx));
}

#[gpui_kit::test]
fn the_start_says_that_it_reads_while_it_does(cx: &mut TestAppContext) {
    let backend = Rc::new(DemoBackend::mockup());
    backend.hold_list();
    let run = launch_on(cx, backend.clone());
    assert!(run.has(cx, "불러오는 중"));
    backend.release_list();
    cx.run_until_parked();
    assert!(!run.has(cx, "불러오는 중"));
}

#[gpui_kit::test]
fn a_server_that_cannot_be_read_comes_up_as_any_other_does(cx: &mut TestAppContext) {
    let backend = three();
    backend.break_server(LAB, BrokenWhy::Missing);
    let run = launch(cx, backend);
    let top = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| window.find("broken-what").bounds().top())
    };
    cx.update(|cx| cx.set_reduce_motion(false));
    run.click(cx, "모드 실험실, 열 수 없음");
    let first = top(cx);
    cx.executor().advance_clock(mcsm_ui::tokens::motion::MOVE);
    assert_eq!(first, top(cx) + mcsm_ui::tokens::size::ARRIVE);
}

#[gpui_kit::test]
fn the_words_of_a_server_left_running_close_above_the_page(cx: &mut TestAppContext) {
    let backend = three();
    backend.leave_running(OAK, SystemTime::now());
    let run = launch(cx, backend);
    run.click(cx, "그대로 두기");
    run.click(cx, "파일");
    let top =
        |cx: &mut TestAppContext| run.step(cx, |window, _| window.find("file-card").bounds().top());
    let wait = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(mcsm_ui::tokens::motion::MOVE);
        run.step(cx, |_, _| ());
    };
    let under_words = top(cx);
    cx.update(|cx| cx.set_reduce_motion(false));
    wait(cx);
    assert_eq!(top(cx), under_words, "what is there stands");
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(top(cx), under_words, "it closes from where it is");
    wait(cx);
    assert!(top(cx) < under_words);
}

#[gpui_kit::test]
fn a_page_without_a_server_comes_up_too(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    let top =
        |cx: &mut TestAppContext| run.step(cx, |window, _| window.find("empty").bounds().top());
    cx.update(|cx| cx.set_reduce_motion(false));
    run.model
        .update(cx, |model, cx| model.open(Page::Performance, cx));
    cx.run_until_parked();
    let first = top(cx);
    cx.executor().advance_clock(mcsm_ui::tokens::motion::MOVE);
    assert_eq!(first, top(cx) + mcsm_ui::tokens::size::ARRIVE);
}

#[gpui_kit::test]
fn a_page_without_a_server_stands_in_the_middle(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    for page in [Page::Home, Page::Overview] {
        run.model.update(cx, |model, cx| model.open(page, cx));
        cx.run_until_parked();
        let (words, height) = run.step(cx, |window, _| {
            let words = window.find("empty").bounds();
            (words.center().y, window.viewport_size().height)
        });
        assert!(
            (words - height / 2.).abs() < height / 6.,
            "{page:?}: {words:?} of {height:?}"
        );
    }
}
