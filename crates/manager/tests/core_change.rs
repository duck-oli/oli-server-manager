//! The line "코어" of the settings of a server with its window and the question
//! of the undo, and the kept cores in the app's settings.

mod common;

use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, PlatformInput, Point, TestAppContext, VisualTestContext, Window, px,
    size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    backup::{BackupJob, MayStop, Stage, Work},
    core_change::{CanChange, Concern, CoreWish, Undo, Why},
    jobs::JobState,
    model::{ArclightLoader, ServerKind},
    plans::{Power, Step},
    run::RunState,
    schedule::Running,
};
use mcsm_manager::{
    AppModel, Backend, CoreSeen, Desktop, Notification, Page, Part, Question,
    demo::{Call, DemoBackend},
    open_main_window,
};
use mcsm_ui::tokens::motion;
use serde_json::Value as Json;

const OAK: &str = "oak";
const CHANGE: &str = "서버의 코어 바꾸기";
/// [코어 바꾸기] in the menu of a server.
const ENTRY: &str = "menu-core";
const UNDO: &str = "Vanilla 26.3으로 되돌리기";
const LEFT: &str = "구동기 밖에서 켜져 있습니다";
const CHECKING: &str = "서버가 켜져 있는지 확인하고 있습니다";
const NOT_CHANGED: &str = "'참나무 마을'의 코어를 바꾸지 못했습니다";
const NOT_UNDONE: &str = "'참나무 마을'의 코어를 되돌리지 못했습니다";
const BACKUP_FIRST: &str = "바꾸기 전에 서버 전체를 백업합니다.";
const PLUGINS: &str = "Vanilla에서는 지금 쓰는 플러그인이 작동하지 않습니다. 파일은 그대로 둡니다.";
const OLDER: &str = "지금보다 낮은 버전이라 월드가 열리지 않을 수 있습니다.";
const JAVA: &str = "고른 Java가 새 버전에 맞지 않습니다.";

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
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run { backend, model };
    let window = run.open(cx);
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    // Tall, so that what is pressed is among what is drawn.
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1100.), px(1400.)));
    cx.run_until_parked();
    run
}

/// The settings of the first server of the mockup.
fn settings_of(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run
}

/// The same with the server off.
fn stopped(cx: &mut TestAppContext) -> Run {
    let demo = DemoBackend::core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    settings_of(cx, demo)
}

impl Run {
    fn window(&self, cx: &mut TestAppContext) -> Option<AnyWindowHandle> {
        cx.read(|cx| self.model.read(cx).window())
    }

    fn open(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        self.window(cx).expect("the window is open")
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
        cx.run_until_parked();
        result
    }

    fn click(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .try_find_by_label(name)
                .unwrap_or_else(|| panic!("nothing is called {name}"));
            let bounds = found.bounds();
            click_at(window, bounds.center(), cx);
        });
    }

    /// Presses the answer of the dialog in front, once it has been there long
    /// enough for that.
    fn answer(&self, cx: &mut TestAppContext, label: &str) {
        cx.executor().advance_clock(motion::ARM * 2);
        self.step(cx, |window, cx| {
            let found = window
                .find_all_by_label(label)
                .into_iter()
                .find(|found| format!("{:?}", found.path()).contains("dialog-"))
                .unwrap_or_else(|| panic!("no answer is called {label}"));
            let bounds = found.bounds();
            click_at(window, bounds.center(), cx);
        });
    }

    fn click_id(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |window, cx| window.click(id, cx));
    }

    fn right_click(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |window, cx| window.right_click(id, cx));
    }

    /// Whether the entry of the open menu cannot be used, and why.
    fn entry(&self, cx: &mut TestAppContext) -> (bool, String) {
        self.step(cx, |window, _| {
            let entry = window.find(ENTRY);
            let why = entry.description().unwrap_or_default().to_string();
            (entry.disabled() == Some(true), why)
        })
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.model.read(cx).page())
    }

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.step(cx, |window, cx| window.press(key, cx));
    }

    /// Presses Tab until the focus is on `name`.
    fn tab_to(&self, cx: &mut TestAppContext, name: &str) {
        for _ in 0..60 {
            if self.focused(cx, name) {
                return;
            }
            self.press(cx, "tab");
        }
        panic!("Tab never reaches {name}");
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| !window.find_all_by_label(name).is_empty())
    }

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    fn focused(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window
                .find_all_by_label(name)
                .iter()
                .any(|found| found.focused() == Some(true))
        })
    }

    fn selected(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).selected() == Some(true)
        })
    }

    fn value(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            window
                .find_by_label(name)
                .value()
                .unwrap_or_default()
                .to_string()
        })
    }

    fn description(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            let found = window.find_by_label(name);
            found.description().unwrap_or_default().to_string()
        })
    }

    fn names(&self, cx: &mut TestAppContext) -> Vec<String> {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        let tree: Json = self.step(cx, |window, _| {
            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
        });
        let mut names = Vec::new();
        collect(&tree, &mut names);
        names
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
    }

    /// Chooses `option` in the box called `name`.
    fn choose(&self, cx: &mut TestAppContext, name: &str, option: &str) {
        self.click(cx, name);
        self.click(cx, option);
    }

    /// The changes that were asked for, with what they were agreed with.
    fn changes(&self) -> Vec<(CoreWish, CoreSeen)> {
        let calls = self.backend.calls().into_iter();
        let changes = calls.filter_map(|call| match call {
            Call::ChangeCore(_, wish, seen) => Some((wish, seen)),
            _ => None,
        });
        changes.collect()
    }

    /// Whether the answer of the dialog in front cannot be pressed.
    fn answer_off(&self, cx: &mut TestAppContext, label: &str) -> bool {
        self.step(cx, |window, _| {
            let found = window
                .find_all_by_label(label)
                .into_iter()
                .find(|found| format!("{:?}", found.path()).contains("dialog-"))
                .unwrap_or_else(|| panic!("no answer is called {label}"));
            found.disabled() == Some(true)
        })
    }

    /// The titles of all that went wrong and was told, each closed once read.
    fn told(&self, cx: &mut TestAppContext) -> Vec<String> {
        let mut told = Vec::new();
        cx.update(|cx| {
            self.model.update(cx, |model, cx| {
                while let Some((number, question)) = model.question() {
                    if let Question::Failed { title, .. } = question {
                        told.push(title.clone());
                    }
                    model.answer(number, false, cx);
                }
            });
        });
        cx.run_until_parked();
        told
    }

    /// The list of the servers is read again.
    fn reload(&self, cx: &mut TestAppContext) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.reload(cx)));
        cx.run_until_parked();
    }

    fn asked(&self) -> usize {
        let calls = self.backend.calls();
        calls
            .iter()
            .filter(|call| matches!(call, Call::CanChangeCore(..)))
            .count()
    }
}

/// The middle of the answer of the dialog in front that is called `label`.
fn in_dialog(window: &Window, label: &str) -> Point<Pixels> {
    let found = window
        .find_all_by_label(label)
        .into_iter()
        .find(|found| format!("{:?}", found.path()).contains("dialog-"))
        .unwrap_or_else(|| panic!("no answer is called {label}"));
    found.bounds().center()
}

/// The left button goes down or comes up.
fn mouse(window: &mut Window, position: Point<Pixels>, down: bool, cx: &mut App) {
    let event = if down {
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        })
    } else {
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::default(),
            click_count: 1,
        })
    };
    window.dispatch_event(event, cx);
}

fn click_at(window: &mut Window, position: Point<Pixels>, cx: &mut App) {
    let down = MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    };
    window.dispatch_event(PlatformInput::MouseDown(down), cx);
    window.render_frame(cx);
    let up = MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
    };
    window.dispatch_event(PlatformInput::MouseUp(up), cx);
    window.render_frame(cx);
}

fn collect(value: &Json, names: &mut Vec<String>) {
    match value {
        Json::Object(map) => {
            for key in ["label", "value", "description"] {
                let own = map.get("aria").and_then(|aria| aria.get(key));
                if let Some(own) = own.and_then(Json::as_str) {
                    names.push(own.to_string());
                }
            }
            map.values().for_each(|value| collect(value, names));
        }
        Json::Array(list) => list.iter().for_each(|value| collect(value, names)),
        _ => {}
    }
}

/// Answers as the core would of the mockup's server.
fn concerns_of(wish: &CoreWish) -> CanChange {
    let mut concerns = Vec::new();
    if wish.kind == ServerKind::Vanilla {
        concerns.push(Concern::ContentStops);
    }
    if wish.game == "1.21.11" {
        concerns.push(Concern::OlderVersion);
    }
    if wish.kind == ServerKind::Spigot {
        concerns.push(Concern::JavaDoesNotFit);
    }
    CanChange::Yes {
        concerns,
        may_exceed: false,
        seen: CoreSeen::stand_in(0),
    }
}

fn undo_to_vanilla(reachable: bool) -> Undo {
    common::stay_within_a_day();
    Undo {
        kind: ServerKind::Vanilla,
        loader: None,
        game: "26.3".to_string(),
        backup: "before".to_string(),
        at: SystemTime::now() - Duration::from_secs(24 * 3600),
        reachable,
    }
}

