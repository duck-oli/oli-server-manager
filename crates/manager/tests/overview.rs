//! The overview page against a backend that only remembers what it was asked.
//! Nothing here touches the disk, the network or a server.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ClipboardItem, Entity, InputEvent as _, Modifiers,
    MouseMoveEvent, Pixels, Point, Role, ScrollDelta, TestAppContext, VisualTestContext, Window,
    WindowVisibility, point, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    metrics::{Overview, Reading, Usage},
    net_agent::NetState,
    ping::Players,
    reach::News,
    run::{Level, RunState},
};
use mcsm_manager::{
    AppModel, BrokenWhy, Desktop, NoAddress, Notification, OpenError, Page, Place,
    demo::{Call, DemoBackend},
    open_main_window,
};
use serde_json::Value;

const OAK: &str = "oak";
const LAB: &str = "lab";
const BUILD: &str = "build";
const INPUT: &str = "서버 명령어";
/// Said while an answer takes long.
const WAITING: &str = "서버의 답을 기다리는 중입니다";
const NOT_RUNNING: &str = "서버가 꺼져 있습니다. 서버를 켠 뒤 다시 시도하세요.";
const NOT_READ: &str = "서버가 명령을 제때 읽지 못하고 있습니다. 잠시 기다린 뒤 다시 보내세요.";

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
    cx.run_until_parked();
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

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.step(cx, |window, cx| window.press(key, cx));
    }

    fn type_text(&self, cx: &mut TestAppContext, text: &str) {
        self.step(cx, |window, cx| window.input(text, cx));
    }

    /// Moves the mouse there, as a user would.
    fn move_to(&self, cx: &mut TestAppContext, position: Point<Pixels>) {
        self.step(cx, |window, cx| {
            window.dispatch_event(
                MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }
                .to_platform_input(),
                cx,
            );
        });
    }

    /// Scrolls the console by this many pixels; up is positive.
    fn scroll_console(&self, cx: &mut TestAppContext, pixels: f32) {
        self.step(cx, |window, cx| {
            window.scroll(
                "console",
                ScrollDelta::Pixels(point(px(0.), px(pixels))),
                cx,
            );
        });
    }

    fn set_state(&self, cx: &mut TestAppContext, id: &str, state: RunState) {
        self.backend.set_state(id, state);
        cx.run_until_parked();
    }

    fn set_overview(&self, cx: &mut TestAppContext, id: &str, overview: Overview) {
        self.backend.set_overview(id, overview);
        cx.run_until_parked();
    }

    fn overview(&self, cx: &mut TestAppContext, id: &str) -> Overview {
        cx.read(|cx| {
            let model = self.model.read(cx);
            let item = model.servers().iter().find(|item| item.id == id).unwrap();
            item.view().unwrap().overview.clone()
        })
    }

    fn line(&self, cx: &mut TestAppContext, id: &str, level: Level, text: &str) {
        self.backend.push_line(id, level, text);
        // Lines that come close together are shown together.
        self.advance(cx, 100);
    }

    fn calls(&self) -> Vec<Call> {
        self.backend.calls()
    }

    fn sent(&self) -> Vec<String> {
        let sent = |call| match call {
            Call::Send(_, command) => Some(command),
            _ => None,
        };
        self.calls().into_iter().filter_map(sent).collect()
    }

    /// The accessibility tree of a new frame.
    fn tree(&self, cx: &mut TestAppContext) -> Value {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
        })
    }

    /// Every accessible name on the screen.
    fn names(&self, cx: &mut TestAppContext) -> Vec<String> {
        let mut names = Vec::new();
        collect(&self.tree(cx), &mut names);
        names
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
    }

    /// What assistive technology is told of the node with this name.
    fn node(&self, cx: &mut TestAppContext, name: &str) -> Value {
        fn find<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
            match value {
                Value::Object(map) => {
                    let aria = map.get("aria");
                    if aria.and_then(|aria| aria.get("label")) == Some(&Value::from(name)) {
                        return aria;
                    }
                    map.values().find_map(|value| find(value, name))
                }
                Value::Array(list) => list.iter().find_map(|value| find(value, name)),
                _ => None,
            }
        }
        let tree = self.tree(cx);
        find(&tree, name)
            .unwrap_or_else(|| panic!("nothing is called {name}"))
            .clone()
    }

    fn value(&self, cx: &mut TestAppContext) -> String {
        let node = self.node(cx, INPUT);
        node["value"].as_str().unwrap_or_default().to_string()
    }

    fn placeholder(&self, cx: &mut TestAppContext) -> String {
        let node = self.node(cx, INPUT);
        node["placeholder"].as_str().unwrap_or_default().to_string()
    }

    fn focused(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).focused() == Some(true)
        })
    }

    /// Presses Tab until the element with this name has the focus.
    fn tab_to(&self, cx: &mut TestAppContext, name: &str) {
        for _ in 0..40 {
            self.press(cx, "tab");
            if self.focused(cx, name) {
                return;
            }
        }
        panic!("Tab does not reach {name}");
    }

    /// Where the curve of the chosen server is, in the window.
    fn curve_at(&self, cx: &mut TestAppContext, step: usize) -> Point<Pixels> {
        let bounds = self.step(cx, |window, _| window.find("usage-oak").bounds());
        point(
            bounds.left() + bounds.size.width * ((step + 1) as f32 / 60.),
            bounds.top() + px(48.),
        )
    }

    /// What the copy button puts into the clipboard; `"-"` if nothing.
    fn copied(&self, cx: &mut TestAppContext) -> String {
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("-".to_string())));
        self.click_id(cx, "copy-address");
        self.clipboard(cx).unwrap_or_default()
    }

    fn send_is_disabled(&self, cx: &mut TestAppContext) -> bool {
        let button = self.step(cx, |window, _| window.find_by_label("보내기").disabled());
        button == Some(true)
    }

    /// Whether something on the screen is called exactly this.
    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.names(cx).iter().any(|shown| shown == name)
    }

    fn open_page(&self, cx: &mut TestAppContext, page: Page) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.open(page, cx)));
        cx.run_until_parked();
    }

    fn advance(&self, cx: &mut TestAppContext, millis: u64) {
        cx.executor().advance_clock(Duration::from_millis(millis));
        cx.run_until_parked();
    }

    fn clipboard(&self, cx: &mut TestAppContext) -> Option<String> {
        cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }
}

fn collect(value: &Value, names: &mut Vec<String>) {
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

fn crashed(report: Option<PathBuf>) -> RunState {
    RunState::Crashed {
        code: Some(1),
        report,
    }
}

fn mockup(cx: &mut TestAppContext) -> Run {
    launch(cx, DemoBackend::mockup())
}

/// The names of the console's lines on the screen, oldest first.
fn lines(run: &Run, cx: &mut TestAppContext) -> Vec<String> {
    let names = run.names(cx);
    let marked = |name: &String| name.contains("줄 ");
    names.into_iter().filter(marked).collect()
}

// The looks of 1.0

#[gpui_kit::test]
fn a_server_that_takes_commands_says_how_one_looks(cx: &mut TestAppContext) {
    let run = mockup(cx);
    assert_eq!(run.placeholder(cx), "명령어 입력 (예: say 안녕하세요)");
    assert!(!run.has(cx, "서버를 켜면 명령어를 보낼 수 있습니다"));
}

#[gpui_kit::test]
fn a_console_without_lines_says_that_there_are_none(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new().with_server(OAK, "참나무 마을"));
    run.set_state(cx, OAK, running());
    assert!(run.has(cx, "아직 기록이 없습니다"));
    run.line(cx, OAK, Level::Info, "줄 1.");
    assert!(!run.has(cx, "아직 기록이 없습니다"));
}

/// A line that is too long for one row goes on below its own words, not below
/// the time.
#[gpui_kit::test]
fn a_long_line_of_the_console_stays_beside_its_time(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let long = format!("{}줄 끝.", "긴 줄 ".repeat(60));
    run.line(cx, OAK, Level::Info, &long);
    let label = lines(&run, cx).pop().expect("the line is on the screen");
    let (row, words) = run.step(cx, |window, _| {
        let row = window.find_by_label(&label);
        let id = row.path().last().unwrap().clone();
        let words = window.within(id).find("console-text").bounds();
        (row.bounds(), words)
    });
    assert!(
        row.size.height > px(30.),
        "it takes more than one row: {row:?}"
    );
    assert!(words.left() > row.left() + px(40.), "{words:?} in {row:?}");
    assert_eq!(words.size.height, row.size.height);
}

/// `overview` with one more reading, so many seconds after the last.
fn read_on(mut overview: Overview, seconds: u64, change: impl FnOnce(&mut Usage)) -> Overview {
    let mut next = *overview.history.last().unwrap();
    overview.history_now += Duration::from_secs(seconds);
    next.at = overview.history_now;
    change(&mut next.usage);
    Arc::make_mut(&mut overview.history).push(next);
    overview.usage = Some(next.usage);
    overview
}

// What the brief names

