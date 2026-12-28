//! The line "코어" of the settings of a server with its window and the question
//! of the undo, and the kept cores in the app's settings.

use std::{
    cell::Cell,
    rc::Rc,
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
    backup::{BackupJob, Stage, Work},
    core_change::{CanChange, Concern, CoreWish, Undo, Why},
    jobs::JobState,
    model::ServerKind,
    run::RunState,
};
use mcsm_manager::{
    AppModel, CoreSeen, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    open_main_window,
};
use mcsm_ui::tokens::motion;
use serde_json::Value as Json;

const OAK: &str = "oak";
const CHANGE: &str = "서버의 코어 바꾸기";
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

    fn asked(&self) -> usize {
        let calls = self.backend.calls();
        calls
            .iter()
            .filter(|call| matches!(call, Call::CanChangeCore(..)))
            .count()
    }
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

#[gpui_kit::test]
fn undoing_asks_and_the_button_goes_after(cx: &mut TestAppContext) {
    let demo = DemoBackend::core_mockup();
    demo.set_core_undo(OAK, Some(undo_to_vanilla(true)));
    let run = settings_of(cx, demo);
    run.click(cx, "Vanilla 26.3으로 되돌리기");

    assert!(run.has(cx, "Vanilla 26.3으로 되돌릴까요?"));
    assert!(run.shows(cx, "서버 전체가 어제 "));
    assert!(run.shows(cx, "코어를 바꾸기 전으로 돌아갑니다"));
    assert!(run.shows(cx, "그 뒤에 플레이한 내용은 사라집니다."));
    assert!(run.shows(cx, "지금 상태는 먼저 백업합니다."));
    assert!(run.shows(cx, "4명이 접속해 있습니다"));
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
        run.model
            .update(cx, |model, cx| model.open(Page::AppSettings, cx));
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