fn core_job(stage: Stage) -> BackupJob {
    BackupJob {
        id: 7,
        server_id: OAK.to_string(),
        work: Work::Core,
        stage,
        done: 0,
        total: None,
        state: JobState::Active,
    }
}

#[gpui_kit::test]
fn the_dialog_opens_with_the_core_that_is_there(cx: &mut TestAppContext) {
    let run = settings_of(cx, DemoBackend::core_mockup());
    assert!(
        run.shows(cx, "Paper 26.4.1, 빌드 93"),
        "{:?}",
        run.names(cx)
    );
    run.click(cx, CHANGE);

    assert!(run.has(cx, "코어 바꾸기"), "the window has its title");
    assert!(run.selected(cx, "Paper"));
    assert_eq!(run.value(cx, "버전"), "26.4.1");
    assert_eq!(run.value(cx, "빌드"), "95 (최신)");
    assert!(run.shows(cx, BACKUP_FIRST));
    for concern in [PLUGINS, OLDER, JAVA] {
        assert!(!run.shows(cx, concern), "{concern}");
    }
    // The newest build is not the one that is there.
    assert!(run.has(cx, "끄고 바꾸기"), "it runs");
    assert!(!run.disabled(cx, "끄고 바꾸기"));
    // With the one that is there there is nothing to change.
    run.choose(cx, "빌드", "93 (지금)");
    assert!(run.disabled(cx, "끄고 바꾸기"));

    run.click(cx, "취소");
    assert!(run.changes().is_empty());

    // A server that is off is only changed.
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    run.click(cx, CHANGE);
    assert!(run.has(cx, "바꾸기"));
    assert!(!run.has(cx, "끄고 바꾸기"));
}

#[gpui_kit::test]
fn each_concern_is_told_and_goes_with_the_choice(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.set_core_answers(concerns_of);
    run.click(cx, CHANGE);

    run.click(cx, "Vanilla");
    assert!(run.shows(cx, PLUGINS), "{:?}", run.names(cx));
    run.click(cx, "Paper");
    assert!(!run.shows(cx, PLUGINS));

    run.choose(cx, "버전", "1.21.11");
    assert!(run.shows(cx, OLDER));
    run.choose(cx, "버전", "26.4.1");
    assert!(!run.shows(cx, OLDER));

    run.click(cx, "Spigot");
    assert!(run.shows(cx, JAVA));
    assert!(run.shows(cx, BACKUP_FIRST), "that is said of every change");
}

#[gpui_kit::test]
fn an_answer_for_an_older_choice_is_dropped(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.set_core_answers(concerns_of);
    run.backend.hold_core_answers();
    run.click(cx, CHANGE);
    // Nothing can be agreed to before the answer is there.
    assert!(run.disabled(cx, "바꾸기"));
    // What the second answer is given of is not what the first one was.
    run.backend.outdate_core_answers();
    run.click(cx, "Vanilla");
    let asked = run.asked();
    assert_eq!(asked, 2, "once at the start, once for the kind");

    // The later one first, then the one of the choice that is gone.
    run.backend.release_core_answer(1);
    cx.run_until_parked();
    assert!(run.shows(cx, PLUGINS), "{:?}", run.names(cx));
    run.backend.release_core_answer(0);
    cx.run_until_parked();
    assert!(run.shows(cx, PLUGINS), "the late answer changed nothing");

    // And it is the answer that is shown with which the change is asked.
    run.answer(cx, "바꾸기");
    let changes = run.changes();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].0.kind, ServerKind::Vanilla);
    assert_eq!(changes[0].1, CoreSeen::stand_in(1));
}

/// Such as while the backups of the server are tidied.
#[gpui_kit::test]
fn the_window_says_that_it_looks_if_that_takes_long(cx: &mut TestAppContext) {
    const ASKING: &str = "확인하는 중";
    let run = stopped(cx);
    run.click(cx, CHANGE);
    run.backend.hold_core_answers();
    run.click(cx, "Vanilla");
    assert!(!run.shows(cx, ASKING), "{:?}", run.names(cx));

    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(run.shows(cx, ASKING), "{:?}", run.names(cx));
    assert!(run.disabled(cx, "바꾸기"));

    run.backend.release_core_answer(0);
    cx.run_until_parked();
    assert!(!run.shows(cx, ASKING), "{:?}", run.names(cx));
    assert!(!run.disabled(cx, "바꾸기"));
}

#[gpui_kit::test]
fn a_refused_change_says_why_and_cannot_be_pressed(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.set_core_answers(|wish| match wish.kind {
        ServerKind::Paper => CanChange::No(Error::RunsElsewhere(OAK.to_string())),
        _ => CanChange::Yes {
            concerns: Vec::new(),
            may_exceed: false,
            seen: CoreSeen::stand_in(0),
        },
    });
    run.click(cx, CHANGE);
    assert!(run.disabled(cx, "바꾸기"));
    let why = mcsm_manager::explain(&Error::RunsElsewhere(OAK.to_string()));
    assert!(run.shows(cx, &why.what), "{:?}", run.names(cx));
    run.answer(cx, "바꾸기");
    assert!(run.changes().is_empty());

    // Another choice can be another matter.
    run.click(cx, "Purpur");
    assert!(!run.shows(cx, &why.what));
    assert!(!run.disabled(cx, "바꾸기"));
}

#[gpui_kit::test]
fn a_kind_the_world_cannot_take_is_dimmed_with_the_reason(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend
        .set_refused_kinds(vec![(ServerKind::Spigot, Why::NotTried)]);
    run.click(cx, CHANGE);
    assert!(run.disabled(cx, "Spigot"));
    let why = run.description(cx, "Spigot");
    assert!(why.contains("아직 확인하지 못했습니다"), "{why}");
    // It is not chosen by a press.
    run.click(cx, "Spigot");
    assert!(run.selected(cx, "Paper"));
}