#[gpui_kit::test]
fn hover_shows_past_value(cx: &mut TestAppContext) {
    let run = mockup(cx);
    assert!(run.shows(cx, "23%"));
    assert!(run.shows(cx, "최근 5분"));

    let at = run.curve_at(cx, 40);
    run.move_to(cx, at);
    assert!(run.shows(cx, "92%"));
    assert!(run.shows(cx, "1분 35초 전"));

    run.move_to(cx, point(px(0.), px(0.)));
    let names = run.names(cx);
    assert!(names.iter().any(|name| name == "23%"), "{names:?}");
    assert!(names.iter().any(|name| name == "최근 5분"), "{names:?}");
    assert!(!run.shows(cx, "1분 35초 전"));
}

#[gpui_kit::test]
fn memory_tab(cx: &mut TestAppContext) {
    let run = mockup(cx);
    assert!(!run.shows(cx, "4.1 GB"));
    run.click(cx, "메모리");
    assert!(run.shows(cx, "4.1 GB"));

    // A step of the past is told in the same way.
    let at = run.curve_at(cx, 40);
    run.move_to(cx, at);
    assert!(run.shows(cx, "3.8 GB"));
    assert!(run.shows(cx, "1분 35초 전"));
}

#[gpui_kit::test]
fn the_curve_moves_to_new_values_of_the_same_metric(cx: &mut TestAppContext) {
    let run = mockup(cx);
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
    assert!(!asks_for_frames(cx));
    let overview = read_on(run.overview(cx, OAK), 1, |usage| usage.cpu = 60.);
    run.set_overview(cx, OAK, overview);
    assert!(asks_for_frames(cx));
    // The other metric is another curve.
    run.click(cx, "메모리");
    // The mark of the tabs is there before a curve would be.
    cx.executor().advance_clock(mcsm_ui::tokens::motion::MOVE);
    assert!(!asks_for_frames(cx));
}

#[gpui_kit::test]
fn command_is_sent_and_kept_in_history(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.click(cx, INPUT);
    run.type_text(cx, "say 안녕");
    run.press(cx, "enter");
    assert_eq!(run.sent(), ["say 안녕"]);
    assert_eq!(run.value(cx), "");

    run.press(cx, "up");
    assert_eq!(run.value(cx), "say 안녕");
    run.press(cx, "down");
    assert_eq!(run.value(cx), "");
}

#[gpui_kit::test]
fn command_input_disabled_when_stopped(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.set_state(cx, OAK, RunState::Stopped);
    // Why is said in words of their own, not in the faint ones of a field
    // that is off.
    assert!(run.has(cx, "서버를 켜면 명령어를 보낼 수 있습니다"));
    assert_eq!(run.placeholder(cx), "");
    let disabled = run.step(cx, |window, _| window.find_by_label("보내기").disabled());
    assert_eq!(disabled, Some(true));
    run.click(cx, INPUT);
    run.type_text(cx, "say");
    run.press(cx, "enter");
    assert_eq!(run.value(cx), "");
    assert_eq!(run.sent(), Vec::<String>::new());
}

#[gpui_kit::test]
fn scrolling_up_pauses_follow(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for n in 1..=200 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    assert!(lines(&run, cx).iter().any(|line| line.ends_with("줄 200.")));

    run.scroll_console(cx, 400.);
    let before = lines(&run, cx);
    assert!(
        !before.iter().any(|line| line.ends_with("줄 200.")),
        "{before:?}"
    );
    let first = before.first().unwrap().clone();
    let top = run.step(cx, |window, _| window.find_by_label(&first).bounds());

    run.line(cx, OAK, Level::Info, "줄 201.");
    assert!(!run.shows(cx, "줄 201."));
    let now = run.step(cx, |window, _| window.find_by_label(&first).bounds());
    assert_eq!(now, top, "the place stays");

    // Down to the end, and it follows again.
    for _ in 0..10 {
        run.scroll_console(cx, -400.);
    }
    assert!(run.shows(cx, "줄 201."));
    run.line(cx, OAK, Level::Info, "줄 202.");
    assert!(run.shows(cx, "줄 202."));
}

#[gpui_kit::test]
fn players_without_names(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let mut overview = run.overview(cx, OAK);
    overview.players = Players {
        online: 4,
        max: 20,
        names: ["민들레", "도토리", "솔방울"].map(str::to_string).to_vec(),
    };
    run.set_overview(cx, OAK, overview);
    let names = run.names(cx);
    for name in ["민들레", "도토리", "솔방울", "그 밖에 1명", "4 / 20"] {
        assert!(names.iter().any(|shown| shown == name), "{name}: {names:?}");
    }
    assert!(!run.shows(cx, "이끼돌님") && !names.iter().any(|shown| shown == "이끼돌"));
    assert!(run.shows(cx, "접속자 4 / 20"), "the bar says both numbers");
}

#[gpui_kit::test]
fn crash_banner(cx: &mut TestAppContext) {
    let run = mockup(cx);
    assert!(!run.shows(cx, "서버가 갑자기 꺼졌습니다"));

    run.set_state(cx, OAK, crashed(None));
    assert!(run.shows(cx, "서버가 갑자기 꺼졌습니다"));
    assert!(!run.shows(cx, "오류 보고서 열기"));
    run.click_id(cx, "crash-logs");
    assert!(run.calls().contains(&Call::Open(OAK.into(), Place::Logs)));

    let report = PathBuf::from(r"C:\s\crash-reports\crash-2026-12-27-server.txt");
    run.set_state(cx, OAK, crashed(Some(report.clone())));
    run.click(cx, "오류 보고서 열기");
    let open = Call::Open(OAK.into(), Place::CrashReport(report));
    assert!(run.calls().contains(&open), "{:?}", run.calls());
    run.click(cx, "보고서 폴더 열기");
    let open = Call::Open(OAK.into(), Place::CrashReports);
    assert!(run.calls().contains(&open), "{:?}", run.calls());
}

#[gpui_kit::test]
fn copy_address(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.click(cx, "주소 복사");
    assert_eq!(run.clipboard(cx).as_deref(), Some("192.168.0.12:25565"));
    // Which address it was is said, and the button keeps its name.
    assert!(run.has(cx, "같은 네트워크 주소를 복사했습니다"));
    assert!(run.has(cx, "주소 복사"));
}

#[gpui_kit::test]
fn an_address_that_leads_in_from_outside_is_said_to_be_one(cx: &mut TestAppContext) {
    for address in ["203.0.113.7", "mc.example.com:25566"] {
        let backend = DemoBackend::mockup();
        backend.set_address(Ok(address.to_string()));
        let run = launch(cx, backend);
        run.click(cx, "주소 복사");
        assert_eq!(run.clipboard(cx).as_deref(), Some(address));
        assert!(
            run.has(cx, "밖에서 접속하는 주소를 복사했습니다"),
            "{address}"
        );
    }
}

// The decisions

#[gpui_kit::test]
fn what_was_copied_is_not_said_of_another_server(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.click(cx, "주소 복사");
    assert!(run.shows(cx, "주소를 복사했습니다"));
    run.click(cx, "모드 실험실, 꺼짐");
    assert!(!run.shows(cx, "주소를 복사했습니다"));
    assert!(run.shows(cx, "주소 복사"));
}

#[gpui_kit::test]
fn a_command_loses_only_its_leading_slash(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.click(cx, INPUT);
    for typed in ["/say  a ", "//wand", "  say b", "/", "   "] {
        run.type_text(cx, typed);
        run.press(cx, "enter");
        // What is not sent stays; the next one starts over.
        run.step(cx, |window, cx| {
            for _ in 0..typed.len() {
                window.press("backspace", cx);
            }
        });
    }
    assert_eq!(run.sent(), ["say  a ", "/wand", "  say b"]);
}

#[gpui_kit::test]
fn the_send_button_sends_too(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.click(cx, INPUT);
    run.type_text(cx, "list");
    run.click(cx, "보내기");
    assert_eq!(run.sent(), ["list"]);
    assert_eq!(run.value(cx), "");
    // The line typed is in the console, as the core writes it there.
    assert!(run.shows(cx, "> list"));
}

#[gpui_kit::test]
fn a_refused_command_stays_with_its_reason(cx: &mut TestAppContext) {
    let refusals = [
        (
            Error::CommandsWaiting("a".into()),
            "서버가 명령을 제때 읽지 못하고 있습니다. 잠시 기다린 뒤 다시 보내세요.",
        ),
        (
            Error::ConsoleClosed("a".into()),
            "서버가 더 이상 명령을 받지 않습니다. 끄기를 다시 누르고, 그래도 안 되면 강제로 끄세요.",
        ),
    ];
    let run = mockup(cx);
    run.click(cx, INPUT);
    for (error, reason) in refusals {
        run.backend.fail_next_send(error);
        run.type_text(cx, "say a");
        run.press(cx, "enter");
        assert_eq!(run.value(cx), "say a");
        assert!(run.shows(cx, reason), "{reason}");
        assert!(
            cx.read(|cx| run.model.read(cx).question().is_none()),
            "no dialog"
        );

        run.type_text(cx, "b");
        assert!(!run.shows(cx, reason), "it goes with the next change");
        run.press(cx, "backspace");
        run.step(cx, |window, cx| {
            for _ in 0..5 {
                window.press("backspace", cx);
            }
        });
    }
}

#[gpui_kit::test]
fn history_is_kept_per_server_and_survives_the_window(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.set_state(cx, LAB, running());
    run.click(cx, INPUT);
    for command in ["one", "two", "two"] {
        run.type_text(cx, command);
        run.press(cx, "enter");
    }
    run.press(cx, "up");
    assert_eq!(run.value(cx), "two");
    run.press(cx, "up");
    assert_eq!(run.value(cx), "one", "a command is kept once in a row");
    run.press(cx, "up");
    assert_eq!(run.value(cx), "one", "there is nothing older");

    run.click(cx, "모드 실험실, 켜짐");
    run.click(cx, INPUT);
    run.press(cx, "up");
    assert_eq!(run.value(cx), "");

    // The window goes and comes back.
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert!(run.window(cx).is_none());
    cx.update(|cx| {
        run.model.update(cx, |model, cx| {
            model.show_window(cx);
            model.select(OAK, cx);
        })
    });
    cx.run_until_parked();
    run.click(cx, INPUT);
    run.press(cx, "up");
    assert_eq!(run.value(cx), "two");
}

#[gpui_kit::test]
fn a_command_can_be_typed_while_starting_and_stopping(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for state in [
        RunState::Starting {
            since: SystemTime::now(),
        },
        RunState::Stopping {
            since: SystemTime::now(),
            overdue: false,
        },
    ] {
        run.set_state(cx, OAK, state);
        run.click(cx, INPUT);
        run.type_text(cx, "a");
        run.press(cx, "enter");
    }
    assert_eq!(run.sent(), ["a", "a"]);
}

#[gpui_kit::test]
fn a_server_that_is_prepared_says_why_no_command_goes(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new().with_server(OAK, "참나무 마을"));
    // The start does not end, and the core has no process yet.
    run.backend.hold_starts();
    run.click(cx, "켜기");
    let why = "서버를 켤 준비를 하고 있습니다. 곧 명령어를 보낼 수 있습니다";
    assert!(run.has(cx, why));
    assert_eq!(run.placeholder(cx), "");
    run.click(cx, INPUT);
    run.type_text(cx, "a");
    assert_eq!(run.value(cx), "");
}

/// What is typed there does not make the reason an error: red is for a command
/// that was refused.
#[gpui_kit::test]
fn a_draft_leaves_the_reason_as_it_is(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.click(cx, INPUT);
    run.type_text(cx, "say hi");
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(run.value(cx), "say hi");
    let said = ["command-off", "command-refused"]
        .map(|id| run.step(cx, |window, _| window.try_find(id).is_some()));
    assert_eq!(said, [true, false]);
}

#[gpui_kit::test]
fn keyboard_walks_the_curve(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let curve = "CPU 최근 5분, 지금 23%, 최고 92%";
    run.tab_to(cx, curve);
    assert!(run.shows(cx, "최근 5분"));
    assert_eq!(run.node(cx, curve)["value"], "지금, 23%");

    run.press(cx, "left");
    assert!(run.shows(cx, "10초 전"));
    for _ in 0..8 {
        run.press(cx, "left");
    }
    assert!(run.shows(cx, "1분 30초 전"));
    assert_eq!(run.node(cx, curve)["value"], "1분 30초 전, 80%");
    run.press(cx, "home");
    assert!(run.shows(cx, "5분 전"));
    run.press(cx, "left");
    assert!(run.shows(cx, "5분 전"), "there is nothing older");
    run.press(cx, "pageup");
    assert!(run.shows(cx, "4분 전"));
    run.press(cx, "end");
    assert!(!run.shows(cx, "초 전"));
    assert!(!run.shows(cx, "분 전"));
    run.press(cx, "right");
    assert!(!run.shows(cx, "초 전"));
    assert!(!run.shows(cx, "분 전"));
    run.press(cx, "left");
    run.press(cx, "escape");
    assert!(!run.shows(cx, "초 전"));
    assert!(!run.shows(cx, "분 전"));

    // It goes with the focus.
    run.press(cx, "left");
    assert!(run.shows(cx, "10초 전"));
    run.press(cx, "tab");
    assert!(!run.shows(cx, "10초 전"));
}

#[gpui_kit::test]
fn no_zero_before_the_first_measurement(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let mut overview = run.overview(cx, OAK);
    overview.usage = None;
    overview.history = Arc::new(vec![Reading {
        at: overview.history_now - Duration::from_secs(145),
        after_gap: false,
        usage: Usage {
            cpu: 40.,
            memory_mb: 1024,
            net: None,
        },
    }]);
    run.set_overview(cx, OAK, overview);
    let names = run.names(cx);
    assert!(names.iter().any(|name| name == "—"), "{names:?}");
    assert!(!names.iter().any(|name| name == "0%"), "{names:?}");
    run.click(cx, "메모리");
    assert!(!run.shows(cx, "0.0 GB"));
    run.click(cx, "CPU");

    // A step without a value.
    let at = run.curve_at(cx, 10);
    run.move_to(cx, at);
    let names = run.names(cx);
    assert!(names.iter().any(|name| name == "—"), "{names:?}");
    assert!(names.iter().any(|name| name == "4분 5초 전"), "{names:?}");
    let at = run.curve_at(cx, 30);
    run.move_to(cx, at);
    assert!(run.shows(cx, "40%"));

    // A server that is off uses nothing.
    run.move_to(cx, point(px(0.), px(0.)));
    run.set_state(cx, OAK, RunState::Stopped);
    assert!(!run.has(cx, "0%"));
    run.click(cx, "메모리");
    assert!(!run.has(cx, "0 GB"));
}