#[gpui_kit::test]
fn a_running_server_is_asked_about_first(cx: &mut TestAppContext) {
    let run = settings_of(cx, DemoBackend::core_mockup());
    run.backend.set_core_answers(|_| CanChange::Yes {
        concerns: Vec::new(),
        may_exceed: true,
        seen: CoreSeen::stand_in(0),
    });
    run.click(cx, CHANGE);
    run.answer(cx, "끄고 바꾸기");
    // First as for a backup of one's own that goes over the limit.
    assert!(run.shows(cx, "용량 제한을 넘을 수 있습니다."));
    assert!(run.focused(cx, "취소"));
    run.answer(cx, "끄고 바꾸기");
    // Then who is on it.
    assert!(run.has(cx, "서버를 끄고 바꿀까요?"));
    assert!(
        run.shows(cx, "4명이 접속해 있습니다"),
        "{:?}",
        run.names(cx)
    );
    assert!(run.focused(cx, "취소"));
    run.click(cx, "취소");
    assert!(run.changes().is_empty());

    run.click(cx, CHANGE);
    run.answer(cx, "끄고 바꾸기");
    run.answer(cx, "끄고 바꾸기");
    run.answer(cx, "끄고 바꾸기");
    let changes = run.changes();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].0.build.as_deref(), Some("95"));
    assert!(
        run.shows(cx, "Paper 26.4.1로 바꿨습니다"),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn a_running_server_with_no_one_on_it_is_not_asked_about(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_overview(OAK, Default::default());
    let run = settings_of(cx, demo);
    run.click(cx, CHANGE);
    run.answer(cx, "끄고 바꾸기");
    assert_eq!(run.changes().len(), 1);
}

/// Before the first reading of a run nobody knows who is on the server: that is
/// not taken for nobody.
#[gpui_kit::test]
fn a_running_server_whose_players_are_not_known_is_asked_about(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.hold_overview();
    let run = settings_of(cx, demo);
    run.click(cx, CHANGE);
    run.answer(cx, "끄고 바꾸기");
    assert!(run.has(cx, "서버를 끄고 바꿀까요?"), "{:?}", run.names(cx));
    assert!(!run.shows(cx, "명이 접속해 있습니다"));
    assert!(run.changes().is_empty());
    // The number is said once it is known: the question is drawn again for it,
    // and for each one who comes or goes.
    let told = Rc::new(Cell::new(0));
    let count = told.clone();
    let _watch = cx.update(|cx| cx.observe(&run.model, move |_, _| count.set(count.get() + 1)));
    run.backend.release_overview();
    cx.run_until_parked();
    assert_eq!(told.get(), 1);
    assert!(run.shows(cx, "4명이 접속해 있습니다"));
    let mut overview = mcsm_core::metrics::Overview::default();
    overview.players.online = 5;
    run.backend.set_overview(OAK, overview);
    cx.run_until_parked();
    assert_eq!(told.get(), 2);
    assert!(run.shows(cx, "5명이 접속해 있습니다"));
}

/// Whether each change and undo that was asked for may stop the server.
fn may_stop(run: &Run) -> Vec<bool> {
    let calls = run.backend.calls().into_iter();
    let said = calls.filter_map(|call| match call {
        Call::CoreMayStop(_, may_stop) => Some(may_stop != MayStop::No),
        _ => None,
    });
    said.collect()
}

#[gpui_kit::test]
fn the_server_is_stopped_only_if_the_button_that_was_pressed_said_so(cx: &mut TestAppContext) {
    // It is on, and both buttons say that it is stopped.
    let demo = DemoBackend::changed_core_mockup();
    demo.set_overview(OAK, Default::default());
    let run = settings_of(cx, demo);
    run.click(cx, CHANGE);
    run.answer(cx, "끄고 바꾸기");
    cx.run_until_parked();
    assert_eq!(may_stop(&run), [true]);

    let demo = DemoBackend::changed_core_mockup();
    let run = settings_of(cx, demo);
    run.click(cx, UNDO);
    run.answer(cx, "끄고 되돌리기");
    cx.run_until_parked();
    assert_eq!(may_stop(&run), [true]);

    // It is off: whoever starts it before its turn comes keeps it on.
    let demo = DemoBackend::changed_core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    let run = settings_of(cx, demo);
    run.click(cx, CHANGE);
    run.answer(cx, "바꾸기");
    cx.run_until_parked();
    assert_eq!(may_stop(&run), [false]);

    let demo = DemoBackend::changed_core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    let run = settings_of(cx, demo);
    run.click(cx, UNDO);
    run.answer(cx, "되돌리기");
    cx.run_until_parked();
    assert_eq!(may_stop(&run), [false]);
}

#[gpui_kit::test]
fn undoing_asks_and_the_button_goes_after(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_core_undo(OAK, Some(undo_to_vanilla(true)));
    let run = settings_of(cx, demo);
    run.click(cx, "Vanilla 26.3으로 되돌리기");

    assert!(run.has(cx, "Vanilla 26.3으로 되돌릴까요?"));
    assert!(run.shows(cx, "서버 전체가 어제 "));
    assert!(run.shows(cx, "코어를 바꾸기 전으로 돌아갑니다"));
    // What is lost has a line of its own, which is written as a warning.
    assert!(run.has(cx, "그 뒤에 플레이한 내용은 사라집니다."));
    assert!(run.shows(cx, "지금 상태는 먼저 백업합니다."));
    // Every sentence of a window ends the same way.
    assert!(run.shows(cx, "4명이 접속해 있습니다."));
    assert!(run.focused(cx, "취소"));
    run.click(cx, "취소");
    assert!(
        !run.backend
            .calls()
            .contains(&Call::UndoCore(OAK.to_string()))
    );

    run.click(cx, "Vanilla 26.3으로 되돌리기");
    run.answer(cx, "끄고 되돌리기");
    assert!(
        run.backend
            .calls()
            .contains(&Call::UndoCore(OAK.to_string()))
    );
    assert!(
        !run.has(cx, "Vanilla 26.3으로 되돌리기"),
        "it is taken back"
    );
    assert!(run.shows(cx, "Vanilla 26.3으로 되돌렸습니다"));
    assert!(run.shows(cx, "Vanilla 26.3"));
}

#[gpui_kit::test]
fn an_undo_whose_backup_cannot_be_read_is_dimmed_with_why(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_core_undo(OAK, Some(undo_to_vanilla(false)));
    let run = settings_of(cx, demo);
    assert!(run.disabled(cx, "Vanilla 26.3으로 되돌리기"));
    assert!(
        run.shows(cx, "백업이 있는 드라이브를 확인해 주세요"),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn settings_that_are_not_saved_are_asked_about(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    demo.set_core_undo(OAK, Some(undo_to_vanilla(true)));
    let run = settings_of(cx, demo);
    run.click(cx, "JVM 옵션");
    run.step(cx, |window, cx| window.input("-Xss1M", cx));
    let asked = "저장하지 않은 항목이 1개 있습니다. 저장할까요?";

    run.click(cx, CHANGE);
    assert!(run.has(cx, asked));
    run.click(cx, "계속 고치기");
    assert!(!run.has(cx, "코어 바꾸기"));

    run.click(cx, "Vanilla 26.3으로 되돌리기");
    assert!(run.has(cx, asked));
    run.click(cx, "버리기");
    assert!(run.has(cx, "Vanilla 26.3으로 되돌릴까요?"));
    run.click(cx, "취소");
}

#[gpui_kit::test]
fn the_kept_cores_are_counted_and_emptied(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_kept_cores(4, 640 * 1024 * 1024);
    let run = launch(cx, demo);
    cx.update(|cx| {
        run.model.update(cx, |model, cx| {
            model.open(Page::AppSettings, cx);
            model.show_part(Part::Java, cx);
        });
    });
    cx.run_until_parked();
    assert!(run.shows(cx, "4개, 640 MB"), "{:?}", run.names(cx));
    run.click(cx, "보관한 코어 비우기");
    assert!(run.backend.calls().contains(&Call::EmptyCores));
    assert!(run.shows(cx, "없음"));
    assert!(run.disabled(cx, "보관한 코어 비우기"));
}

#[gpui_kit::test]
fn the_dialog_works_with_the_keyboard(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.tab_to(cx, CHANGE);
    run.press(cx, "enter");
    assert!(run.has(cx, "코어 바꾸기"));
    // Escape leaves it as it is.
    run.press(cx, "escape");
    assert!(!run.has(cx, "코어 바꾸기"));
    assert!(run.changes().is_empty());

    run.tab_to(cx, CHANGE);
    run.press(cx, "enter");
    run.tab_to(cx, "Paper");
    run.press(cx, "right");
    assert!(run.selected(cx, "Spigot"), "the kinds are chosen by arrows");
    cx.executor().advance_clock(motion::ARM * 2);
    run.tab_to(cx, "바꾸기");
    run.press(cx, "enter");
    assert_eq!(run.changes()[0].0.kind, ServerKind::Spigot);
}

#[gpui_kit::test]
fn the_change_under_way_shows_its_stage_and_can_be_stopped_while_it_gets_the_core(
    cx: &mut TestAppContext,
) {
    let run = stopped(cx);
    run.backend.hold_core_change();
    run.click(cx, CHANGE);
    run.answer(cx, "바꾸기");
    run.backend.set_backup_jobs(vec![core_job(Stage::Fetching)]);
    cx.run_until_parked();

    assert!(
        run.shows(cx, "새 코어를 준비하는 중"),
        "{:?}",
        run.names(cx)
    );
    assert!(!run.has(cx, CHANGE), "one change at a time");
    run.click(cx, "코어 바꾸기 취소");
    assert!(run.backend.calls().contains(&Call::CancelBackup(7)));

    run.backend.set_backup_jobs(vec![core_job(Stage::Swapping)]);
    cx.run_until_parked();
    assert!(run.shows(cx, "코어를 바꾸는 중"));
    assert!(!run.has(cx, "코어 바꾸기 취소"));

    run.backend.set_backup_jobs(Vec::new());
    run.backend.release_core_change();
    cx.run_until_parked();
    assert!(run.has(cx, CHANGE));
    assert!(run.shows(cx, "Paper 26.4.1로 바꿨습니다"));
}

#[gpui_kit::test]
fn a_server_that_is_another_by_now_is_asked_about_anew(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, CHANGE);
    let asked = run.asked();
    // The server changes under the window, which goes on showing its answer.
    run.backend.outdate_core_answers();
    run.answer(cx, "바꾸기");
    assert_eq!(run.changes().len(), 1);
    assert!(run.has(cx, "코어 바꾸기"), "the window is there again");
    assert_eq!(run.asked(), asked + 1);
    assert_eq!(run.value(cx, "빌드"), "95 (최신)");

    // What it is given of now is handed on, and that goes through.
    run.click(cx, "Purpur");
    run.answer(cx, "바꾸기");
    assert_eq!(run.changes()[1].1, CoreSeen::stand_in(1));
    assert!(!run.has(cx, "코어 바꾸기"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_change_that_gives_up_after_it_stopped_the_server_says_that_it_is_off(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_overview(OAK, Default::default());
    let run = settings_of(cx, demo);
    run.backend.hold_core_change();
    run.click(cx, CHANGE);
    // Someone goes on writing into the folder once the server is stopped.
    run.backend
        .fail_next_backup(Error::Changing(OAK.to_string()));
    run.answer(cx, "끄고 바꾸기");
    run.backend.set_state(OAK, RunState::Stopped);
    run.backend.release_core_change();
    cx.run_until_parked();
    // Not asked anew without a word: the server is off by now.
    assert!(!run.has(cx, "코어 바꾸기"), "{:?}", run.names(cx));
    assert_eq!(
        run.told(cx),
        ["'참나무 마을'을 껐지만 코어를 바꾸지 못했습니다"]
    );
}

#[gpui_kit::test]
fn a_change_that_fails_is_told(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, CHANGE);
    run.backend.fail_next_backup(Error::NoRoom {
        need: 2 << 30,
        free: 1 << 20,
    });
    run.answer(cx, "바꾸기");
    assert!(
        run.shows(cx, "'참나무 마을'의 코어를 바꾸지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn a_change_of_the_core_holds_up_the_end_of_the_app(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.set_backup_jobs(vec![core_job(Stage::Fetching)]);
    cx.run_until_parked();
    assert!(cx.read(|cx| run.model.read(cx).held_by_backups()));
}

#[gpui_kit::test]
fn the_end_of_the_app_says_that_it_waits_for_a_change_of_the_core(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.set_backup_jobs(vec![core_job(Stage::Swapping)]);
    cx.run_until_parked();
    run.model.update(cx, |model, cx| model.quit_from_tray(cx));
    cx.run_until_parked();
    assert!(run.has(cx, "코어를 바꾸는 중"), "{:?}", run.names(cx));
    assert!(!run.has(cx, "백업을 마치는 중"));
}

#[gpui_kit::test]
fn the_end_of_the_app_says_that_it_waits_for_a_backup_that_is_put_back(cx: &mut TestAppContext) {
    let run = stopped(cx);
    // As an undo is: the backup of before the change goes back.
    run.backend.set_backup_jobs(vec![BackupJob {
        work: Work::Restore,
        ..core_job(Stage::Swapping)
    }]);
    cx.run_until_parked();
    run.model.update(cx, |model, cx| model.quit_from_tray(cx));
    cx.run_until_parked();
    // The download is asked about first, as before any backup.
    run.answer(cx, "취소하고 끝내기");
    cx.run_until_parked();
    assert!(run.has(cx, "백업을 되살리는 중"), "{:?}", run.names(cx));
    assert!(!run.has(cx, "백업을 마치는 중"));
}

#[gpui_kit::test]
fn a_start_that_waits_for_another_core_says_so(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.set_backup_jobs(vec![core_job(Stage::Swapping)]);
    cx.run_until_parked();
    run.model
        .update(cx, |model, cx| model.start(OAK, false, cx));
    cx.run_until_parked();
    assert!(run.has(cx, "코어를 바꾼 뒤 켭니다"), "{:?}", run.names(cx));
    assert!(!run.has(cx, "백업이 끝나면 켭니다"));
}

#[gpui_kit::test]
fn a_start_while_the_core_is_fetched_waits_for_nothing(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.set_backup_jobs(vec![core_job(Stage::Fetching)]);
    cx.run_until_parked();
    run.model
        .update(cx, |model, cx| model.start(OAK, false, cx));
    assert!(!run.has(cx, "코어를 바꾼 뒤 켭니다"), "{:?}", run.names(cx));
    assert!(!cx.read(|cx| run.model.read(cx).waits_for_backup(OAK)));
}

#[gpui_kit::test]
fn a_server_that_gets_another_core_is_not_removed_and_says_why(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.set_backup_jobs(vec![core_job(Stage::Swapping)]);
    cx.run_until_parked();
    assert_eq!(
        run.description(cx, "휴지통으로 보내기"),
        "코어를 바꾼 뒤에 삭제할 수 있습니다"
    );
}

#[gpui_kit::test]
fn a_server_that_is_copied_has_the_line_of_its_core_off_with_why(cx: &mut TestAppContext) {
    let run = settings_of(cx, DemoBackend::changed_core_mockup());
    assert!(!run.disabled(cx, CHANGE));
    assert!(!run.disabled(cx, UNDO));

    // The copy is begun from the same page.
    run.click(cx, "서버 복사");
    run.answer(cx, "복사");
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    run.answer(cx, "동의하고 복사");
    cx.run_until_parked();
    run.click(cx, "설정");
    run.click(cx, "서버 실행");

    assert!(run.disabled(cx, CHANGE), "{:?}", run.names(cx));
    assert!(run.disabled(cx, UNDO));
    assert!(run.shows(cx, "복사하는 중입니다"), "{:?}", run.names(cx));
    assert!(run.changes().is_empty());
}

#[gpui_kit::test]
fn a_change_can_be_cancelled_elsewhere_only_while_the_core_is_got(cx: &mut TestAppContext) {
    let run = stopped(cx);
    let cancel = "참나무 마을 코어 바꾸기 취소";
    run.backend.set_backup_jobs(vec![core_job(Stage::Saving)]);
    cx.run_until_parked();

    let list = run.names(cx);
    let list = list.into_iter().find(|name| name.starts_with("다운로드"));
    let list = list.expect("the button of the list of downloads");
    run.click(cx, &list);
    assert!(!run.has(cx, cancel), "in the list of downloads");
    run.backend.set_backup_jobs(vec![core_job(Stage::Fetching)]);
    cx.run_until_parked();
    assert!(run.has(cx, cancel));
    run.press(cx, "escape");

    run.click(cx, "백업");
    assert!(run.has(cx, "취소"));
    run.backend.set_backup_jobs(vec![core_job(Stage::Saving)]);
    cx.run_until_parked();
    assert!(!run.has(cx, "취소"), "on the page of the backups");
}

#[gpui_kit::test]
fn an_undo_that_cannot_stop_the_server_is_told_once(cx: &mut TestAppContext) {
    for (error, title) in [
        // Started since the question, which is asked anew.
        (Error::AlreadyRunning(OAK.to_string()), None),
        // Told with the other backups, and not a second time.
        (
            Error::NoRoom {
                need: 2 << 30,
                free: 1 << 20,
            },
            Some("'참나무 마을'을 되살리지 못했습니다"),
        ),
    ] {
        let demo = DemoBackend::changed_core_mockup();
        demo.set_state(OAK, RunState::Stopped);
        let run = settings_of(cx, demo);
        run.backend.hold_core_change();
        let failed = match &error {
            Error::AlreadyRunning(id) => Error::AlreadyRunning(id.clone()),
            _ => Error::NoRoom {
                need: 2 << 30,
                free: 1 << 20,
            },
        };
        run.backend.fail_next_backup(error);
        run.click(cx, UNDO);
        run.answer(cx, "되돌리기");
        // As the core lists it: a job that failed.
        run.backend.set_backup_jobs(vec![BackupJob {
            work: Work::Restore,
            state: JobState::Failed(Arc::new(failed)),
            ..core_job(Stage::Waiting)
        }]);
        cx.run_until_parked();
        run.backend.release_core_change();
        cx.run_until_parked();
        assert_eq!(run.told(cx), Vec::from_iter(title));
        let asked = run.has(cx, "Vanilla 26.3으로 되돌릴까요?");
        assert_eq!(asked, title.is_none());
    }
}

#[gpui_kit::test]
fn a_server_the_app_cannot_stop_is_not_offered_to_be_stopped(cx: &mut TestAppContext) {
    let demo = DemoBackend::changed_core_mockup();
    let run = settings_of(cx, demo);
    run.backend.leave_running(OAK, SystemTime::now());
    cx.run_until_parked();
    assert!(run.disabled(cx, CHANGE));
    assert!(run.disabled(cx, UNDO));
    assert!(run.shows(cx, LEFT), "{:?}", run.names(cx));

    run.backend.set_state(OAK, RunState::Unknown);
    cx.run_until_parked();
    assert!(run.disabled(cx, CHANGE));
    assert!(run.shows(cx, CHECKING), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_server_that_is_left_while_the_window_is_open_turns_the_button_off(cx: &mut TestAppContext) {
    let run = settings_of(cx, DemoBackend::core_mockup());
    run.click(cx, CHANGE);
    assert!(!run.answer_off(cx, "끄고 바꾸기"));

    run.backend.leave_running(OAK, SystemTime::now());
    cx.run_until_parked();
    assert!(!run.has(cx, "끄고 바꾸기"));
    assert!(run.answer_off(cx, "바꾸기"));
    assert!(run.shows(cx, LEFT), "{:?}", run.names(cx));
    run.answer(cx, "바꾸기");
    assert!(run.changes().is_empty());
}

#[gpui_kit::test]
fn a_server_that_is_left_while_the_undo_is_asked_turns_the_button_off(cx: &mut TestAppContext) {
    let run = settings_of(cx, DemoBackend::changed_core_mockup());
    run.click(cx, UNDO);
    assert!(!run.answer_off(cx, "끄고 되돌리기"));

    run.backend.leave_running(OAK, SystemTime::now());
    cx.run_until_parked();
    assert!(!run.has(cx, "끄고 되돌리기"));
    assert!(run.answer_off(cx, "되돌리기"));
    assert!(run.shows(cx, LEFT), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_window_that_is_open_follows_the_state_of_the_server(cx: &mut TestAppContext) {
    let run = stopped(cx);
    let elsewhere = Arc::new(AtomicBool::new(false));
    let now = elsewhere.clone();
    run.backend.set_core_answers(move |_| {
        if now.load(Ordering::SeqCst) {
            CanChange::No(Error::RunsElsewhere(OAK.to_string()))
        } else {
            CanChange::Yes {
                concerns: Vec::new(),
                may_exceed: false,
                seen: CoreSeen::stand_in(0),
            }
        }
    });
    run.click(cx, CHANGE);
    run.click(cx, "Purpur");
    assert!(!run.answer_off(cx, "바꾸기"));
    let asked = run.asked();

    elsewhere.store(true, Ordering::SeqCst);
    let crashed = RunState::Crashed {
        code: Some(1),
        report: None,
    };
    run.backend.set_state(OAK, crashed);
    cx.run_until_parked();
    assert_eq!(run.asked(), asked + 1);
    assert!(run.answer_off(cx, "바꾸기"));
    let why = mcsm_manager::explain(&Error::RunsElsewhere(OAK.to_string()));
    assert!(run.shows(cx, &why.what), "{:?}", run.names(cx));
    assert!(run.selected(cx, "Purpur"), "what was chosen stays");
}

#[gpui_kit::test]
fn a_window_that_is_open_follows_the_config_of_the_server(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, CHANGE);
    assert!(!run.answer_off(cx, "바꾸기"));

    // It has the build by now that the window has chosen.
    run.backend
        .alter_config(OAK, |config| config.build = "95".to_string());
    run.reload(cx);
    assert_eq!(run.value(cx, "빌드"), "95 (최신, 지금)");
    assert!(run.answer_off(cx, "바꾸기"));
}

#[gpui_kit::test]
fn until_the_new_answer_the_button_is_off_and_the_rest_stays(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.set_core_answers(concerns_of);
    run.click(cx, CHANGE);
    run.click(cx, "Vanilla");
    assert!(!run.answer_off(cx, "바꾸기"));

    run.backend.hold_core_answers();
    let asked = run.asked();
    run.backend.set_state(OAK, RunState::Unknown);
    run.backend.set_state(OAK, RunState::Stopped);
    run.backend
        .alter_config(OAK, |config| config.memory_mb += 1024);
    run.reload(cx);
    assert!(run.asked() > asked);
    assert!(run.answer_off(cx, "바꾸기"));
    assert!(run.shows(cx, PLUGINS), "{:?}", run.names(cx));
    assert!(run.selected(cx, "Vanilla"));

    for _ in asked..run.asked() {
        run.backend.release_core_answer(0);
    }
    cx.run_until_parked();
    assert!(!run.answer_off(cx, "바꾸기"));
}

#[gpui_kit::test]
fn nothing_is_asked_again_for_a_line_of_the_log_or_a_reading(cx: &mut TestAppContext) {
    let run = settings_of(cx, DemoBackend::core_mockup());
    run.click(cx, CHANGE);
    let asked = run.asked();
    run.backend
        .push_line(OAK, mcsm_core::run::Level::Info, "Saved the game");
    run.backend.set_overview(OAK, Default::default());
    cx.run_until_parked();
    assert_eq!(run.asked(), asked);

    // A job of the server comes: that is another matter, how far it is not.
    let manual = |done| BackupJob {
        work: Work::Manual,
        done,
        total: Some(10),
        ..core_job(Stage::Copying)
    };
    run.backend.set_backup_jobs(vec![manual(1)]);
    cx.run_until_parked();
    assert_eq!(run.asked(), asked + 1);
    run.backend.set_backup_jobs(vec![manual(2)]);
    cx.run_until_parked();
    assert_eq!(run.asked(), asked + 1);
}

#[gpui_kit::test]
fn the_kinds_that_are_refused_are_asked_again_as_the_server_is_another(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, CHANGE);
    assert!(!run.disabled(cx, "Spigot"));
    run.backend
        .set_refused_kinds(vec![(ServerKind::Spigot, Why::NotTried)]);
    run.backend.set_state(OAK, RunState::Unknown);
    cx.run_until_parked();
    assert!(run.disabled(cx, "Spigot"));
}

#[gpui_kit::test]
fn a_window_that_opens_anew_has_the_config_that_was_read_anew(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, CHANGE);
    // Another build than the server's own, chosen by hand.
    run.choose(cx, "빌드", "94");
    // It has that one by now, which nobody was told.
    run.backend
        .alter_config(OAK, |config| config.build = "94".to_string());
    run.backend.outdate_core_answers();
    run.backend.hold_list();
    run.answer(cx, "바꾸기");
    assert!(!run.has(cx, "코어 바꾸기"), "not before the list is read");

    run.backend.release_list();
    cx.run_until_parked();
    assert!(run.has(cx, "코어 바꾸기"), "{:?}", run.names(cx));
    assert_eq!(run.value(cx, "빌드"), "94 (지금)", "what was chosen stays");
    assert!(run.answer_off(cx, "바꾸기"));
}

#[gpui_kit::test]
fn a_window_that_cannot_open_anew_is_told(cx: &mut TestAppContext) {
    // Another dialog is in the way.
    let run = stopped(cx);
    run.click(cx, CHANGE);
    run.backend.hold_core_change();
    run.backend.outdate_core_answers();
    run.answer(cx, "바꾸기");
    run.step(cx, |window, cx| mcsm_ui::dialog("다른 것").open(window, cx));
    run.backend.release_core_change();
    cx.run_until_parked();
    assert_eq!(run.told(cx), [NOT_CHANGED]);

    // The page is left while the list is read.
    let run = stopped(cx);
    run.click(cx, CHANGE);
    run.backend.outdate_core_answers();
    run.backend.hold_list();
    run.answer(cx, "바꾸기");
    run.click(cx, "현황");
    run.backend.release_list();
    cx.run_until_parked();
    assert_eq!(run.told(cx), [NOT_CHANGED]);
}

#[gpui_kit::test]
fn a_late_answer_about_the_undo_of_an_earlier_visit_is_dropped(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    demo.hold_core_undos();
    // Asked while there is nothing to go back to, and not answered yet.
    let run = settings_of(cx, demo);
    run.click(cx, "모드 실험실, 꺼짐");
    run.backend.set_core_undo(OAK, Some(undo_to_vanilla(true)));
    // Heard while the other server is shown.
    cx.run_until_parked();
    run.click(cx, "참나무 마을, 꺼짐");
    while run.backend.release_newest_core_undo() {
        cx.run_until_parked();
    }
    // Another server's settings open on the first section.
    run.click(cx, "서버 실행");
    assert!(run.has(cx, UNDO), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn the_players_question_reads_who_is_on_live(cx: &mut TestAppContext) {
    let run = settings_of(cx, DemoBackend::core_mockup());
    run.click(cx, CHANGE);
    run.answer(cx, "끄고 바꾸기");
    assert!(
        run.shows(cx, "4명이 접속해 있습니다"),
        "{:?}",
        run.names(cx)
    );

    let mut overview = mcsm_core::metrics::Overview::default();
    overview.players.online = 5;
    run.backend.set_overview(OAK, overview);
    cx.run_until_parked();
    assert!(
        run.shows(cx, "5명이 접속해 있습니다"),
        "{:?}",
        run.names(cx)
    );

    // It is off by itself: there is nothing to stop.
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    assert!(!run.shows(cx, "명이 접속해 있습니다"));
    assert!(!run.has(cx, "끄고 바꾸기"));
}

#[gpui_kit::test]
fn an_arclight_loader_is_chosen_and_asked_with(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, CHANGE);
    run.click(cx, "Arclight");
    run.click(cx, "NeoForge 로더");
    assert!(run.selected(cx, "NeoForge 로더"));
    run.answer(cx, "바꾸기");
    let changes = run.changes();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].0.kind, ServerKind::Arclight);
    assert_eq!(changes[0].0.loader, Some(ArclightLoader::NeoForge));
}

#[gpui_kit::test]
fn a_warning_of_the_change_opens_and_closes(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.set_core_answers(concerns_of);
    run.click(cx, CHANGE);
    // How far what is said of every change stands below the version.
    let below = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            let version = window.find_by_label("버전").bounds().bottom();
            window.find("core-backup-first").bounds().top() - version
        })
    };
    let wait = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(motion::ENTER);
        run.step(cx, |_, _| ());
    };
    cx.update(|cx| cx.set_reduce_motion(false));
    wait(cx);
    let without = below(cx);
    run.choose(cx, "버전", "1.21.11");
    assert_eq!(below(cx), without, "it opens from nothing");
    wait(cx);
    let one = below(cx);
    assert!(one > without);
    // A second one opens below the first.
    run.click(cx, "Vanilla");
    wait(cx);
    let two = below(cx);
    assert!(two > one);
    run.click(cx, "Paper");
    assert_eq!(below(cx), two, "it closes from what it was");
    wait(cx);
    assert_eq!(below(cx), one);
    run.choose(cx, "버전", "26.4.1");
    wait(cx);
    assert_eq!(below(cx), without);
}

// The menu of a server

#[gpui_kit::test]
fn the_menu_opens_the_window_over_the_page_in_front(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    let run = launch(cx, demo);

    // The tile in the row of servers, over a page of the server.
    run.click(cx, "파일");
    run.right_click(cx, "server-oak");
    assert_eq!(run.entry(cx), (false, String::new()));
    run.click_id(cx, ENTRY);
    assert!(run.shows(cx, BACKUP_FIRST), "{:?}", run.names(cx));
    assert_eq!(run.value(cx, "버전"), "26.4.1");
    run.click(cx, "취소");
    assert!(!run.shows(cx, BACKUP_FIRST));
    assert_eq!(run.page(cx), Page::Files, "all is as it was");

    // The row on the home page and the button at its end.
    run.click_id(cx, "home");
    for more in [false, true] {
        match more {
            true => run.click_id(cx, "home-more-oak"),
            false => run.right_click(cx, "home-row-oak"),
        }
        run.click_id(cx, ENTRY);
        assert!(run.shows(cx, BACKUP_FIRST), "{more}");
        run.click(cx, "취소");
        assert_eq!(run.page(cx), Page::Home);
    }
    assert!(run.changes().is_empty());
}

#[gpui_kit::test]
fn the_menu_of_a_running_server_asks_what_the_settings_ask(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::core_mockup());
    run.click_id(cx, "home");
    run.right_click(cx, "home-row-oak");
    run.click_id(cx, ENTRY);
    run.answer(cx, "끄고 바꾸기");
    assert!(
        run.has(cx, "'참나무 마을'을 끄고 바꿀까요?"),
        "{:?}",
        run.names(cx)
    );
    assert!(run.changes().is_empty());
    run.answer(cx, "끄고 바꾸기");

    assert_eq!(run.changes().len(), 1);
    assert!(run.shows(cx, "'참나무 마을'의 코어를 Paper 26.4.1로 바꿨습니다"));
    assert_eq!(run.page(cx), Page::Home);
}

#[gpui_kit::test]
fn the_menu_works_with_the_keyboard(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    let run = launch(cx, demo);
    run.step(cx, |window, cx| {
        let tile = window.find("server-oak").bounds().center();
        click_at(window, tile, cx);
    });
    run.press(cx, "shift-f10");
    for _ in 0..12 {
        let there = run.step(cx, |window, _| window.find(ENTRY).focused() == Some(true));
        if there {
            break;
        }
        run.press(cx, "down");
    }
    run.press(cx, "enter");
    assert!(run.shows(cx, BACKUP_FIRST), "{:?}", run.names(cx));
    run.press(cx, "escape");
    assert!(!run.shows(cx, BACKUP_FIRST));
}

#[gpui_kit::test]
fn the_entry_is_off_with_why_where_the_settings_have_no_button(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::core_mockup());
    let entry = |cx: &mut TestAppContext| {
        run.right_click(cx, "server-oak");
        let entry = run.entry(cx);
        run.press(cx, "escape");
        entry
    };
    run.backend.set_state(OAK, RunState::Unknown);
    cx.run_until_parked();
    assert_eq!(entry(cx), (true, CHECKING.to_string()));
    let left = RunState::Left {
        since: SystemTime::now(),
    };
    run.backend.set_state(OAK, left);
    cx.run_until_parked();
    assert_eq!(entry(cx), (true, LEFT.to_string()));

    // A change of this app, also one that another page began.
    run.backend.set_state(OAK, RunState::Stopped);
    run.backend.set_backup_jobs(vec![core_job(Stage::Fetching)]);
    cx.run_until_parked();
    assert_eq!(entry(cx), (true, "코어를 바꾸는 중입니다".to_string()));
    run.backend.set_backup_jobs(Vec::new());
    cx.run_until_parked();
    assert_eq!(entry(cx), (false, String::new()));
}