#[gpui_kit::test]
fn the_address_is_read_again_and_the_button_says_why_without_one(cx: &mut TestAppContext) {
    let backend = DemoBackend::mockup();
    backend.set_address(Err(NoAddress::NoNetwork));
    let run = launch(cx, backend);
    let node = run.node(cx, "주소 복사");
    let disabled = run.step(cx, |window, _| window.find_by_label("주소 복사").disabled());
    assert_eq!(disabled, Some(true));
    assert_eq!(
        node["description"],
        "네트워크에 연결되어 있지 않아 주소를 알 수 없습니다"
    );
    run.click(cx, "주소 복사");
    assert_eq!(run.clipboard(cx), None);

    // Read again when the server starts.
    run.backend.set_address(Ok("10.0.0.2:25570".to_string()));
    run.set_state(cx, OAK, RunState::Stopped);
    run.set_state(
        cx,
        OAK,
        RunState::Starting {
            since: SystemTime::now(),
        },
    );
    run.click(cx, "주소 복사");
    assert_eq!(run.clipboard(cx).as_deref(), Some("10.0.0.2:25570"));

    // And when the page is opened.
    run.backend.set_address(Ok("10.0.0.3:25570".to_string()));
    cx.update(|cx| {
        run.model.update(cx, |model, cx| {
            model.open(Page::Performance, cx);
            model.open(Page::Overview, cx);
        })
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    run.click(cx, "주소 복사");
    assert_eq!(run.clipboard(cx).as_deref(), Some("10.0.0.3:25570"));
}

#[gpui_kit::test]
fn only_visible_lines_are_laid_out_and_a_long_one_wraps(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for n in 1..=5000 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    let shown = lines(&run, cx);
    assert!(shown.len() < 60, "{}", shown.len());
    assert!(shown.iter().any(|line| line.ends_with("줄 5000.")));

    let long = format!("줄 {}", "가".repeat(100_000));
    run.line(cx, OAK, Level::Info, &long);
    let shown = lines(&run, cx);
    let line = shown.last().unwrap();
    assert!(line.chars().count() < 5_000, "{}", line.chars().count());
    let bounds = run.step(cx, |window, _| window.find_by_label(line).bounds());
    assert!(bounds.size.height > px(44.), "{bounds:?}");
}

#[gpui_kit::test]
fn text_of_players_is_plain(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.line(
        cx,
        OAK,
        Level::Info,
        "[20:03:15] [Server thread/INFO]: <a> 줄\u{1b}[31m\u{7}\u{202e}x\ty§cz",
    );
    let names = run.names(cx);
    let line = names.iter().find(|name| name.contains("<a>")).unwrap();
    assert!(line.ends_with("<a> 줄[31mx    yz"), "{line:?}");
    assert!(
        !line.contains("Server thread"),
        "the console has its own times"
    );

    run.line(cx, OAK, Level::Warn, "[20:03:16 WARN]: 줄 느립니다");
    assert!(run.shows(cx, "경고, "));
    run.line(cx, OAK, Level::Error, "줄 at a.b(C.java:1)");
    assert!(run.shows(cx, "오류, "));
}

#[gpui_kit::test]
fn a_console_read_anew_keeps_following(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for n in 1..=50 {
        run.line(cx, OAK, Level::Info, &format!("줄 {n}."));
    }
    // More than the channel holds, so that the model reads the console anew.
    for n in 51..=600 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    assert!(run.shows(cx, "줄 600."));
    run.line(cx, OAK, Level::Info, "줄 601.");
    assert!(run.shows(cx, "줄 601."));
}

#[gpui_kit::test]
fn another_server_fills_the_console_with_its_own_lines(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.line(cx, OAK, Level::Info, "줄 참나무.");
    for n in 1..=100 {
        run.line(cx, LAB, Level::Info, &format!("줄 {n}."));
    }
    run.click(cx, "모드 실험실, 꺼짐");
    assert!(!run.shows(cx, "참나무."));
    assert!(run.shows(cx, "줄 100."), "from the newest ones");
    run.click(cx, "참나무 마을, 켜짐");
    assert!(run.shows(cx, "참나무."));
}

#[gpui_kit::test]
fn a_folder_that_is_gone_is_told(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.backend.fail_next_open(OpenError::Gone);
    run.click_id(cx, "open-logs");
    assert!(run.calls().contains(&Call::Open(OAK.into(), Place::Logs)));
    assert!(run.shows(cx, "기록 폴더를 찾을 수 없습니다."));
    assert!(run.shows(cx, "서버를 한 번 켜면 생깁니다."));
}

#[gpui_kit::test]
fn the_keyboard_reaches_every_part_of_the_overview(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.set_state(cx, OAK, crashed(None));
    for name in [
        "주소 복사",
        "CPU",
        "CPU 최근 5분, 지금 꺼짐, 최고 92%",
        "콘솔",
    ] {
        run.tab_to(cx, name);
    }
    // Two buttons open the logs folder, so they go by their ids.
    for id in ["crash-logs", "open-logs"] {
        let reached = (0..40).any(|_| {
            run.press(cx, "tab");
            run.step(cx, |window, _| window.find(id).focused() == Some(true))
        });
        assert!(reached, "{id}");
    }
    run.set_state(cx, OAK, running());
    for name in [INPUT, "보내기", "접속자 이름"] {
        run.tab_to(cx, name);
    }
}

#[gpui_kit::test]
fn the_keyboard_scrolls_the_console(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for n in 1..=300 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    run.tab_to(cx, "콘솔");
    run.press(cx, "home");
    assert!(run.shows(cx, "민들레님이 접속했습니다"));
    run.press(cx, "end");
    assert!(run.shows(cx, "줄 300."));
    run.press(cx, "up");
    run.press(cx, "pageup");
    assert!(!run.shows(cx, "줄 300."));
    run.line(cx, OAK, Level::Info, "줄 301.");
    assert!(!run.shows(cx, "줄 301."));
    for _ in 0..4 {
        run.press(cx, "pagedown");
    }
    assert!(run.shows(cx, "줄 301."));
    run.line(cx, OAK, Level::Info, "줄 302.");
    assert!(run.shows(cx, "줄 302."));
}

// What the review asked for

#[gpui_kit::test]
fn a_command_waits_in_the_field_for_its_answer(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.backend.hold_sends();
    run.click(cx, INPUT);
    run.type_text(cx, "say a");
    run.press(cx, "enter");
    run.type_text(cx, "b");
    for key in ["backspace", "up", "ctrl-z", "enter"] {
        run.press(cx, key);
    }
    assert_eq!(run.value(cx), "say a", "it stays and takes no change");
    assert_eq!(run.sent(), ["say a"], "a second Enter does nothing");
    assert!(run.send_is_disabled(cx));

    // Said only when the answer takes longer than a moment.
    assert!(!run.shows(cx, WAITING));
    run.advance(cx, 700);
    assert!(run.shows(cx, WAITING));

    run.backend.answer_send(OAK, Ok(()));
    cx.run_until_parked();
    assert_eq!(run.value(cx), "");
    assert!(!run.shows(cx, WAITING));
    run.press(cx, "up");
    assert_eq!(run.value(cx), "say a");
}

#[gpui_kit::test]
fn a_command_and_its_refusal_belong_to_the_server(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.set_state(cx, LAB, running());
    run.backend.hold_sends();
    run.click(cx, INPUT);
    run.type_text(cx, "one");
    run.press(cx, "enter");

    run.click(cx, "모드 실험실, 켜짐");
    assert_eq!(run.value(cx), "", "nothing of another server");
    run.click(cx, INPUT);
    run.type_text(cx, "two");
    run.press(cx, "enter");
    assert_eq!(run.sent(), ["one", "two"]);

    // The answers come the other way round.
    let closed = Error::ConsoleClosed("a".into());
    let console_closed =
        "서버가 더 이상 명령을 받지 않습니다. 끄기를 다시 누르고, 그래도 안 되면 강제로 끄세요.";
    run.backend.answer_send(LAB, Err(closed));
    cx.run_until_parked();
    assert_eq!(run.value(cx), "two");
    assert!(run.shows(cx, console_closed));
    let not_read = Error::CommandsWaiting("a".into());
    run.backend.answer_send(OAK, Err(not_read));
    cx.run_until_parked();
    assert_eq!(run.value(cx), "two");
    assert!(run.shows(cx, console_closed) && !run.shows(cx, NOT_READ));

    run.click(cx, "참나무 마을, 켜짐");
    assert_eq!(run.value(cx), "one");
    assert!(run.shows(cx, NOT_READ) && !run.shows(cx, console_closed));

    run.open_page(cx, Page::Performance);
    run.open_page(cx, Page::Overview);
    assert_eq!(run.value(cx), "one", "there again after another page");
    assert!(run.shows(cx, NOT_READ));

    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert_eq!(run.value(cx), "one", "there again in a new window");
    assert!(run.shows(cx, NOT_READ));

    // A refused command is not among those of before.
    run.click(cx, INPUT);
    run.press(cx, "end");
    run.type_text(cx, "!");
    assert!(!run.shows(cx, NOT_READ));
    run.press(cx, "enter");
    run.backend.answer_send(OAK, Ok(()));
    cx.run_until_parked();
    run.press(cx, "up");
    run.press(cx, "up");
    assert_eq!(run.value(cx), "one!");
}

#[gpui_kit::test]
fn an_answer_that_comes_while_elsewhere_is_taken(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.backend.hold_sends();
    run.click(cx, INPUT);
    run.type_text(cx, "one");
    run.press(cx, "enter");
    run.open_page(cx, Page::Performance);
    run.backend.answer_send(OAK, Ok(()));
    cx.run_until_parked();
    run.open_page(cx, Page::Overview);
    assert_eq!(run.value(cx), "");
    run.click(cx, INPUT);
    run.press(cx, "up");
    assert_eq!(run.value(cx), "one");
}

#[gpui_kit::test]
fn a_reason_goes_with_the_run_it_was_about(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.backend
        .fail_next_send(Error::CommandsWaiting("a".into()));
    run.click(cx, INPUT);
    run.type_text(cx, "a");
    run.press(cx, "enter");
    assert!(run.shows(cx, NOT_READ));
    run.set_state(cx, OAK, RunState::Stopped);
    assert!(!run.shows(cx, NOT_READ));
    assert_eq!(run.value(cx), "a");
}

#[gpui_kit::test]
fn no_old_address_can_be_copied(cx: &mut TestAppContext) {
    let run = mockup(cx);
    assert_eq!(run.copied(cx), "192.168.0.12:25565");

    // The run ends: the next one may listen elsewhere.
    run.backend.set_address(Ok("10.0.0.2:1".to_string()));
    run.backend.hold_address();
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(run.copied(cx), "-");
    run.backend.release_address();
    cx.run_until_parked();
    assert_eq!(run.copied(cx), "10.0.0.2:1");

    // The list is read again, and with it the settings.
    run.backend.set_address(Ok("10.0.0.3:1".to_string()));
    run.backend.hold_address();
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    assert_eq!(run.copied(cx), "-");
    run.backend.release_address();
    cx.run_until_parked();
    assert_eq!(run.copied(cx), "10.0.0.3:1");

    // Another page may have changed them.
    run.backend.set_address(Ok("10.0.0.4:1".to_string()));
    run.backend.hold_address();
    run.open_page(cx, Page::Performance);
    run.open_page(cx, Page::Overview);
    assert_eq!(run.copied(cx), "-");
    run.backend.release_address();
    cx.run_until_parked();
    assert_eq!(run.copied(cx), "10.0.0.4:1");
}

/// While the drive of a server hangs the list is read again and again, with no reason to
/// doubt the address of the one in front.
#[gpui_kit::test]
fn the_address_stays_while_the_list_is_read_by_itself(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.backend.break_server(LAB, BrokenWhy::Hangs);
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    let again = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
    };
    let old = "192.168.0.12:25565";
    assert_eq!(run.copied(cx), old);

    run.backend.set_address(Ok("10.0.0.2:1".to_string()));
    run.backend.hold_address();
    again(cx);
    assert_eq!(run.copied(cx), old);
    // One that is not answered yet is not asked for again beside it.
    let asked = run.backend.addresses_asked();
    again(cx);
    again(cx);
    assert_eq!(run.backend.addresses_asked(), asked);
    assert_eq!(run.copied(cx), old);
    run.backend.release_address();
    cx.run_until_parked();
    assert_eq!(run.copied(cx), "10.0.0.2:1");
    again(cx);
    assert!(run.backend.addresses_asked() > asked);
}

/// However often the page changes: what hangs is asked once more after it.
#[gpui_kit::test]
fn an_address_that_is_not_answered_is_not_asked_for_beside_it(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.backend.set_address(Ok("10.0.0.2:1".to_string()));
    run.backend.hold_address();
    run.set_state(cx, OAK, RunState::Stopped);
    let asked = run.backend.addresses_asked();
    run.backend.set_address(Ok("10.0.0.3:1".to_string()));
    for _ in 0..2 {
        run.open_page(cx, Page::Performance);
        run.open_page(cx, Page::Overview);
    }
    assert_eq!(run.backend.addresses_asked(), asked);
    assert_eq!(run.copied(cx), "-");
    // Another server does not wait for it.
    cx.update(|cx| run.model.update(cx, |model, cx| model.select(BUILD, cx)));
    cx.run_until_parked();
    assert_eq!(run.backend.addresses_asked(), asked + 1);
    cx.update(|cx| run.model.update(cx, |model, cx| model.select(OAK, cx)));
    cx.run_until_parked();
    assert_eq!(run.backend.addresses_asked(), asked + 1);

    run.backend.release_address();
    cx.run_until_parked();
    assert_eq!(run.backend.addresses_asked(), asked + 2);
    assert_eq!(run.copied(cx), "10.0.0.3:1");
}

#[gpui_kit::test]
fn news_of_the_address_of_another_server_leaves_the_one_that_is_shown(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let old = "192.168.0.12:25565";
    assert_eq!(run.copied(cx), old);
    run.backend.hold_address();
    let asked = run.backend.addresses_asked();
    let news = || News::Moved {
        home: [203, 0, 113, 7].into(),
        address: "203.0.113.7:25565".to_string(),
        astray: None,
        again: true,
    };
    run.backend.tell_address(BUILD, news());
    cx.run_until_parked();
    assert_eq!(run.copied(cx), old);
    assert_eq!(run.backend.addresses_asked(), asked);
    run.backend.tell_address(OAK, news());
    cx.run_until_parked();
    assert_eq!(run.copied(cx), "-");
    assert_eq!(run.backend.addresses_asked(), asked + 1);
}

/// What makes an address one of before does so also while the list is read by itself.
#[gpui_kit::test]
fn no_old_address_stays_while_the_list_is_read_by_itself(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.backend.break_server(LAB, BrokenWhy::Hangs);
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    let again = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
    };
    let answers = |cx: &mut TestAppContext, address: &str| {
        run.backend.release_address();
        cx.run_until_parked();
        assert_eq!(run.copied(cx), address);
    };

    // The settings were changed, and with them the port: the list is read for that, and
    // by itself before that is answered.
    run.backend.set_address(Ok("10.0.0.2:1".to_string()));
    run.backend.hold_address();
    run.backend.hold_list();
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    again(cx);
    run.backend.release_list();
    cx.run_until_parked();
    assert_eq!(run.copied(cx), "-");
    again(cx);
    assert_eq!(run.copied(cx), "-");
    answers(cx, "10.0.0.2:1");

    // The run ends.
    run.backend.set_address(Ok("10.0.0.3:1".to_string()));
    run.backend.hold_address();
    run.set_state(cx, OAK, RunState::Stopped);
    again(cx);
    assert_eq!(run.copied(cx), "-");
    answers(cx, "10.0.0.3:1");

    // Another server comes to the front, and then the first one is gone.
    run.backend.set_address(Ok("10.0.0.4:1".to_string()));
    run.backend.hold_address();
    cx.update(|cx| run.model.update(cx, |model, cx| model.select(BUILD, cx)));
    again(cx);
    assert_eq!(run.copied(cx), "-");
    answers(cx, "10.0.0.4:1");
    run.backend.hold_address();
    run.backend.forget_quietly(BUILD);
    run.backend.set_address(Ok("10.0.0.5:1".to_string()));
    again(cx);
    assert_eq!(run.copied(cx), "-");
    answers(cx, "10.0.0.5:1");
}