#[gpui_kit::test]
fn an_entry_that_came_to_be_off_does_nothing(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    let run = launch(cx, demo);
    run.right_click(cx, "server-oak");
    run.backend.set_state(OAK, RunState::Unknown);
    cx.run_until_parked();
    run.click_id(cx, ENTRY);
    assert!(!run.shows(cx, BACKUP_FIRST), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn servers_of_a_pack_and_imported_ones_have_the_same_window(cx: &mut TestAppContext) {
    // Of an imported server the build is not known.
    let demo = DemoBackend::core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    demo.alter_config(OAK, |config| config.build = String::new());
    let run = launch(cx, demo);
    run.right_click(cx, "server-oak");
    run.click_id(cx, ENTRY);
    assert!(run.shows(cx, BACKUP_FIRST));
    assert!(!run.shows(cx, "모드팩과 맞지 않을 수 있습니다."));
    run.answer(cx, "바꾸기");
    assert_eq!(run.changes().len(), 1);

    let run = launch(cx, DemoBackend::pack_mockup());
    run.right_click(cx, "server-cobble");
    run.click_id(cx, ENTRY);
    assert!(
        run.shows(cx, "모드팩과 맞지 않을 수 있습니다."),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn the_menu_asks_about_settings_that_are_not_saved(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, "JVM 옵션");
    run.step(cx, |window, cx| window.input("-Xss1M", cx));
    run.right_click(cx, "server-oak");
    run.click_id(cx, ENTRY);
    assert!(run.has(cx, "저장하지 않은 항목이 1개 있습니다. 저장할까요?"));
    run.click(cx, "계속 고치기");
    assert!(!run.shows(cx, BACKUP_FIRST));
    run.right_click(cx, "server-oak");
    run.click_id(cx, ENTRY);
    run.click(cx, "버리기");
    assert!(run.shows(cx, BACKUP_FIRST));
}

#[gpui_kit::test]
fn a_change_from_the_menu_is_asked_about_anew_only_over_the_same_page(cx: &mut TestAppContext) {
    for leaves in [false, true] {
        let demo = DemoBackend::core_mockup();
        demo.set_state(OAK, RunState::Stopped);
        let run = launch(cx, demo);
        run.click_id(cx, "home");
        run.right_click(cx, "home-row-oak");
        run.click_id(cx, ENTRY);
        run.backend.hold_core_change();
        run.backend.outdate_core_answers();
        run.answer(cx, "바꾸기");
        if leaves {
            run.click_id(cx, "server-oak");
        }
        run.backend.release_core_change();
        cx.run_until_parked();
        assert_eq!(run.shows(cx, BACKUP_FIRST), !leaves, "{leaves}");
        let told: &[&str] = if leaves { &[NOT_CHANGED] } else { &[] };
        assert_eq!(run.told(cx), told);
    }
}

#[gpui_kit::test]
fn from_the_menu_all_that_is_asked_names_the_server_that_was_clicked(cx: &mut TestAppContext) {
    // Another server is in front than the one whose menu is opened.
    let demo = DemoBackend::core_mockup();
    let since = SystemTime::now();
    demo.set_state("build", RunState::Running { since });
    demo.set_core_answers(|_| CanChange::Yes {
        concerns: Vec::new(),
        may_exceed: true,
        seen: CoreSeen::stand_in(0),
    });
    let run = settings_of(cx, demo);
    run.right_click(cx, "server-build");
    run.click_id(cx, ENTRY);
    assert!(
        run.has(cx, "'건축 서버'의 코어 바꾸기"),
        "{:?}",
        run.names(cx)
    );
    run.click(cx, "Purpur");
    run.answer(cx, "끄고 바꾸기");
    assert!(
        run.has(cx, "'건축 서버'의 코어를 그래도 바꿀까요?"),
        "{:?}",
        run.names(cx)
    );
    run.answer(cx, "끄고 바꾸기");
    assert!(
        run.has(cx, "'건축 서버'를 끄고 바꿀까요?"),
        "{:?}",
        run.names(cx)
    );
    run.answer(cx, "끄고 바꾸기");
    assert!(
        run.shows(cx, "'건축 서버'의 코어를 Purpur 26.4.1로 바꿨습니다"),
        "{:?}",
        run.names(cx)
    );
    let calls = run.backend.calls().into_iter();
    let of: Vec<String> = calls
        .filter_map(|call| match call {
            Call::CanChangeCore(id, _) | Call::ChangeCore(id, ..) | Call::CoreMayStop(id, _) => {
                Some(id)
            }
            _ => None,
        })
        .collect();
    assert!(
        !of.is_empty() && of.iter().all(|id| id == "build"),
        "{of:?}"
    );
    assert_eq!(run.changes().len(), 1);
}

#[gpui_kit::test]
fn a_run_that_was_not_shown_is_not_stopped_but_asked_about(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_overview(OAK, Default::default());
    let run = settings_of(cx, demo);
    run.click(cx, CHANGE);
    run.click(cx, "Purpur");
    run.backend.hold_core_change();
    run.answer(cx, "끄고 바꾸기");
    // While the core is got the server ends and is started again.
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Running { since });
    run.backend.set_overview(OAK, Default::default());
    cx.run_until_parked();
    run.backend.release_core_change();
    cx.run_until_parked();
    assert!(run.has(cx, "코어 바꾸기"), "{:?}", run.names(cx));
    assert!(
        run.shows(cx, "Paper 26.4.1, 빌드 93"),
        "nothing was changed"
    );
    assert!(run.told(cx).is_empty());

    // The answer to this is of the run there is now.
    run.answer(cx, "끄고 바꾸기");
    assert!(run.shows(cx, "Purpur 26.4.1로 바꿨습니다"));
    let runs: Vec<MayStop> = (run.backend.calls().into_iter())
        .filter_map(|call| match call {
            Call::CoreMayStop(_, may_stop) => Some(may_stop),
            _ => None,
        })
        .collect();
    assert!(matches!(
        runs[..],
        [MayStop::Run(first), MayStop::Run(then)] if first != then
    ));
}

/// The server ends and is started again, as a schedule does it or anyone else.
fn start_again(run: &Run, cx: &mut TestAppContext, by_schedule: bool) {
    let restarts = Running {
        server_id: OAK.to_string(),
        schedule_id: "daily-restart".to_string(),
        step: 0,
        doing: Step::Power {
            action: Power::Restart,
        },
        until: None,
    };
    if by_schedule {
        run.backend.set_running_schedules(vec![restarts]);
    }
    let since = SystemTime::now();
    let stopping = RunState::Stopping {
        since,
        overdue: false,
    };
    let states = [
        stopping,
        RunState::Stopped,
        RunState::Starting { since },
        RunState::Running { since },
    ];
    for state in states {
        run.backend.set_state(OAK, state);
        cx.run_until_parked();
    }
    run.backend.set_running_schedules(Vec::new());
    cx.run_until_parked();
}

/// The runs that might be stopped, in the order in which that was asked.
fn runs(run: &Run) -> Vec<MayStop> {
    let calls = run.backend.calls().into_iter();
    calls
        .filter_map(|call| match call {
            Call::CoreMayStop(_, may_stop) => Some(may_stop),
            _ => None,
        })
        .collect()
}

#[gpui_kit::test]
fn a_question_goes_with_the_run_it_was_shown_for(cx: &mut TestAppContext) {
    // Who is on it is not known, so that the question reads the same before
    // and after.
    for by_schedule in [false, true] {
        let run = settings_of(cx, DemoBackend::core_mockup());
        run.click(cx, CHANGE);
        run.answer(cx, "끄고 바꾸기");
        assert!(run.has(cx, "서버를 끄고 바꿀까요?"));
        cx.executor().advance_clock(motion::ARM * 2);

        // The button of the mouse is down as the server is started again.
        let at = run.step(cx, |window, cx| {
            let at = in_dialog(window, "끄고 바꾸기");
            mouse(window, at, true, cx);
            at
        });
        start_again(&run, cx, by_schedule);
        run.step(cx, |window, cx| mouse(window, at, false, cx));
        assert!(runs(&run).is_empty(), "{by_schedule}");

        // It is asked about the server as it is now, and one press is enough.
        let window = "코어 바꾸기";
        assert!(run.has(cx, window) || run.has(cx, "서버를 끄고 바꿀까요?"));
        if run.has(cx, window) {
            run.answer(cx, "끄고 바꾸기");
        }
        run.answer(cx, "끄고 바꾸기");
        let runs = runs(&run);
        assert!(
            matches!(runs[..], [MayStop::Run(run)] if run > 1),
            "{runs:?}"
        );
    }
}

#[gpui_kit::test]
fn the_window_goes_on_with_its_choice_for_the_next_run(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_overview(OAK, Default::default());
    let run = settings_of(cx, demo);
    run.click(cx, CHANGE);
    run.click(cx, "Purpur");
    start_again(&run, cx, false);
    run.backend.set_overview(OAK, Default::default());
    cx.run_until_parked();
    assert!(run.selected(cx, "Purpur"));
    run.answer(cx, "끄고 바꾸기");
    let runs = runs(&run);
    assert!(
        matches!(runs[..], [MayStop::Run(run)] if run > 1),
        "{runs:?}"
    );
}

#[gpui_kit::test]
fn a_refusal_is_asked_about_anew_also_if_the_server_is_off_by_then(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_overview(OAK, Default::default());
    let run = settings_of(cx, demo);
    run.click(cx, CHANGE);
    run.backend.hold_core_change();
    // The core found another run, which has ended as well by now.
    run.backend
        .fail_next_backup(Error::RunSince(OAK.to_string()));
    run.answer(cx, "끄고 바꾸기");
    run.backend.set_state(OAK, RunState::Stopped);
    run.backend.release_core_change();
    cx.run_until_parked();
    assert!(run.has(cx, "코어 바꾸기"), "{:?}", run.names(cx));
    assert!(run.told(cx).is_empty());
}

#[gpui_kit::test]
fn nothing_is_agreed_to_while_the_server_has_no_run_yet(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    demo.hold_starts();
    let run = settings_of(cx, demo);
    run.click(cx, CHANGE);
    run.click(cx, "Purpur");
    assert!(!run.answer_off(cx, "바꾸기"));
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.start(OAK, false, cx));
    });
    cx.run_until_parked();
    assert!(run.answer_off(cx, "끄고 바꾸기"));
    assert!(run.shows(cx, "서버를 켜는 중입니다"));

    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Starting { since });
    cx.run_until_parked();
    assert!(!run.answer_off(cx, "끄고 바꾸기"), "{:?}", run.names(cx));
    assert!(!run.shows(cx, "서버를 켜는 중입니다"));
}

#[gpui_kit::test]
fn an_undo_stops_only_the_run_that_was_shown(cx: &mut TestAppContext) {
    let run = settings_of(cx, DemoBackend::changed_core_mockup());
    run.click(cx, UNDO);
    // It was started again, which nobody has told of yet.
    run.backend.begin_run(OAK);
    run.answer(cx, "끄고 되돌리기");
    let question = "Vanilla 26.3으로 되돌릴까요?";
    assert!(run.has(cx, question), "{:?}", run.names(cx));
    assert!(run.told(cx).is_empty());
    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Running { since });
    cx.run_until_parked();
    run.answer(cx, "끄고 되돌리기");
    assert!(run.shows(cx, "Vanilla 26.3으로 되돌렸습니다"));

    // The user turns to another server, which has a way back of its own, as the
    // refusal comes: nothing is asked of that one.
    let demo = DemoBackend::changed_core_mockup();
    let undo = gpui_kit::block_on(demo.undo_of_core(OAK));
    demo.set_core_undo("lab", undo);
    let run = settings_of(cx, demo);
    run.click(cx, UNDO);
    run.backend.hold_core_change();
    run.backend
        .fail_next_backup(Error::RunSince(OAK.to_string()));
    run.answer(cx, "끄고 되돌리기");
    let turns = cx.update(|cx| {
        cx.observe(&run.model, |model, cx| {
            model.update(cx, |model, cx| {
                let is_there = model.selected().is_some_and(|item| item.id == OAK);
                if is_there && model.core_op(OAK).is_none() {
                    model.select("lab", cx);
                }
            });
        })
    });
    run.backend.release_core_change();
    cx.run_until_parked();
    drop(turns);
    assert!(!run.has(cx, question));
    assert_eq!(run.told(cx), [NOT_UNDONE]);
    run.click(cx, "서버 실행");
    assert!(run.has(cx, UNDO), "the other has its own");

    // The window is gone by then: it is told all the same, and once.
    let run = settings_of(cx, DemoBackend::changed_core_mockup());
    run.click(cx, UNDO);
    run.backend.hold_core_change();
    run.backend
        .fail_next_backup(Error::RunSince(OAK.to_string()));
    run.answer(cx, "끄고 되돌리기");
    common::to_the_tray(&run.model, cx);
    run.backend.release_core_change();
    cx.run_until_parked();
    assert_eq!(run.told(cx), [NOT_UNDONE]);

    // It goes right after it was decided there to ask in it.
    common::gone_at_each_turn(cx, question, |cx| {
        let run = settings_of(cx, DemoBackend::changed_core_mockup());
        run.click(cx, UNDO);
        run.backend.hold_core_change();
        run.backend
            .fail_next_backup(Error::RunSince(OAK.to_string()));
        run.answer(cx, "끄고 되돌리기");
        run.backend.release_core_change();
        run.model
    });

    // Another dialog is in the way: then it is told.
    let run = settings_of(cx, DemoBackend::changed_core_mockup());
    run.click(cx, UNDO);
    run.backend.hold_core_change();
    run.backend
        .fail_next_backup(Error::RunSince(OAK.to_string()));
    run.answer(cx, "끄고 되돌리기");
    run.step(cx, |window, cx| mcsm_ui::dialog("다른 것").open(window, cx));
    run.backend.release_core_change();
    cx.run_until_parked();
    assert_eq!(run.told(cx), [NOT_UNDONE]);
}