#[gpui_kit::test]
fn why_there_is_no_address_is_said(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for (why, said) in [
        (
            NoAddress::OnlyThisPc,
            "이 PC에서만 접속하도록 설정되어 있습니다",
        ),
        (
            NoAddress::NotThisPc,
            "서버 설정의 server-ip가 이 PC에 없는 주소입니다. 값을 비우면 접속할 수 있습니다",
        ),
        (
            NoAddress::Name,
            "서버 설정의 server-ip가 숫자로 된 주소가 아닙니다. 값을 비우면 접속할 수 있습니다",
        ),
        (
            NoAddress::OnlyThisLink,
            "서버 설정의 server-ip가 친구가 쓸 수 없는 주소입니다. 값을 비우면 접속할 수 있습니다",
        ),
    ] {
        run.backend.set_address(Err(why));
        run.open_page(cx, Page::Overview);
        assert_eq!(run.node(cx, "주소 복사")["description"], said);
        assert_eq!(run.copied(cx), "-");
    }
}

#[gpui_kit::test]
fn readings_of_a_run_go_when_it_ends_or_another_begins(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let overview = run.overview(cx, OAK);
    assert!(run.has(cx, "23%") && run.has(cx, "민들레"));

    // Another run, with the end of the last one missed.
    run.backend.begin_run(OAK);
    run.set_state(
        cx,
        OAK,
        RunState::Running {
            since: SystemTime::now(),
        },
    );
    assert!(!run.has(cx, "23%") && !run.has(cx, "민들레"));
    assert!(run.has(cx, "—"));
    // Nor is the curve of that run that of this one.
    assert!(run.has(cx, "CPU 최근 5분, 지금 —, 기록 없음"));
    let net = cx.read(|cx| run.model.read(cx).current().unwrap().overview.net);
    assert_eq!(net, NetState::Waiting);

    run.set_overview(cx, OAK, overview.clone());
    run.set_state(cx, OAK, RunState::Stopped);
    run.set_state(
        cx,
        OAK,
        RunState::Starting {
            since: SystemTime::now(),
        },
    );
    assert!(!run.has(cx, "23%"));

    // Ready is the same run.
    run.set_overview(cx, OAK, overview);
    run.set_state(cx, OAK, running());
    assert!(run.has(cx, "23%") && run.has(cx, "민들레"));
}

#[gpui_kit::test]
fn readings_from_before_another_server_was_chosen_are_not_shown(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.click(cx, "모드 실험실, 꺼짐");
    run.backend.hold_overview();
    run.click(cx, "참나무 마을, 켜짐");
    assert!(!run.has(cx, "23%") && !run.has(cx, "민들레"));
    assert!(run.has(cx, "CPU 최근 5분, 지금 —, 최고 92%"));
    run.backend.release_overview();
    cx.run_until_parked();
    assert!(run.has(cx, "23%") && run.has(cx, "민들레"));
}

#[gpui_kit::test]
fn a_missing_report_folder_is_named(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let report = PathBuf::from(r"C:\s\crash-reports\a.txt");
    run.set_state(cx, OAK, crashed(Some(report)));
    run.backend.fail_next_open(OpenError::Gone);
    run.click(cx, "보고서 폴더 열기");
    assert!(run.shows(cx, "오류 보고서 폴더를 찾을 수 없습니다."));
}

fn starting() -> RunState {
    RunState::Starting {
        since: SystemTime::now(),
    }
}

#[gpui_kit::test]
fn readings_of_a_run_that_ended_while_starting_are_not_shown(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let overview = run.overview(cx, OAK);
    run.set_state(cx, OAK, RunState::Stopped);
    run.set_state(cx, OAK, starting());
    run.set_overview(cx, OAK, overview);
    assert!(run.has(cx, "23%"));

    // It ends, and the next one is ready before the page looks.
    run.backend.begin_run(OAK);
    run.set_state(cx, OAK, running());
    assert!(!run.has(cx, "23%") && !run.has(cx, "민들레"));
}

#[gpui_kit::test]
fn readings_that_come_before_the_state_of_their_run_wait_for_it(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let overview = run.overview(cx, OAK);
    // An update from the old run is waiting when readings from the new run arrive.
    run.backend.set_state(OAK, running());
    run.backend.begin_run(OAK);
    run.set_overview(cx, OAK, overview);
    assert!(
        !run.has(cx, "23%") && !run.has(cx, "민들레"),
        "of another run"
    );
    run.set_state(cx, OAK, running());
    assert!(run.has(cx, "23%") && run.has(cx, "민들레"));
}

#[gpui_kit::test]
fn nothing_of_an_earlier_run_is_shown_for_a_newer_one(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let has_curve = |cx: &mut TestAppContext| {
        let overview = run.overview(cx, OAK);
        let values = !overview.history.is_empty();
        assert_eq!(values, !overview.marks.is_empty());
        values
    };
    // After a stop the last curve stays.
    run.set_state(cx, OAK, RunState::Stopped);
    assert!(has_curve(cx));

    // It is started while the page shows another server, and the readings of
    // the new run do not come at once.
    run.click(cx, "모드 실험실, 꺼짐");
    run.backend.hold_overview();
    run.set_state(cx, OAK, running());
    assert!(!has_curve(cx), "from the first frame on");
    run.click(cx, "참나무 마을, 켜짐");
    assert!(!has_curve(cx));
    // It does not come back when that run ends.
    run.set_state(cx, OAK, RunState::Stopped);
    assert!(!has_curve(cx));
}