#[gpui_kit::test]
fn a_draft_that_was_begun_meanwhile_is_asked_about_before_the_window_opens_anew(
    cx: &mut TestAppContext,
) {
    for from_files in [false, true] {
        for goes_on in [false, true] {
            let run = stopped(cx);
            run.backend.hold_core_change();
            run.backend.outdate_core_answers();
            let asked = if from_files {
                run.click(cx, "파일");
                run.right_click(cx, "server-oak");
                run.click_id(cx, ENTRY);
                "저장하지 않은 내용이 있습니다"
            } else {
                run.click(cx, CHANGE);
                "저장하지 않은 항목이 1개 있습니다. 저장할까요?"
            };
            // What was answered is of the server before.
            run.backend.outdate_core_answers();
            run.answer(cx, "바꾸기");
            if from_files {
                run.click(cx, "server.properties");
                run.click(cx, "파일 내용");
            } else {
                run.click(cx, "JVM 옵션");
            }
            run.step(cx, |window, cx| window.input("-Xss1M", cx));
            run.backend.release_core_change();
            cx.run_until_parked();
            assert!(run.shows(cx, asked), "{from_files}: {:?}", run.names(cx));
            assert!(!run.shows(cx, BACKUP_FIRST));

            run.answer(
                cx,
                if goes_on {
                    "버리기"
                } else {
                    "계속 고치기"
                },
            );
            assert_eq!(run.shows(cx, BACKUP_FIRST), goes_on, "{from_files}");
            assert!(run.told(cx).is_empty(), "{from_files} {goes_on}");
            assert_eq!(run.changes().len(), 1);
        }
    }
}

/// Nobody chose to go on editing: what was refused is told.
#[gpui_kit::test]
fn a_refusal_is_told_if_what_was_begun_meanwhile_cannot_be_saved(cx: &mut TestAppContext) {
    for typed_since in [false, true] {
        for undo in [false, true] {
            let run = match undo {
                true => settings_of(cx, DemoBackend::changed_core_mockup()),
                false => stopped(cx),
            };
            run.backend.hold_core_change();
            if undo {
                run.click(cx, UNDO);
                run.backend
                    .fail_next_backup(Error::RunSince(OAK.to_string()));
                run.answer(cx, "끄고 되돌리기");
            } else {
                run.backend.outdate_core_answers();
                run.click(cx, CHANGE);
                run.backend.outdate_core_answers();
                run.answer(cx, "바꾸기");
            }
            run.click(cx, "자주 쓰는 것");
            run.click(cx, "포트");
            let port = if typed_since { "25570" } else { "70000" };
            run.step(cx, |window, cx| {
                window.press("ctrl-a", cx);
                window.input(port, cx);
            });
            run.backend.release_core_change();
            cx.run_until_parked();
            let asked = "저장하지 않은 항목이 1개 있습니다. 저장할까요?";
            assert!(run.shows(cx, asked), "{undo}: {:?}", run.names(cx));
            if typed_since {
                run.backend.hold_config_saves();
            }
            run.answer(cx, "저장");
            if typed_since {
                assert!(run.told(cx).is_empty(), "it is not known yet");
                run.click(cx, "서버 실행");
                run.click(cx, "JVM 옵션");
                run.step(cx, |window, cx| window.input("-Xss1M", cx));
                run.backend.release_config_saves();
                cx.run_until_parked();
            }
            assert_eq!(run.told(cx).len(), 1, "{typed_since} {undo}");
            assert!(!run.shows(cx, BACKUP_FIRST), "{typed_since} {undo}");
        }
    }
}