#[gpui_kit::test]
fn a_run_that_came_and_went_unseen_leaves_no_old_curve(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.set_state(cx, OAK, RunState::Stopped);
    run.click(cx, "모드 실험실, 꺼짐");
    // Both changes are taken in one, so the server is never seen to run.
    run.backend.set_state(OAK, running());
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    let overview = run.overview(cx, OAK);
    assert!(overview.history.is_empty());
    assert_eq!(overview.marks, []);
}

#[gpui_kit::test]
fn a_new_state_waits_for_readings_from_its_own_run(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let overview = run.overview(cx, OAK);
    run.backend.begin_run(OAK);
    run.set_state(cx, OAK, running());
    assert!(!run.has(cx, "23%") && !run.has(cx, "민들레"));
    assert!(run.has(cx, "CPU 최근 5분, 지금 —, 기록 없음"));

    // What the backend then tells of the new run.
    let overview = Overview {
        history_run: 2,
        ..overview
    };
    run.set_overview(cx, OAK, overview);
    assert!(run.has(cx, "23%") && run.has(cx, "민들레"));
}

#[gpui_kit::test]
fn a_command_goes_to_the_run_it_was_typed_for(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.click(cx, INPUT);
    run.type_text(cx, "one");
    // The server has restarted, and the page does not know yet.
    run.backend.begin_run(OAK);
    run.press(cx, "enter");
    assert!(!run.shows(cx, "> one"), "it did not reach the new run");
    assert_eq!(run.value(cx), "one");
    assert!(!run.shows(cx, NOT_RUNNING), "no word of an earlier run");

    run.set_state(cx, OAK, running());
    run.press(cx, "enter");
    assert_eq!(run.value(cx), "");
    assert!(run.shows(cx, "> one"));
}

#[gpui_kit::test]
fn a_not_running_refusal_gives_back_the_text_before_the_exit_state_arrives(
    cx: &mut TestAppContext,
) {
    let run = mockup(cx);
    run.backend.hold_sends();
    run.click(cx, INPUT);
    run.type_text(cx, "one");
    run.press(cx, "enter");

    // The backend knows the process has exited before the watch reports it.
    run.backend
        .answer_send(OAK, Err(Error::NotRunning("a".into())));
    cx.run_until_parked();
    assert_eq!(run.value(cx), "one");
    assert!(!run.shows(cx, NOT_RUNNING));
    assert!(!run.shows(cx, NOT_READ));
}

#[gpui_kit::test]
fn a_refusal_about_an_earlier_run_only_gives_the_field_back(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.backend.hold_sends();
    run.click(cx, INPUT);
    run.type_text(cx, "one");
    let not_read = || Error::CommandsWaiting("a".into());

    // Refused after the run ended.
    run.press(cx, "enter");
    run.set_state(cx, OAK, RunState::Stopped);
    run.backend.answer_send(OAK, Err(not_read()));
    cx.run_until_parked();
    assert!(!run.shows(cx, NOT_READ));
    assert_eq!(run.value(cx), "one");
    run.set_state(cx, OAK, running());
    assert!(!run.shows(cx, NOT_READ));

    // Refused after a restart whose state the page has not applied yet.
    run.click(cx, INPUT);
    run.press(cx, "enter");
    run.backend.begin_run(OAK);
    run.backend.set_state(OAK, running());
    run.backend.answer_send(OAK, Err(not_read()));
    cx.run_until_parked();
    assert!(!run.shows(cx, NOT_READ));

    // Accepted by the run before: it was sent, whatever became of the run.
    run.press(cx, "enter");
    run.backend.begin_run(OAK);
    run.set_state(cx, OAK, running());
    run.backend.answer_send(OAK, Ok(()));
    cx.run_until_parked();
    assert_eq!(run.value(cx), "");
    run.press(cx, "up");
    assert_eq!(run.value(cx), "one");
}

#[gpui_kit::test]
fn a_stop_typed_by_hand_is_not_left_for_the_next_run(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.backend.hold_sends();
    run.click(cx, INPUT);
    run.type_text(cx, "stop");
    run.press(cx, "enter");
    // The server has ended before the answer is there.
    run.set_state(cx, OAK, RunState::Stopped);
    run.backend.answer_send(OAK, Ok(()));
    cx.run_until_parked();
    assert_eq!(run.value(cx), "");

    run.set_state(cx, OAK, running());
    run.click(cx, INPUT);
    run.press(cx, "enter");
    assert_eq!(run.sent(), ["stop"], "Enter sends nothing to the next run");
    run.press(cx, "up");
    assert_eq!(run.value(cx), "stop");
}

#[gpui_kit::test]
fn an_answer_about_an_earlier_run_counts_for_its_server_from_elsewhere(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.set_state(cx, LAB, running());
    run.backend.hold_sends();
    for (answer, left) in [
        (Ok(()), ""),
        (Err(Error::CommandsWaiting("a".into())), "one"),
    ] {
        run.click(cx, INPUT);
        run.type_text(cx, "one");
        run.press(cx, "enter");
        run.click(cx, "모드 실험실, 켜짐");
        run.backend.begin_run(OAK);
        run.set_state(cx, OAK, running());
        run.backend.answer_send(OAK, answer);
        cx.run_until_parked();
        assert_eq!(run.value(cx), "", "nothing of another server");
        run.click(cx, "참나무 마을, 켜짐");
        assert_eq!(run.value(cx), left);
        assert!(!run.shows(cx, NOT_READ));
    }
}

#[gpui_kit::test]
fn an_address_from_before_the_window_closed_cannot_be_copied(cx: &mut TestAppContext) {
    let run = mockup(cx);
    assert_eq!(run.copied(cx), "192.168.0.12:25565");
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert!(run.window(cx).is_none());

    // What changed meanwhile is told late, after the list.
    run.backend.set_address(Ok("10.0.0.2:1".to_string()));
    run.backend.hold_list();
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert_eq!(run.copied(cx), "-");
    run.backend.release_list();
    cx.run_until_parked();
    assert_eq!(run.copied(cx), "10.0.0.2:1");
}

// What the check of the screens found

/// The names of the lines that are seen whole in the console.
fn seen_in_console(run: &Run, cx: &mut TestAppContext) -> Vec<String> {
    run.step(cx, |window, _| {
        let console = window.find("console").bounds();
        window
            .find_all_by_role(Role::Label)
            .iter()
            .filter(|line| {
                let at = line.bounds();
                at.left() >= console.left()
                    && at.right() <= console.right()
                    && at.top() >= console.top()
                    && at.bottom() <= console.bottom()
            })
            .filter_map(|line| line.label().map(str::to_string))
            .collect()
    })
}

fn resize(run: &Run, cx: &mut TestAppContext, width: f32, height: f32) {
    let window = run.open(cx);
    cx.simulate_window_resize(window, size(px(width), px(height)));
    cx.run_until_parked();
}

fn has_curve(run: &Run, cx: &mut TestAppContext) -> bool {
    run.step(cx, |window, _| window.try_find("usage-oak").is_some())
}

#[gpui_kit::test]
fn a_crash_in_a_low_window_leaves_the_console_its_room(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::crashed_mockup());
    resize(&run, cx, 940., 600.);
    assert!(run.shows(cx, "서버가 갑자기 꺼졌습니다"));
    assert!(!has_curve(&run, cx), "the curve is on the performance page");
    let seen = seen_in_console(&run, cx);
    assert!(seen.len() >= 6, "{seen:?}");
    assert!(
        seen.iter().any(|line| line.contains("OutOfMemoryError")),
        "{seen:?}"
    );

    // With height for both, or with no notice, the curve is there.
    resize(&run, cx, 1100., 720.);
    assert!(has_curve(&run, cx));
    resize(&run, cx, 940., 680.);
    assert!(has_curve(&run, cx), "680 is not lower than 680");
    resize(&run, cx, 940., 600.);
    run.set_state(cx, OAK, RunState::Stopped);
    assert!(has_curve(&run, cx));
}

#[gpui_kit::test]
fn a_server_that_is_off_is_said_to_be_off(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let readout = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            window.find("readout").label().map(str::to_string)
        })
    };
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(readout(cx).as_deref(), Some("꺼짐"));
    assert!(run.has(cx, "CPU 최근 5분, 지금 꺼짐, 최고 92%"));
    run.click(cx, "메모리");
    assert_eq!(readout(cx).as_deref(), Some("꺼짐"));
    run.set_state(cx, OAK, crashed(None));
    assert_eq!(readout(cx).as_deref(), Some("꺼짐"));
}

#[gpui_kit::test]
fn the_demo_of_a_stopped_server_with_settings_ends_its_history(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::stopped_settings_mockup());
    let overview = run.overview(cx, OAK);
    assert_eq!(overview.usage, None);
    assert_eq!(overview.players.online, 0);
    let last = overview.history.last().unwrap();
    assert_eq!(overview.history_now - last.at, Duration::from_secs(70));
}

#[gpui_kit::test]
fn the_choice_of_the_curve_has_a_name(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let names = run.step(cx, |window, _| {
        window
            .find_all_by_role(Role::RadioGroup)
            .iter()
            .filter_map(|group| group.label().map(str::to_string))
            .collect::<Vec<_>>()
    });
    assert_eq!(names, ["그래프"]);
}