#[gpui_kit::test]
fn a_draft_of_another_server_is_not_asked_about(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_state("build", RunState::Stopped);
    let run = settings_of(cx, demo);
    run.right_click(cx, "server-build");
    run.click_id(cx, ENTRY);
    run.click(cx, "Purpur");
    run.backend.hold_core_change();
    run.backend.outdate_core_answers();
    run.answer(cx, "바꾸기");
    run.click(cx, "JVM 옵션");
    run.step(cx, |window, cx| window.input("-Xss1M", cx));
    run.backend.release_core_change();
    cx.run_until_parked();
    assert!(!run.has(cx, "저장하지 않은 항목이 1개 있습니다. 저장할까요?"));
    assert!(
        run.has(cx, "'건축 서버'의 코어 바꾸기"),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn the_button_waits_until_it_is_known_whether_the_server_is_of_a_pack(cx: &mut TestAppContext) {
    let demo = DemoBackend::pack_mockup();
    demo.set_state("cobble", RunState::Stopped);
    demo.hold_pack_about();
    let run = launch(cx, demo);
    run.right_click(cx, "server-cobble");
    run.click_id(cx, ENTRY);
    run.click(cx, "Purpur");
    assert!(run.answer_off(cx, "바꾸기"));
    run.backend.release_pack_about();
    cx.run_until_parked();
    assert!(run.shows(cx, "모드팩과 맞지 않을 수 있습니다."));
    assert!(!run.answer_off(cx, "바꾸기"));
}

#[gpui_kit::test]
fn the_keyboard_stops_at_the_core_among_what_was_found(cx: &mut TestAppContext) {
    let demo = DemoBackend::changed_core_mockup();
    demo.set_state(OAK, RunState::Stopped);
    let run = settings_of(cx, demo);
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1100.), px(420.)));
    cx.run_until_parked();
    run.click(cx, "설정 찾기");
    // Entries of files are found with it.
    run.step(cx, |window, cx| window.input("기", cx));
    run.tab_to(cx, UNDO);
    run.press(cx, "tab");
    assert!(run.focused(cx, CHANGE));

    // Down the list until the core is long out of sight, and back.
    for _ in 0..12 {
        run.press(cx, "tab");
        assert!(!run.focused(cx, CHANGE));
    }
    assert!(!run.has(cx, CHANGE), "it is out of sight");
    for _ in 0..12 {
        run.press(cx, "shift-tab");
    }
    assert!(run.focused(cx, CHANGE), "{:?}", run.names(cx));
    let (top, line) = run.step(cx, |window, _| {
        let card = window.find("settings-card").bounds();
        (card.top(), window.find_by_label(CHANGE).bounds())
    });
    assert!(line.top() >= top, "it is brought into view");
    run.press(cx, "shift-tab");
    assert!(run.focused(cx, UNDO));

    // What cannot be pressed is no place to stop at.
    run.backend.set_state(OAK, RunState::Unknown);
    cx.run_until_parked();
    run.press(cx, "tab");
    run.press(cx, "tab");
    assert!(!run.focused(cx, CHANGE));
}

#[gpui_kit::test]
fn the_core_is_found_in_the_settings_and_can_be_changed_there(cx: &mut TestAppContext) {
    let run = stopped(cx);
    let look_for = |cx: &mut TestAppContext, query: &str| {
        run.click(cx, "설정 찾기");
        run.press(cx, "ctrl-a");
        run.step(cx, |window, cx| window.input(query, cx));
    };
    for query in ["코어", "버전", "버전 바꾸기", "업데이트", "Paper", "purpur"] {
        look_for(cx, query);
        assert!(run.has(cx, CHANGE), "{query}: {:?}", run.names(cx));
        assert!(run.shows(cx, "Paper 26.4.1, 빌드 93"), "{query}");
    }
    look_for(cx, "난이도");
    assert!(!run.has(cx, CHANGE), "only where it is looked for");
    look_for(cx, "코어");
    run.tab_to(cx, CHANGE);
    run.press(cx, "enter");
    assert!(run.shows(cx, BACKUP_FIRST));
}

#[gpui_kit::test]
fn what_waits_is_asked_about_before_the_core_comes_back(cx: &mut TestAppContext) {
    let run = settings_of(cx, DemoBackend::changed_core_mockup());
    let undos = |run: &Run| {
        let calls = run.backend.calls();
        let undo = Call::UndoCore(OAK.to_string());
        calls.iter().filter(|call| **call == undo).count()
    };
    let refused = |cx: &mut TestAppContext| {
        run.backend
            .fail_next_backup(Error::ContentWaits(OAK.to_string()));
        run.click(cx, UNDO);
        run.answer(cx, "끄고 되돌리기");
        assert!(
            run.shows(cx, "'참나무 마을'에 다음에 켤 때 바뀔 콘텐츠가 있습니다."),
            "{:?}",
            run.names(cx)
        );
    };
    refused(cx);
    run.answer(cx, "취소");
    assert_eq!(undos(&run), 1);
    assert!(run.has(cx, UNDO), "it can be taken back still");
    refused(cx);
    run.answer(cx, "버리고 되돌리기");
    assert_eq!(undos(&run), 3);
    assert!(run.shows(cx, "Vanilla 26.3으로 되돌렸습니다"));
    assert!(run.told(cx).is_empty());
}

#[gpui_kit::test]
fn what_waits_is_asked_about_only_where_the_core_was_to_come_back(cx: &mut TestAppContext) {
    let refused = |cx: &mut TestAppContext| {
        let demo = DemoBackend::changed_core_mockup();
        let run = settings_of(cx, demo.with_server("lab", "모드 실험실"));
        run.backend.hold_core_change();
        run.backend
            .fail_next_backup(Error::ContentWaits(OAK.to_string()));
        run.click(cx, UNDO);
        run.answer(cx, "끄고 되돌리기");
        common::Refused {
            model: run.model,
            backend: run.backend,
            comes: |backend| backend.release_core_change(),
            done: |backend| {
                let undo = Call::UndoCore(OAK.to_string());
                let calls = backend.calls();
                calls.iter().filter(|call| **call == undo).count()
            },
        }
    };
    let yes = "버리고 되돌리기";
    common::asked_only_where_it_belongs(cx, yes, NOT_UNDONE, refused, None);
}