#[gpui_kit::test]
fn a_crash_in_a_low_window_does_not_move_the_console_up_and_back(cx: &mut TestAppContext) {
    let run = mockup(cx);
    resize(&run, cx, 940., 600.);
    cx.update(|cx| cx.set_reduce_motion(false));
    let top =
        |cx: &mut TestAppContext| run.step(cx, |window, _| window.find("console").bounds().top());
    let curve = top(cx);
    let crashed = RunState::Crashed {
        code: Some(1),
        report: None,
    };
    run.set_state(cx, OAK, crashed);
    let notice = top(cx);
    run.advance(cx, 300);
    assert_eq!(top(cx), notice);
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(top(cx), curve);
    run.advance(cx, 300);
    assert_eq!(top(cx), curve);
}

#[gpui_kit::test]
fn the_page_of_another_server_comes_once_and_its_bar_is_its_own(cx: &mut TestAppContext) {
    let run = mockup(cx);
    cx.update(|cx| cx.set_reduce_motion(false));
    let fills = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            let bars = window.find_all_by_role(Role::ProgressIndicator);
            let bars = bars.iter().map(|bar| bar.bounds());
            let bar = bars.reduce(|a, b| if a.size.width > b.size.width { a } else { b });
            let bar = bar.expect("the bar of the players");
            let scale = window.scale_factor();
            let quads = window.painted_quads();
            let inside = quads.iter().filter(|quad| {
                let at = quad.bounds.map(|side| px(side.0 / scale));
                at.left() == bar.left() && at.top() == bar.top() && at.size.width < bar.size.width
            });
            inside.count()
        })
    };
    run.advance(cx, 300);
    assert!(fills(cx) > 0, "four of twenty");
    cx.update(|cx| {
        run.model.update(cx, |model, cx| {
            let other = model.servers()[1].id.clone();
            model.select(&other, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(fills(cx), 0, "nothing of the server before");

    for page in [Page::Users, Page::Settings, Page::Backup, Page::Content] {
        run.open_page(cx, page);
        run.advance(cx, 300);
        let to = |cx: &mut TestAppContext, at: usize| {
            cx.update(|cx| {
                run.model.update(cx, |model, cx| {
                    let id = model.servers()[at].id.clone();
                    model.select(&id, cx);
                });
            });
            cx.run_until_parked();
        };
        // The lowest and the highest that anything of it is drawn.
        let tops = |cx: &mut TestAppContext| {
            run.step(cx, |window, _| {
                let labels = window.find_all_by_role(Role::Label);
                let tops: Vec<f32> = labels
                    .iter()
                    .map(|at| f32::from(at.bounds().top()))
                    .collect();
                tops
            })
        };
        to(cx, 0);
        run.advance(cx, 300);
        to(cx, 1);
        let begin = tops(cx);
        run.advance(cx, 300);
        let end = tops(cx);
        assert_eq!(begin.len(), end.len(), "{page:?}");
        for (begin, end) in begin.iter().zip(&end) {
            assert!((begin - end).abs() <= 8.1, "{page:?}: {begin} to {end}");
        }
    }
}

/// The backend is told which server is seen, which it reads at the chosen pace: none
/// while no one can see it.
#[gpui_kit::test]
fn only_what_is_in_sight_is_seen(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let seen = || run.backend.seen();
    assert_eq!(seen().as_deref(), Some(OAK));
    let show = |cx: &mut TestAppContext, visibility| {
        let window = run.open(cx);
        cx.simulate_window_visibility_change(window, visibility);
        cx.run_until_parked();
    };
    show(cx, WindowVisibility::Hidden);
    assert_eq!(seen(), None, "minimized");
    show(cx, WindowVisibility::Visible);
    assert_eq!(seen().as_deref(), Some(OAK));

    run.click(cx, "모드 실험실, 꺼짐");
    assert_eq!(seen().as_deref(), Some("lab"));
    run.click(cx, "참나무 마을, 켜짐");
    // Pages of no server, one of which shows a little of all.
    for page in [Page::Home, Page::AppSettings] {
        run.model.update(cx, |model, cx| model.open(page, cx));
        cx.run_until_parked();
        assert_eq!(seen(), None, "{page:?}");
    }
    run.model
        .update(cx, |model, cx| model.open(Page::Performance, cx));
    cx.run_until_parked();
    assert_eq!(seen().as_deref(), Some(OAK));

    // Closed to the notification area, and opened again.
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(seen(), None, "in the notification area");
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert_eq!(seen().as_deref(), Some(OAK));
}

#[gpui_kit::test]
fn a_player_who_joins_fades_in(cx: &mut TestAppContext) {
    let run = mockup(cx);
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
    assert!(!asks_for_frames(cx), "who is there stands");
    // Another in the place of one, so that the count stays.
    let mut overview = run.overview(cx, OAK);
    *overview.players.names.last_mut().unwrap() = "Newcomer".to_string();
    run.set_overview(cx, OAK, overview);
    assert!(asks_for_frames(cx));
    cx.executor().advance_clock(mcsm_ui::tokens::motion::MOVE);
    assert!(!asks_for_frames(cx));
}

// What a console costs while nobody reads it

fn show_window(run: &Run, cx: &mut TestAppContext, visibility: WindowVisibility) {
    let window = run.open(cx);
    cx.simulate_window_visibility_change(window, visibility);
    cx.run_until_parked();
}

/// How many lines the model holds of a server.
fn held(run: &Run, cx: &mut TestAppContext, id: &str) -> usize {
    cx.read(|cx| {
        let model = run.model.read(cx);
        let item = model.servers().iter().find(|item| item.id == id).unwrap();
        item.view().unwrap().console.len()
    })
}

#[gpui_kit::test]
fn only_the_console_that_is_seen_is_followed(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let listeners = |id| run.backend.console_listeners(id);
    for n in 1..=30 {
        run.backend.push_line(LAB, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    assert_eq!((listeners(OAK), listeners(LAB)), (1, 0));
    assert_eq!(
        held(&run, cx, LAB),
        0,
        "no second copy of what nobody reads"
    );

    run.click(cx, "모드 실험실, 꺼짐");
    assert_eq!((listeners(OAK), listeners(LAB)), (0, 1));
    assert_eq!((held(&run, cx, OAK), held(&run, cx, LAB)), (0, 30));
    assert!(run.shows(cx, "줄 30."), "there when the page is");

    for page in [Page::Files, Page::Performance, Page::Home] {
        run.open_page(cx, page);
        assert_eq!((listeners(OAK), listeners(LAB)), (0, 0), "{page:?}");
        assert_eq!(held(&run, cx, LAB), 0, "{page:?}");
    }
    run.open_page(cx, Page::Overview);
    assert_eq!(listeners(LAB), 1);

    show_window(&run, cx, WindowVisibility::Hidden);
    assert_eq!(listeners(LAB), 0, "minimized");
    run.backend.push_line(LAB, Level::Info, "줄 31.");
    show_window(&run, cx, WindowVisibility::Visible);
    assert_eq!(listeners(LAB), 1);
    assert!(run.shows(cx, "줄 31."), "what came meanwhile is there");

    // Closed to the notification area, and opened again.
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(listeners(LAB), 0, "in the notification area");
    assert_eq!(held(&run, cx, LAB), 0);
    run.backend.push_line(LAB, Level::Info, "줄 32.");
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert_eq!(listeners(LAB), 1);
    assert!(run.shows(cx, "줄 32."));
}

#[gpui_kit::test]
fn a_console_is_read_once_when_it_is_opened(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let reads = |id: &str| {
        let calls = run.backend.console_calls();
        calls.iter().filter(|of| *of == id).count()
    };
    assert_eq!((reads(OAK), reads(LAB)), (1, 0));
    for n in 1..=40 {
        run.line(cx, OAK, Level::Info, &format!("줄 {n}."));
    }
    assert_eq!(reads(OAK), 1, "the lines that come are not read again");
    run.click(cx, "모드 실험실, 꺼짐");
    run.click(cx, "참나무 마을, 켜짐");
    assert_eq!((reads(OAK), reads(LAB)), (2, 1));
}

/// A server that prints a thousand lines a second has the window drawn a
/// handful of times in it, and every line is there.
#[gpui_kit::test]
fn a_flood_of_lines_is_taken_in_batches(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let told = Rc::new(Cell::new(0));
    let count = told.clone();
    let watch = cx.update(|cx| cx.observe(&run.model, move |_, _| count.set(count.get() + 1)));
    for step in 0..100 {
        for n in 1..=10 {
            let text = format!("줄 {}.", step * 10 + n);
            run.backend.push_line(OAK, Level::Info, &text);
        }
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
    }
    run.advance(cx, 200);
    drop(watch);
    assert!(told.get() <= 12, "told {} times", told.get());
    assert!(run.shows(cx, "줄 1000."));
    let before = held(&run, cx, OAK);
    run.line(cx, OAK, Level::Info, "줄 1001.");
    assert_eq!(
        held(&run, cx, OAK),
        before + 1,
        "no line is lost or there twice"
    );
}

#[gpui_kit::test]
fn a_line_alone_is_shown_at_once(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.advance(cx, 1000);
    run.backend.push_line(OAK, Level::Info, "줄 하나.");
    cx.run_until_parked();
    assert!(run.shows(cx, "줄 하나."), "without waiting");
    // The next comes with whatever else the pace gathers.
    run.backend.push_line(OAK, Level::Info, "줄 둘.");
    run.advance(cx, 100);
    assert!(run.shows(cx, "줄 둘."), "within a tenth of a second");
}

/// Whoever reads further up finds their place again after another page, as long
/// as their line is still there.
#[gpui_kit::test]
fn the_place_in_the_console_stays_over_another_page(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for n in 1..=200 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    run.scroll_console(cx, 400.);
    let before = lines(&run, cx);
    let first = before.first().unwrap().clone();
    let top = run.step(cx, |window, _| window.find_by_label(&first).bounds());

    run.open_page(cx, Page::Files);
    for n in 201..=260 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    run.open_page(cx, Page::Overview);
    let now = run.step(cx, |window, _| window.find_by_label(&first).bounds());
    assert_eq!(now, top, "the place stays");
    assert!(!run.shows(cx, "줄 260."));

    show_window(&run, cx, WindowVisibility::Hidden);
    run.backend.push_line(OAK, Level::Info, "줄 261.");
    show_window(&run, cx, WindowVisibility::Visible);
    let now = run.step(cx, |window, _| window.find_by_label(&first).bounds());
    assert_eq!(now, top, "also after the window was small");

    // Down to the end, and it follows again.
    for _ in 0..10 {
        run.scroll_console(cx, -400.);
    }
    assert!(run.shows(cx, "줄 261."));
}

/// One who follows the newest lines still does after another page.
#[gpui_kit::test]
fn the_newest_lines_are_followed_again_after_another_page(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for n in 1..=200 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    assert!(run.shows(cx, "줄 200."));
    run.open_page(cx, Page::Files);
    for n in 201..=260 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    run.open_page(cx, Page::Overview);
    assert!(run.shows(cx, "줄 260."));
    run.line(cx, OAK, Level::Info, "줄 261.");
    assert!(run.shows(cx, "줄 261."));
}

// What the readings cost while nobody reads them

/// Counts how often the model tells its pages of something, until dropped.
fn count_told(run: &Run, cx: &mut TestAppContext) -> (Rc<Cell<usize>>, gpui_kit::Subscription) {
    let told = Rc::new(Cell::new(0));
    let count = told.clone();
    let watch = cx.update(|cx| cx.observe(&run.model, move |_, _| count.set(count.get() + 1)));
    (told, watch)
}

/// Readings like those the page has, with this much of the processor in use.
fn with_cpu(run: &Run, cx: &mut TestAppContext, cpu: f32) -> Overview {
    let mut overview = run.overview(cx, OAK);
    let mut usage = overview.usage.unwrap_or_default();
    usage.cpu = cpu;
    overview.usage = Some(usage);
    overview
}

#[gpui_kit::test]
fn a_minimized_window_takes_no_readings_and_has_them_when_it_is_back(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let asked = run.backend.overview_calls().len();
    show_window(&run, cx, WindowVisibility::Hidden);
    let (told, watch) = count_told(&run, cx);
    for cpu in [11., 22., 33.] {
        let overview = with_cpu(&run, cx, cpu);
        run.set_overview(cx, OAK, overview);
    }
    assert_eq!(told.get(), 0, "nobody is told of what nobody sees");
    drop(watch);

    // Nothing is asked for on the way back: what there is now is there at once.
    run.backend.hold_overview();
    let window = run.open(cx);
    cx.simulate_window_visibility_change(window, WindowVisibility::Visible);
    cx.run_until_parked();
    assert_eq!(
        run.overview(cx, OAK).usage.map(|usage| usage.cpu),
        Some(33.)
    );
    assert!(run.shows(cx, "33%"));
    assert_eq!(run.backend.overview_calls().len(), asked);
    run.backend.release_overview();

    // And from then on as before.
    let overview = with_cpu(&run, cx, 44.);
    run.set_overview(cx, OAK, overview);
    assert!(run.shows(cx, "44%"));
}

#[gpui_kit::test]
fn a_page_that_shows_no_readings_takes_none(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let asked = run.backend.overview_calls().len();
    for page in [Page::Files, Page::Content, Page::Backup, Page::Schedule] {
        run.open_page(cx, page);
        let (told, watch) = count_told(&run, cx);
        let before = run.overview(cx, OAK);
        let overview = with_cpu(&run, cx, 55.);
        run.set_overview(cx, OAK, overview);
        assert_eq!(told.get(), 0, "{page:?}");
        assert_eq!(run.overview(cx, OAK), before, "{page:?}: not even taken");
        drop(watch);
        let overview = with_cpu(&run, cx, 12.);
        run.backend.set_overview(OAK, overview);
    }
    let overview = with_cpu(&run, cx, 66.);
    run.set_overview(cx, OAK, overview);
    run.backend.hold_overview();
    run.open_page(cx, Page::Overview);
    assert!(run.shows(cx, "66%"), "there with the page");
    assert_eq!(run.backend.overview_calls().len(), asked);
    run.backend.release_overview();
}

/// A server that is off is kept too: what the backend has of it by then is there
/// when the window is, before anything is asked for.
#[gpui_kit::test]
fn a_minimized_window_has_the_readings_of_a_server_that_is_off_when_it_is_back(
    cx: &mut TestAppContext,
) {
    let run = mockup(cx);
    run.click(cx, "모드 실험실, 꺼짐");
    run.open_page(cx, Page::Performance);
    let asked = run.backend.overview_calls().len();
    show_window(&run, cx, WindowVisibility::Hidden);
    let mut overview = run.backend.overview_now(LAB);
    overview.history_now += Duration::from_secs(600);
    let now = overview.history_now;
    run.backend.set_overview(LAB, overview);
    cx.run_until_parked();

    run.backend.hold_overview();
    show_window(&run, cx, WindowVisibility::Visible);
    let shown = cx.read(|cx| {
        let model = run.model.read(cx);
        model.current().unwrap().overview.history_now
    });
    assert_eq!(shown, now);
    assert_eq!(run.backend.overview_calls().len(), asked);
    run.backend.release_overview();
}

/// A window that comes back from the notification area opens at once. What is
/// not known of the server by then is shown as not known, and never as what it
/// was when the window closed.
#[gpui_kit::test]
fn a_window_from_the_notification_area_shows_no_old_readings(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let overview = with_cpu(&run, cx, 23.);
    run.set_overview(cx, OAK, overview);
    assert!(run.shows(cx, "23%"));
    let players = run.overview(cx, OAK).players;
    assert!(players.online > 0);
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();

    let overview = with_cpu(&run, cx, 77.);
    run.backend.set_overview(OAK, overview);
    run.backend.hold_overview();
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert!(run.window(cx).is_some(), "it waits for nothing");
    let shown = run.overview(cx, OAK);
    assert_eq!((shown.usage, shown.players), (None, Default::default()));
    assert!(!run.shows(cx, "23%"));
    assert!(run.has(cx, "—"), "{:?}", run.names(cx));

    run.backend.release_overview();
    cx.run_until_parked();
    assert!(run.shows(cx, "77%"));
    assert_eq!(run.overview(cx, OAK).players, players);
}

// Lines that are all gone by the return

/// Leaves the page after 200 lines and comes back when none of them is kept
/// any more: the oldest one that is says "줄 393.".
fn back_to_other_lines(run: &Run, cx: &mut TestAppContext) {
    run.open_page(cx, Page::Files);
    for n in 201..=600 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    // The mockup has seven lines of its own before these.
    run.backend.forget_lines_before(OAK, 400);
    run.open_page(cx, Page::Overview);
}

#[gpui_kit::test]
fn a_reader_whose_lines_are_all_gone_stands_at_the_oldest_one(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for n in 1..=200 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    run.scroll_console(cx, 400.);
    assert!(!run.shows(cx, "줄 200."));
    back_to_other_lines(&run, cx);
    let shown = lines(&run, cx);
    let numbers: Vec<u32> = shown
        .iter()
        .filter_map(|line| {
            line.rsplit("줄 ")
                .next()?
                .trim_end_matches('.')
                .parse()
                .ok()
        })
        .collect();
    assert_eq!(
        numbers.first(),
        Some(&393),
        "the oldest line there is: {shown:?}"
    );
    assert!(!run.shows(cx, "줄 600."));
    // Down to the end, and it follows again.
    for _ in 0..40 {
        run.scroll_console(cx, -4000.);
    }
    assert!(run.shows(cx, "줄 600."));
    run.line(cx, OAK, Level::Info, "줄 601.");
    assert!(run.shows(cx, "줄 601."));
}

#[gpui_kit::test]
fn who_followed_the_newest_lines_goes_on_when_all_are_others(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for n in 1..=200 {
        run.backend.push_line(OAK, Level::Info, &format!("줄 {n}."));
    }
    cx.run_until_parked();
    assert!(run.shows(cx, "줄 200."));
    back_to_other_lines(&run, cx);
    assert!(run.shows(cx, "줄 600."));
    run.line(cx, OAK, Level::Info, "줄 601.");
    assert!(run.shows(cx, "줄 601."));
}
