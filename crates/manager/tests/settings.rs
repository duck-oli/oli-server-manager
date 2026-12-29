//! The settings page, removing a server and the app settings, against a backend
//! that keeps everything in memory. Nothing here touches the disk, the network
//! or a server.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, InputEvent as _, Modifiers, PathPromptOptions,
    Pixels, Point, Role, TestAppContext, VisualTestContext, Window, WindowVisibility, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    config::{Change, Document, Format, ParseError, Value, schema},
    content::worlds::World,
    install::Step,
    jobs::{JobState, JobView},
    model::{JavaChoice, JavaVendor, ServerKind},
    run::RunState,
    store::{CloseBehavior, Pace},
};
use mcsm_manager::{
    AppModel, Backend as _, BrokenWhy, Desktop, Notification, Page, ParentFolder, Place,
    demo::{Call, ConfigCall, DemoBackend},
    open_main_window,
};
use mcsm_ui::tokens::size as sizes;
use serde_json::Value as Json;

mod common;

const OAK: &str = "oak";
const BUILD: &str = "build";
const PROPERTIES: &str = "server.properties";
const GLOBAL: &str = "config/paper-global.yml";
const WORLD: &str = "config/paper-world-defaults.yml";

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

/// The settings of the mockup's first server, turned off.
fn settings(cx: &mut TestAppContext) -> Run {
    let run = launch(cx, stopped_demo());
    run.click(cx, "설정");
    run
}

/// The first server of the settings mockup, turned off.
fn stopped_demo() -> DemoBackend {
    let demo = DemoBackend::settings_mockup();
    demo.set_state(OAK, RunState::Stopped);
    demo
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    launch_with(cx, Rc::new(backend))
}

/// Starts the app on a backend that another run may have used before. The
/// window is tall, so that the lines that are clicked are among those drawn.
fn launch_with(cx: &mut TestAppContext, backend: Rc<DemoBackend>) -> Run {
    let run = launch_in(cx, backend);
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1100.), px(1600.)));
    cx.run_until_parked();
    run
}

/// The same in a window of the app's own size.
fn launch_in(cx: &mut TestAppContext, backend: Rc<DemoBackend>) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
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

    /// Presses the answer of a dialog, whatever else is called like it.
    fn answer(&self, cx: &mut TestAppContext, label: &str) {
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

    fn type_text(&self, cx: &mut TestAppContext, text: &str) {
        self.step(cx, |window, cx| window.input(text, cx));
    }

    /// Replaces what a field holds.
    fn fill(&self, cx: &mut TestAppContext, name: &str, text: &str) {
        self.click(cx, name);
        self.press(cx, "ctrl-a");
        if text.is_empty() {
            self.press(cx, "backspace");
        } else {
            self.type_text(cx, text);
        }
    }

    fn set_state(&self, cx: &mut TestAppContext, id: &str, state: RunState) {
        self.backend.set_state(id, state);
        cx.run_until_parked();
    }

    fn select(&self, cx: &mut TestAppContext, id: &str) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.select(id, cx)));
        cx.run_until_parked();
    }

    /// Chooses another server without the question, as happens when the one on
    /// the screen goes from the list.
    fn switch(&self, cx: &mut TestAppContext, id: &str) {
        cx.update(|cx| {
            self.model.update(cx, |model, cx| {
                model.set_edited(false);
                model.select(id, cx);
            });
        });
        cx.run_until_parked();
    }

    fn selected_server(&self, cx: &mut TestAppContext) -> String {
        cx.read(|cx| self.model.read(cx).selected().unwrap().id.clone())
    }

    /// Answers the question for a path that is open.
    fn pick(&self, cx: &mut TestAppContext, path: &str) {
        let path = PathBuf::from(path);
        cx.simulate_path_prompt_response(move |_: &PathPromptOptions| Some(vec![path.clone()]));
        cx.run_until_parked();
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.model.read(cx).page())
    }

    fn servers(&self, cx: &mut TestAppContext) -> Vec<String> {
        cx.read(|cx| {
            let model = self.model.read(cx);
            model.servers().iter().map(|item| item.id.clone()).collect()
        })
    }

    fn tree(&self, cx: &mut TestAppContext) -> Json {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
        })
    }

    fn names(&self, cx: &mut TestAppContext) -> Vec<String> {
        let mut names = Vec::new();
        collect(&self.tree(cx), &mut names);
        names
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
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
                .try_find_by_label(name)
                .is_some_and(|found| found.focused() == Some(true))
        })
    }

    /// The page of the menu, whatever else is called like it.
    fn click_menu(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .find_all_by_label(name)
                .into_iter()
                .find(|found| found.role() != Some(Role::Tab))
                .unwrap_or_else(|| panic!("no page is called {name}"));
            let bounds = found.bounds();
            click_at(window, bounds.center(), cx);
        });
    }

    fn selected(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).selected() == Some(true)
        })
    }

    fn checked(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).checked() == Some(true)
        })
    }

    fn description(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            let found = window.find_by_label(name);
            found.description().unwrap_or_default().to_string()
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

    /// The names of the list at the left, from the top.
    fn tabs(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.step(cx, |window, _| {
            window
                .find_all_by_role(Role::Tab)
                .iter()
                .filter_map(|tab| tab.label().map(str::to_string))
                .collect()
        })
    }

    fn calls(&self) -> Vec<Call> {
        self.backend.calls()
    }

    fn saves(&self, id: &str) -> Vec<(String, Vec<Change>)> {
        self.backend
            .config_calls(id)
            .into_iter()
            .filter_map(|call| match call {
                ConfigCall::Save(path, changes) => Some((path, changes)),
                _ => None,
            })
            .collect()
    }

    fn raw_saves(&self, id: &str) -> Vec<(String, String)> {
        self.backend
            .config_calls(id)
            .into_iter()
            .filter_map(|call| match call {
                ConfigCall::SaveRaw(path, edited) => Some((path, edited)),
                _ => None,
            })
            .collect()
    }

    fn text_of(&self, id: &str, path: &str) -> String {
        self.backend.file_text(id, path).expect("a text file")
    }

    fn close_window(&self, cx: &mut TestAppContext) {
        let window = self.open(cx);
        cx.update_window(window, |_, window, cx| {
            self.model
                .update(cx, |model, cx| model.close_requested(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }
}

fn click_at(window: &mut Window, position: Point<Pixels>, cx: &mut App) {
    use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent};
    let down = MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    };
    window.dispatch_event(down.to_platform_input(), cx);
    window.render_frame(cx);
    let up = MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
    };
    window.dispatch_event(up.to_platform_input(), cx);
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

fn running() -> RunState {
    RunState::Running {
        since: SystemTime::now() - Duration::from_secs(60),
    }
}

fn path(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

const COUNT_NONE: &str = "바꾼 항목이 없습니다";

/// The sections of the game settings that the tests go to by name.
const COMMON: &str = "자주 쓰는 것";
const START: &str = "서버 실행";
const MORE: &str = "고급";

fn count(n: usize) -> String {
    format!("바꾼 항목 {n}개, 저장한 뒤 다시 시작하면 적용됩니다")
}

// What the brief names

#[gpui_kit::test]
fn one_item_per_file(cx: &mut TestAppContext) {
    let run = settings(cx);
    assert_eq!(run.tabs(cx)[7..], ["Paper 전체", "Paper 월드", "명령어"]);
    // The name of the file under the mouse, which is also read aloud.
    let file = run.step(cx, |window, _| {
        window
            .find_by_label("Paper 전체")
            .description()
            .map(str::to_string)
    });
    assert_eq!(file.as_deref(), Some(GLOBAL));

    // Vanilla has its own settings only.
    let backend = DemoBackend::settings_mockup();
    backend.put_file(BUILD, PROPERTIES, "motd=a\n");
    let run = launch(cx, backend);
    cx.update(|cx| run.model.update(cx, |model, cx| model.select(BUILD, cx)));
    cx.run_until_parked();
    run.click(cx, "설정");
    // No file beside the game's: its sections only.
    assert_eq!(run.tabs(cx), [COMMON, START, "접속과 보안"]);
}

#[gpui_kit::test]
fn tabs_appear_after_first_run(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.settings_ready = false);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");

    run.backend
        .put_file(OAK, "bukkit.yml", "settings:\n  allow-end: true\n");
    run.backend
        .change_config(OAK, |config| config.settings_ready = true);
    run.set_state(cx, OAK, running());

    assert!(
        run.tabs(cx).contains(&"Bukkit".to_string()),
        "{:?}",
        run.tabs(cx)
    );
    assert!(run.selected(cx, COMMON), "the open section stays");
    assert_eq!(run.value(cx, "최대 인원"), "30");
    assert!(run.shows(cx, &count(1)));
    assert!(!run.shows(cx, "서버를 처음 켜면 나머지 설정이 나옵니다"));
}

#[gpui_kit::test]
fn basic_settings_before_first_run(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.settings_ready = false);
    for path in [PROPERTIES, GLOBAL, WORLD, "commands.yml"] {
        backend.remove_file(OAK, path);
    }
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, COMMON);

    assert!(run.shows(cx, "서버를 처음 켜면 나머지 설정이 나옵니다"));
    assert_eq!(run.value(cx, "포트"), "25565");
    assert_eq!(run.value(cx, "최대 인원"), "20");
    assert_eq!(
        run.tabs(cx),
        [COMMON, START, "접속과 보안", "몹과 플레이", "성능"]
    );
}

#[gpui_kit::test]
fn paper_entries_use_file_comments(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");

    assert!(run.has(cx, "enable-player-collisions"));
    assert!(run.shows(
        cx,
        "Sets whether the server should allow players to collide with one another."
    ));
    let role = run.step(cx, |window, _| {
        window.find_by_label("enable-player-collisions").role()
    });
    assert_eq!(role, Some(Role::Switch));
    assert!(run.checked(cx, "enable-player-collisions"));
}

#[gpui_kit::test]
fn raw_view(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# mine\n");
    assert!(run.shows(cx, &count(1)));
    run.click(cx, "저장");
    let saves = run.raw_saves(OAK);
    assert_eq!(saves.len(), 1, "{saves:?}");
    assert_eq!(saves[0].0, GLOBAL);
    assert!(saves[0].1.starts_with("# mine\n"), "{:?}", saves[0].1);

    // Text that is not in the right shape is not saved, and its line is named.
    let before = run.text_of(OAK, GLOBAL);
    run.click(cx, "원문");
    run.press(cx, "ctrl-a");
    run.type_text(cx, "a: 1\nb: 2\n  c: 3\n");
    run.click(cx, "저장");
    assert!(
        run.shows(cx, "3번째 줄의 형식이 맞지 않습니다"),
        "{:?}",
        run.names(cx)
    );
    assert_eq!(run.text_of(OAK, GLOBAL), before);

    // Another one wrote the file meanwhile: it is offered to read it again.
    run.click(cx, "원문");
    run.press(cx, "ctrl-a");
    run.type_text(cx, "a: 1\n");
    run.backend.put_file(OAK, GLOBAL, "a: 2\n");
    run.click(cx, "저장");
    assert!(run.has(cx, "새로 불러오기"));
    assert_eq!(run.text_of(OAK, GLOBAL), "a: 2\n");
    run.click(cx, "새로 불러오기");
    assert!(!run.has(cx, "새로 불러오기"));
    assert!(run.shows(cx, COUNT_NONE));
}

#[gpui_kit::test]
fn secret_is_hidden(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "설정 찾기", "rcon.password");

    const SECRET: &str = "tulip-password";
    assert!(run.has(cx, "원격 콘솔 비밀번호"));
    assert!(!run.shows(cx, SECRET), "{:?}", run.names(cx));
    // The eye shows it, and hides it again.
    run.click(cx, "원격 콘솔 비밀번호 보기");
    assert_eq!(run.value(cx, "원격 콘솔 비밀번호"), SECRET);
    run.click(cx, "원격 콘솔 비밀번호 가리기");
    assert!(!run.shows(cx, SECRET));

    // The raw view shows the file as it is, after one line that says so.
    run.fill(cx, "설정 찾기", "");
    run.click(cx, "원문 보기");
    assert!(run.shows(cx, "이 파일에는 비밀번호가 들어 있습니다"));
}

#[gpui_kit::test]
fn only_existing_keys_are_shown(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, PROPERTIES, "motd=hello\nmax-players=20\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, COMMON);

    assert!(run.has(cx, "서버 소개 문구"));
    assert!(run.has(cx, "최대 인원"));
    assert!(!run.has(cx, "플레이어끼리 공격"));
}

#[gpui_kit::test]
fn change_count_and_undo(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    assert!(run.shows(cx, COUNT_NONE));
    assert!(run.disabled(cx, "저장"));

    run.fill(cx, "최대 인원", "30");
    run.click(cx, "화이트리스트 사용");
    assert!(run.shows(cx, &count(2)), "{:?}", run.names(cx));

    run.click(cx, "되돌리기");
    assert!(run.shows(cx, COUNT_NONE));
    assert_eq!(run.value(cx, "최대 인원"), "20");
    assert!(run.checked(cx, "화이트리스트 사용"));

    // Set back by hand counts as no change.
    run.fill(cx, "최대 인원", "30");
    run.fill(cx, "최대 인원", "20");
    run.click(cx, "화이트리스트 사용");
    run.click(cx, "화이트리스트 사용");
    assert!(run.shows(cx, COUNT_NONE), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn save_while_running(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::settings_mockup());
    run.click(cx, "설정");
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    run.click(cx, "저장");

    assert_eq!(
        run.saves(OAK),
        [(
            PROPERTIES.to_string(),
            vec![(path(&["max-players"]), text("30"))]
        )]
    );
    assert!(run.shows(cx, "저장했습니다. 다시 시작하면 적용됩니다"));
    assert!(run.text_of(OAK, PROPERTIES).contains("max-players=30"));
    // Stopped, it just says it is saved.
    run.set_state(cx, OAK, RunState::Stopped);
    run.fill(cx, "최대 인원", "40");
    run.click(cx, "저장");
    assert!(run.shows(cx, "저장했습니다"));
    assert!(!run.shows(cx, "다시 시작하면 적용됩니다"));
}

#[gpui_kit::test]
fn invalid_value_blocks_save(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "포트", "70000");

    assert!(
        run.shows(cx, "1부터 65535 사이로 적으세요"),
        "{:?}",
        run.names(cx)
    );
    assert!(run.disabled(cx, "저장"));
    assert!(run.shows(cx, &count(1)));
    run.press(cx, "ctrl-s");
    assert_eq!(run.saves(OAK), []);

    run.fill(cx, "포트", "25566");
    assert!(!run.shows(cx, "1부터 65535 사이로 적으세요"));
    assert!(!run.disabled(cx, "저장"));
}

#[gpui_kit::test]
fn search_covers_every_file(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.fill(cx, "설정 찾기", "spawn");

    // By key, by label and by explanation, grouped by file.
    assert!(run.has(cx, "시작 지점 보호 범위"), "{:?}", run.names(cx));
    assert!(
        run.has(cx, "spawning.per-player-mob-spawns"),
        "{:?}",
        run.names(cx)
    );
    let headings = run.step(cx, |window, _| {
        window
            .find_all_by_role(Role::Heading)
            .iter()
            .filter_map(|heading| heading.label().map(str::to_string))
            .collect::<Vec<_>>()
    });
    assert!(headings.contains(&"월드".to_string()), "{headings:?}");
    assert!(headings.contains(&"Paper 월드".to_string()), "{headings:?}");
    assert!(!headings.contains(&"명령어".to_string()), "{headings:?}");

    // An explanation alone finds it: a Korean word of the schema.
    run.fill(cx, "설정 찾기", "화이트리스트");
    assert!(run.has(cx, "화이트리스트 사용"));
    assert!(!run.has(cx, "최대 인원"));

    run.fill(cx, "설정 찾기", "qqqq");
    assert!(run.shows(cx, "찾는 설정이 없습니다"));
    // Escape gives the tab back.
    run.press(cx, "escape");
    assert!(!run.shows(cx, "찾는 설정이 없습니다"));
}

#[gpui_kit::test]
fn leaving_with_changes_asks(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    run.click(cx, "화이트리스트 사용");

    run.click(cx, "현황");
    assert_eq!(run.page(cx), Page::Settings);
    assert!(run.shows(cx, "저장하지 않은 항목이 2개 있습니다"));
    for answer in ["저장", "버리기", "계속 고치기"] {
        assert!(run.has(cx, answer), "{answer}");
    }
    run.answer(cx, "계속 고치기");
    assert_eq!(run.page(cx), Page::Settings);
    assert!(run.shows(cx, &count(2)));

    // Another server asks as well.
    run.click(cx, "건축 서버, 꺼짐");
    assert!(run.shows(cx, "저장하지 않은 항목이 2개 있습니다"));
    run.answer(cx, "저장");
    assert_eq!(run.saves(OAK).len(), 1);
    let selected = cx.read(|cx| run.model.read(cx).selected().unwrap().id.clone());
    assert_eq!(selected, BUILD);

    // Discarding goes and saves nothing.
    cx.update(|cx| run.model.update(cx, |model, cx| model.select(OAK, cx)));
    cx.run_until_parked();
    run.click(cx, "설정");
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "99");
    run.close_window(cx);
    assert!(run.shows(cx, "저장하지 않은 항목이 1개 있습니다"));
    run.answer(cx, "버리기");
    assert_eq!(run.saves(OAK).len(), 1);
}

#[gpui_kit::test]
fn memory_and_jvm(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    assert!(run.shows(cx, "이 PC는 16 GB입니다"));
    run.click(cx, "서버 메모리");
    run.press(cx, "right");
    run.fill(cx, "JVM 옵션", "-XX:+UseZGC");
    assert!(run.shows(cx, &count(2)), "{:?}", run.names(cx));
    run.click(cx, "저장");
    let config = run.backend.config_of(OAK);
    assert_eq!(config.memory_mb, 8704);
    assert_eq!(config.jvm_args, "-XX:+UseZGC");
    assert!(run.calls().contains(&Call::Update(OAK.to_string())));

    run.fill(cx, "JVM 옵션", r#"-Dname="a"#);
    assert!(run.shows(cx, "따옴표를 닫아 주세요"), "{:?}", run.names(cx));
    assert!(run.disabled(cx, "저장"));
}

#[gpui_kit::test]
fn custom_java_is_checked(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    run.backend.set_probed_java(Some(8));
    let picked = PathBuf::from(r"D:\jdk-8\bin\java.exe");
    run.click(cx, "Java");
    run.click(cx, "이 PC의 Java 고르기");
    let file = picked.clone();
    cx.simulate_path_prompt_response(move |options: &PathPromptOptions| {
        assert!(options.files && !options.multiple);
        Some(vec![file.clone()])
    });
    cx.run_until_parked();

    let message = "이 서버에는 Java 25가 필요합니다. 고른 파일은 Java 8입니다";
    assert!(run.shows(cx, message), "{:?}", run.names(cx));
    assert!(run.shows(cx, COUNT_NONE), "it is not taken over");
    let probes = run
        .calls()
        .into_iter()
        .filter(|call| *call == Call::ProbeJava(picked.clone()))
        .count();
    assert_eq!(probes, 1);

    // One that is new enough is taken, and shows its version.
    run.backend.set_probed_java(Some(25));
    run.click(cx, "Java");
    run.click(cx, "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(move |_: &PathPromptOptions| Some(vec![picked.clone()]));
    cx.run_until_parked();
    assert!(
        run.shows(cx, "이 PC의 Java (Java 25)"),
        "{:?}",
        run.names(cx)
    );
    assert!(!run.shows(cx, message));
    run.click(cx, "저장");
    assert_eq!(
        run.backend.config_of(OAK).java,
        JavaChoice::Custom {
            path: PathBuf::from(r"D:\jdk-8\bin\java.exe")
        }
    );
}

#[gpui_kit::test]
fn delete_needs_stopped_server(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::settings_mockup());
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    assert!(run.disabled(cx, "목록에서 빼기"));
    assert!(run.disabled(cx, "휴지통으로 보내기"));
    assert!(run.shows(cx, "서버를 끈 뒤에 삭제할 수 있습니다"));

    run.set_state(cx, OAK, RunState::Stopped);
    assert!(!run.disabled(cx, "목록에서 빼기"));
    assert!(!run.disabled(cx, "휴지통으로 보내기"));
    assert!(!run.shows(cx, "서버를 끈 뒤에 삭제할 수 있습니다"));
}

#[gpui_kit::test]
fn delete_choices(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    run.click(cx, "목록에서 빼기");
    assert!(
        run.shows(cx, "파일은 그대로 남습니다"),
        "{:?}",
        run.names(cx)
    );
    assert!(!run.shows(cx, "다시 넣을 수 있습니다"));
    let folder = concat!(r"C:\Users\me\MinecraftServers\참나무 마을", "\n");
    assert!(run.shows(cx, folder), "{:?}", run.names(cx));
    // The button that goes on does not have the focus.
    assert!(run.focused(cx, "취소"));
    run.answer(cx, "목록에서 빼기");
    assert!(run.calls().contains(&Call::Forget(OAK.to_string())));
    assert!(!run.calls().contains(&Call::Trash(OAK.to_string())));
    assert!(!run.servers(cx).contains(&OAK.to_string()));
    assert!(run.shows(cx, "'참나무 마을'의 백업은 남아 있습니다"));
    run.answer(cx, "닫기");

    cx.update(|cx| run.model.update(cx, |model, cx| model.select(BUILD, cx)));
    cx.run_until_parked();
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run.click(cx, "휴지통으로 보내기");
    assert!(run.shows(cx, "'건축 서버'를 휴지통으로 보낼까요?"));
    assert!(run.shows(cx, r"C:\Users\me\MinecraftServers\건축 서버"));
    assert!(run.focused(cx, "취소"));
    assert!(!run.calls().contains(&Call::Trash(BUILD.to_string())));
    run.answer(cx, "휴지통으로 보내기");
    assert!(run.calls().contains(&Call::Trash(BUILD.to_string())));
    assert!(!run.servers(cx).contains(&BUILD.to_string()));
}

#[gpui_kit::test]
fn java_choice(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    assert_eq!(run.value(cx, "Java"), "자동 (Mojang, Java 25)");
    assert!(!run.shows(cx, "다음에 켤 때 받아서 씁니다"));

    // Not there yet: it is downloaded at the next start.
    run.click(cx, "Java");
    run.click(cx, "Adoptium");
    assert!(
        run.shows(cx, "다음에 켤 때 받아서 씁니다"),
        "{:?}",
        run.names(cx)
    );
    run.click(cx, "저장");
    assert_eq!(
        run.backend.config_of(OAK).java,
        JavaChoice::Vendor(JavaVendor::Adoptium)
    );
}

#[gpui_kit::test]
fn app_settings_are_saved(cx: &mut TestAppContext) {
    let backend = Rc::new(DemoBackend::settings_mockup());
    let run = launch_with(cx, backend.clone());
    run.click(cx, "구동기 설정");
    assert!(run.checked(cx, "백그라운드에서 계속 실행"));
    run.click(cx, "서버도 함께 끄기");
    assert_eq!(run.backend.settings_now().close, CloseBehavior::StopServers);
    run.click(cx, "Adoptium");
    assert_eq!(run.backend.settings_now().java_vendor, JavaVendor::Adoptium);
    run.click(cx, "만들 폴더 바꾸기");
    cx.simulate_path_prompt_response(|options: &PathPromptOptions| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![PathBuf::from(r"D:\servers")])
    });
    cx.run_until_parked();
    assert_eq!(
        run.backend.settings_now().servers_dir,
        Path::new(r"D:\servers")
    );
    assert!(run.shows(cx, r"D:\servers"));

    // Opened anew.
    let again = launch_with(cx, backend);
    again.click(cx, "구동기 설정");
    assert!(again.checked(cx, "서버도 함께 끄기"));
    assert!(again.checked(cx, "Adoptium"));
    assert!(again.shows(cx, r"D:\servers"));
}

#[gpui_kit::test]
fn servers_dir_change_affects_new_only(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    run.click(cx, "만들 폴더 바꾸기");
    cx.simulate_path_prompt_response(|_: &PathPromptOptions| {
        Some(vec![PathBuf::from(r"D:\servers")])
    });
    cx.run_until_parked();

    assert_eq!(run.servers(cx), [OAK, "lab", BUILD]);
    run.click(cx, "참나무 마을, 꺼짐");
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    assert!(
        run.shows(cx, r"C:\Users\me\MinecraftServers\참나무 마을"),
        "{:?}",
        run.names(cx)
    );
}

// The decisions

#[gpui_kit::test]
fn odd_values_do_not_block_saving(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, PROPERTIES, "motd=a\nmax-players=5000\npvp=TRUE\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, COMMON);
    assert!(run.checked(cx, "플레이어끼리 공격"));
    run.fill(cx, "서버 소개 문구", "b");
    assert!(!run.disabled(cx, "저장"));
    run.click(cx, "저장");
    let text = run.text_of(OAK, PROPERTIES);
    assert!(text.contains("max-players=5000"), "{text}");
    assert!(text.contains("pvp=TRUE"), "{text}");
}

#[gpui_kit::test]
fn a_yaml_word_becomes_a_number_and_says_so(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(
        OAK,
        GLOBAL,
        "chunk-loading-basic:\n  autoload: default\n  rate: 5\n  items: [a, b]\n",
    );
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");

    run.fill(cx, "autoload", "30");
    assert!(run.shows(cx, "값의 종류가 글자에서 숫자로 바뀝니다"));
    run.fill(cx, "rate", "default");
    assert!(run.shows(cx, "값의 종류가 숫자에서 글자로 바뀝니다"));
    // A list is a line with commas.
    assert_eq!(run.value(cx, "items"), "a, b");
    run.fill(cx, "items", "a, c");
    run.click(cx, "저장");

    let saves = run.saves(OAK);
    assert_eq!(saves.len(), 1);
    let changes = &saves[0].1;
    assert!(changes.contains(&(path(&["chunk-loading-basic", "autoload"]), Value::Int(30))));
    assert!(changes.contains(&(path(&["chunk-loading-basic", "rate"]), text("default"))));
    assert!(changes.contains(&(
        path(&["chunk-loading-basic", "items"]),
        Value::List(vec!["a".into(), "c".into()])
    )));
}

#[gpui_kit::test]
fn what_a_form_cannot_hold_leads_to_the_raw_view(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "a:\n  deep:\n    - x: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");

    assert!(run.shows(cx, "원문 보기에서 고칠 수 있습니다"));
    run.click(cx, "deep 원문 보기");
    assert!(run.has(cx, "원문"));
}

#[gpui_kit::test]
fn changes_of_the_server_are_merged_and_named(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "서버 소개 문구", "mine");
    run.fill(cx, "최대 인원", "30");
    run.click(cx, "화이트리스트 사용");

    // The server drops one entry and changes another meanwhile.
    let text = run
        .text_of(OAK, PROPERTIES)
        .replace("white-list=true\n", "")
        .replace("max-players=20", "max-players=25");
    run.backend.put_file(OAK, PROPERTIES, &text);
    run.backend.fail_next_save(
        OAK,
        PROPERTIES,
        Error::ChangedOnDisk(PathBuf::from(PROPERTIES)),
    );
    run.click(cx, "저장");

    let after = run.text_of(OAK, PROPERTIES);
    assert!(after.contains("motd=mine"), "{after}");
    assert!(after.contains("max-players=30"), "{after}");
    assert!(!after.contains("white-list"), "{after}");
    assert!(run.shows(cx, "서버도 바꾼 항목"), "{:?}", run.names(cx));
    assert!(run.shows(cx, "없어진 항목"), "{:?}", run.names(cx));
    // What was typed for it is still there, and is not saved.
    assert!(
        run.has(cx, "화이트리스트 사용 버리기"),
        "{:?}",
        run.names(cx)
    );
    assert!(run.shows(cx, UNSAVABLE_ONE));
    assert!(!run.shows(cx, "저장했습니다"));
}

#[gpui_kit::test]
fn one_file_failing_keeps_the_others(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    run.click(cx, "Paper 전체");
    run.click(cx, "enable-player-collisions");
    assert!(run.shows(cx, &count(2)), "the count is of all tabs");
    run.backend.fail_next_save(
        OAK,
        GLOBAL,
        Error::Io {
            path: PathBuf::from(GLOBAL),
            source: std::io::ErrorKind::PermissionDenied.into(),
        },
    );
    run.click(cx, "저장");

    assert!(run.text_of(OAK, PROPERTIES).contains("max-players=30"));
    assert!(
        run.shows(cx, "'Paper 전체' 설정을 저장하지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
    assert!(run.shows(cx, "파일을 읽거나 쓸 권한이 없습니다."));
    assert!(run.shows(cx, &count(1)));
}

#[gpui_kit::test]
fn java_links_of_other_pages_open_the_java_choice(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::unsupported_mockup());
    run.click(cx, "설정");
    run.click_menu(cx, "성능");
    run.click(cx, "Java 바꾸기");

    assert_eq!(run.page(cx), Page::Settings);
    assert!(run.selected(cx, "서버 실행"));
    assert!(run.focused(cx, "Java"));
}

#[gpui_kit::test]
fn what_the_installed_java_is_and_java_8_are_said(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.set_installed_java(&[(JavaVendor::Adoptium, 25)]);
    backend.change_config(BUILD, |config| config.java_major = 8);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    // What the next start does, and no word on what happens otherwise.
    assert!(
        run.shows(cx, "다음에 켤 때 받아서 씁니다"),
        "{:?}",
        run.names(cx)
    );
    assert!(!run.shows(cx, "지금 설치된 Java는"), "{:?}", run.names(cx));

    cx.update(|cx| run.model.update(cx, |model, cx| model.select(BUILD, cx)));
    cx.run_until_parked();
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    // Java 8 is Adoptium's, whatever the settings say.
    assert_eq!(run.value(cx, "Java"), "자동 (Adoptium, Java 8)");
    run.click(cx, "Java");
    run.click(cx, "Mojang");
    assert!(
        run.shows(
            cx,
            "Mojang의 Java 8은 2015년 버전이라 보안 수정이 없고 네트워크 사용량을 볼 수 없습니다"
        ),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn a_broken_server_can_be_listed_off_and_shown_but_not_recycled(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.break_server(BUILD, BrokenWhy::Unreadable);
    let run = launch(cx, backend);
    cx.update(|cx| run.model.update(cx, |model, cx| model.select(BUILD, cx)));
    cx.run_until_parked();

    assert!(!run.has(cx, "휴지통으로 보내기"));
    run.click(cx, "탐색기로 열기");
    assert!(
        run.calls()
            .iter()
            .any(|call| matches!(call, Call::Open(id, Place::Folder(_)) if id == BUILD))
    );
    run.click(cx, "목록에서 빼기");
    let folder = concat!(r"C:\Users\me\MinecraftServers\건축 서버", "\n");
    assert!(run.shows(cx, folder), "{:?}", run.names(cx));
    run.answer(cx, "목록에서 빼기");
    assert!(run.calls().contains(&Call::Forget(BUILD.to_string())));
    assert!(!run.calls().contains(&Call::Trash(BUILD.to_string())));
}

#[gpui_kit::test]
fn a_refused_recycle_bin_keeps_the_server(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    run.backend.fail_next_trash(Error::Trash {
        path: PathBuf::from(r"C:\Users\me\MinecraftServers\참나무 마을"),
        reason: "no".to_string(),
    });
    run.click(cx, "휴지통으로 보내기");
    run.answer(cx, "휴지통으로 보내기");

    assert!(run.servers(cx).contains(&OAK.to_string()));
    assert!(
        run.shows(cx, "탐색기에서 폴더를 지워 주세요"),
        "{:?}",
        run.names(cx)
    );
    assert!(!run.shows(cx, "no"), "no error text of the system");
}

#[gpui_kit::test]
fn a_write_of_app_settings_that_fails_puts_the_control_back(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    run.backend.fail_next_settings_save(Error::Io {
        path: PathBuf::new(),
        source: std::io::ErrorKind::PermissionDenied.into(),
    });
    run.click(cx, "서버도 함께 끄기");

    assert!(
        run.shows(cx, "설정을 저장하지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
    run.answer(cx, "닫기");
    assert!(run.checked(cx, "백그라운드에서 계속 실행"));
}

const PACE: &str = "성능 정보를 읽는 간격";

#[gpui_kit::test]
fn how_often_the_readings_come_is_chosen_in_the_app_settings(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    assert_eq!(run.backend.settings_now().look_pace, Pace::FiveSeconds);
    assert!(run.checked(cx, "5초"));
    // The title and the choices say it all.
    assert!(!run.shows(cx, "짧게 하면"));
    // Of the choices only the one with a rule of its own says more.
    for name in ["백그라운드에서 계속 실행", "서버도 함께 끄기", "Adoptium"] {
        assert_eq!(run.description(cx, name), "", "{name}");
    }
    assert_eq!(
        run.description(cx, "Mojang"),
        "1.16.5 이하 서버는 Adoptium을 씁니다"
    );
    // A card of its own, after the one about closing and before the one of Java.
    let (tops, groups) = run.step(cx, |window, _| {
        let headings = window.find_all_by_role(Role::Heading);
        let top = |name| {
            let found = headings.iter().find(|one| one.label() == Some(name));
            found.map(|one| one.bounds().top())
        };
        let tops = ["창을 닫을 때", PACE, "Java"].map(top);
        let groups: Vec<String> = window
            .find_all_by_role(Role::RadioGroup)
            .iter()
            .filter_map(|group| group.label().map(str::to_string))
            .collect();
        (tops, groups)
    });
    assert!(tops.iter().all(Option::is_some), "{tops:?}");
    assert!(tops[0] < tops[1] && tops[1] < tops[2], "{tops:?}");
    assert!(groups.iter().any(|name| name == PACE), "{groups:?}");

    for (name, pace) in [("1초", Pace::Second), ("10초", Pace::TenSeconds)] {
        run.click(cx, name);
        assert!(run.checked(cx, name));
        assert!(!run.checked(cx, "5초"));
        assert_eq!(run.backend.settings_now().look_pace, pace);
    }
}

#[gpui_kit::test]
fn a_pace_that_cannot_be_written_is_put_back(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    run.backend.fail_next_settings_save(Error::Io {
        path: PathBuf::new(),
        source: std::io::ErrorKind::PermissionDenied.into(),
    });
    run.click(cx, "1초");

    assert!(
        run.shows(cx, "설정을 저장하지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
    run.answer(cx, "닫기");
    assert!(run.checked(cx, "5초"));
    assert!(!run.checked(cx, "1초"));
    assert_eq!(run.backend.settings_now().look_pace, Pace::FiveSeconds);
}

#[gpui_kit::test]
fn settings_behind_links_are_told_of_once(cx: &mut TestAppContext) {
    const SAID: &str = "링크로 연결된 설정 파일은 여기서 고치지 않습니다";
    let backend = stopped_demo();
    backend.link_config(OAK);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    let told = |cx: &mut TestAppContext| {
        let names = run.names(cx);
        names.iter().filter(|name| name.contains(SAID)).count()
    };
    assert_eq!(told(cx), 1);

    // One that every server has gets no tab either.
    let backend = stopped_demo();
    backend.link_properties(OAK);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    assert!(!run.has(cx, COMMON), "{:?}", run.names(cx));
    assert!(run.shows(cx, SAID));

    let run = launch(cx, stopped_demo());
    run.click(cx, "설정");
    assert!(run.has(cx, COMMON));
    assert!(!run.shows(cx, SAID));
}

#[gpui_kit::test]
fn the_folder_for_new_servers_is_checked(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.set_folder_check(
        r"D:\locked",
        ParentFolder {
            writable: false,
            one_drive: false,
            own: false,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    backend.set_folder_check(
        r"D:\mc\.installing\a",
        ParentFolder {
            writable: true,
            one_drive: false,
            own: true,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    backend.set_folder_check(
        r"D:\OneDrive\servers",
        ParentFolder {
            writable: true,
            one_drive: true,
            own: false,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    let run = launch(cx, backend);
    run.click(cx, "구동기 설정");
    let before = run.backend.settings_now().servers_dir;
    let refused = [
        (r"D:\locked", "이 폴더에는 쓸 수 없습니다"),
        (
            r"D:\mc\.installing\a",
            "구동기가 쓰는 폴더라 서버를 둘 수 없습니다",
        ),
    ];
    for dir in [refused[0].0, refused[1].0, r"D:\OneDrive\servers"] {
        run.click(cx, "만들 폴더 바꾸기");
        cx.simulate_path_prompt_response(move |_: &PathPromptOptions| {
            Some(vec![PathBuf::from(dir)])
        });
        cx.run_until_parked();
        if let Some((_, why)) = refused.iter().find(|(of, _)| *of == dir) {
            assert!(run.shows(cx, why), "{:?}", run.names(cx));
            assert_eq!(run.backend.settings_now().servers_dir, before);
        }
    }
    assert_eq!(
        run.backend.settings_now().servers_dir,
        Path::new(r"D:\OneDrive\servers")
    );
    assert!(run.shows(cx, "OneDrive 안의 폴더는 월드가 손상될 수 있어"));
}

#[gpui_kit::test]
fn the_folder_of_the_logs_opens(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    assert!(run.shows(cx, concat!("버전 ", env!("CARGO_PKG_VERSION"))));
    run.click(cx, "기록 폴더 열기");
    assert!(run.calls().contains(&Call::OpenLogs));
}

#[gpui_kit::test]
fn the_licenses_open(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    run.click(cx, "라이선스 보기");
    assert!(run.calls().contains(&Call::OpenNotices));
    assert!(!run.shows(cx, "열지 못했습니다"));

    run.backend.fail_next_open(mcsm_manager::OpenError::Failed);
    run.click(cx, "라이선스 보기");
    assert!(run.shows(cx, "라이선스 파일을 열지 못했습니다."));
}

#[gpui_kit::test]
fn a_long_file_draws_only_what_is_seen(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    let mut file = String::new();
    for n in 0..300 {
        file.push_str(&format!("k{n:03}={n}\n"));
    }
    backend.put_file(OAK, PROPERTIES, &file);
    let run = launch_in(cx, Rc::new(backend));
    run.click(cx, "설정");
    run.click(cx, MORE);

    let drawn = run.step(cx, |window, _| {
        window.find_all_by_role(Role::TextInput).len()
    });
    assert!(drawn < 40, "{drawn} fields drawn");
    assert!(run.has(cx, "k000"));
    assert!(!run.has(cx, "k200"));

    // Tab goes on to fields that were not drawn yet.
    run.click(cx, "k000");
    for _ in 0..100 {
        run.press(cx, "tab");
    }
    assert!(run.focused(cx, "k100"), "{:?}", run.names(cx));
    for _ in 0..10 {
        run.press(cx, "shift-tab");
    }
    assert!(run.focused(cx, "k090"), "{:?}", run.names(cx));

    // A value changes: the list stays where it is.
    let top = |run: &Run, cx: &mut TestAppContext| {
        run.step(cx, |window, _| window.find_by_label("k090").bounds().origin)
    };
    let before = top(&run, cx);
    run.press(cx, "ctrl-a");
    run.type_text(cx, "123");
    assert!(run.shows(cx, &count(1)));
    assert_eq!(top(&run, cx), before);
    run.press(cx, "ctrl-a");
    run.type_text(cx, "abc");
    assert!(run.shows(cx, "정수를 적으세요"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_shown_password_is_hidden_again(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "설정 찾기", "rcon.password");
    run.click(cx, "원격 콘솔 비밀번호 보기");
    assert!(run.shows(cx, "tulip-password"));
    run.click(cx, "현황");
    run.click(cx, "설정");
    assert!(!run.shows(cx, "tulip-password"), "{:?}", run.names(cx));
    assert!(run.has(cx, "원격 콘솔 비밀번호 보기"));
}

#[gpui_kit::test]
fn form_changes_go_into_the_raw_view(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    run.click(cx, "원문 보기");
    assert!(run.shows(cx, &count(1)));
    run.press(cx, "ctrl-s");

    assert_eq!(run.saves(OAK), []);
    let saves = run.raw_saves(OAK);
    assert_eq!(saves.len(), 1, "{saves:?}");
    assert!(saves[0].1.contains("max-players=30"));
    assert!(run.shows(cx, "저장했습니다"));
}

#[gpui_kit::test]
fn leaving_the_raw_view_with_changes_asks(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    for answer in ["버리기", "저장"] {
        run.click(cx, "원문 보기");
        run.click(cx, "원문");
        run.press(cx, "ctrl-home");
        run.type_text(cx, "# mine\n");
        run.click(cx, "목록으로 보기");
        assert!(run.shows(cx, "원문에서 바꾼 내용을 저장할까요?"));
        run.answer(cx, answer);
        assert!(!run.has(cx, "원문"), "{answer}");
        assert!(run.has(cx, "enable-player-collisions"));
        assert!(run.shows(cx, COUNT_NONE) || run.shows(cx, "저장했습니다"));
    }
    assert_eq!(run.raw_saves(OAK).len(), 1);
}

#[gpui_kit::test]
fn an_unchanged_raw_view_shows_what_the_server_wrote(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    run.backend.put_file(OAK, GLOBAL, "a: 2\n");
    run.set_state(cx, OAK, running());
    run.click(cx, "원문");
    run.press(cx, "ctrl-end");
    run.type_text(cx, "b: 1\n");
    // Saved from inside the text.
    run.press(cx, "ctrl-s");

    assert_eq!(run.text_of(OAK, GLOBAL), "a: 2\nb: 1\n");
}

#[gpui_kit::test]
fn a_file_that_cannot_be_read_again_keeps_the_changes(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "enable-player-collisions");
    run.backend.put_file(OAK, GLOBAL, "a: [\n");
    run.set_state(cx, OAK, running());

    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
    assert!(run.shows(cx, "'Paper 전체' 파일을 다시 읽지 못했습니다"));
}

#[gpui_kit::test]
fn saving_on_the_way_out_says_why_it_did_not(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "포트", "70000");
    run.click(cx, "서버 실행");
    run.click(cx, "현황");
    run.answer(cx, "저장");

    assert_eq!(run.page(cx), Page::Settings);
    assert!(
        run.shows(
            cx,
            "잘못 적은 항목이 있어 저장하지 않았습니다. 왼쪽의 빨간 점을 확인하세요."
        ),
        "{:?}",
        run.names(cx)
    );
    // The dot it speaks of.
    assert!(run.has(cx, "접속과 보안, 확인 필요"), "{:?}", run.names(cx));
    assert_eq!(run.saves(OAK), []);
}

#[gpui_kit::test]
fn a_start_of_the_server_that_cannot_be_saved_is_told(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    run.fill(cx, "서버 이름", "떡갈나무 마을");
    // Gone behind the back of the page, which does not know it yet.
    drop(run.backend.forget(OAK));
    run.click(cx, "저장");

    assert!(
        run.shows(cx, "'서버 실행' 설정을 저장하지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
}

// A save is a thing of its own

#[gpui_kit::test]
fn a_save_under_way_keeps_to_its_server(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    run.click(cx, "Paper 전체");
    run.click(cx, "enable-player-collisions");

    run.backend.hold_config_saves();
    run.click(cx, "저장");
    // Another server is chosen while the first file is written.
    run.switch(cx, BUILD);
    run.click(cx, "설정");
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "77");
    let other = run.text_of(BUILD, PROPERTIES);
    run.backend.release_config_saves();
    cx.run_until_parked();

    assert_eq!(
        run.saves(OAK),
        [
            (
                PROPERTIES.to_string(),
                vec![(path(&["max-players"]), text("30"))]
            ),
            (
                GLOBAL.to_string(),
                vec![(
                    path(&["collisions", "enable-player-collisions"]),
                    Value::Bool(false)
                )]
            ),
        ]
    );
    assert_eq!(run.saves(BUILD), []);
    assert_eq!(run.text_of(BUILD, PROPERTIES), other);
    assert!(run.shows(cx, "'참나무 마을'의 설정"), "{:?}", run.names(cx));
    run.answer(cx, "닫기");
    assert_eq!(run.value(cx, "최대 인원"), "77");
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
    assert!(!run.shows(cx, "저장했습니다"));
}

#[gpui_kit::test]
fn a_save_writes_the_texts_it_was_asked_for(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# one\n");

    run.backend.hold_config_saves();
    run.press(cx, "ctrl-s");
    run.type_text(cx, "# two\n");
    run.backend.release_config_saves();
    cx.run_until_parked();

    let saves = run.raw_saves(OAK);
    assert_eq!(saves.len(), 1, "{saves:?}");
    assert!(saves[0].1.starts_with("# one\n"), "{:?}", saves[0].1);
    assert!(!saves[0].1.contains("# two"), "{:?}", saves[0].1);
    // What was typed since is still to be saved.
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
    run.click(cx, "원문");
    run.press(cx, "ctrl-s");
    assert!(run.text_of(OAK, GLOBAL).starts_with("# one\n# two\n"));
}

#[gpui_kit::test]
fn what_is_typed_during_a_save_stays_for_the_next(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    for (typed, changed) in [("40", 1), ("20", 1), ("30", 0)] {
        run.fill(cx, "최대 인원", "30");
        run.backend.hold_config_saves();
        run.click(cx, "저장");
        run.fill(cx, "최대 인원", typed);
        run.backend.release_config_saves();
        cx.run_until_parked();

        assert!(run.text_of(OAK, PROPERTIES).contains("max-players=30"));
        assert_eq!(run.value(cx, "최대 인원"), typed);
        assert!(!run.shows(cx, "서버도 바꾼 항목"), "{:?}", run.names(cx));
        if changed == 0 {
            assert!(run.shows(cx, "저장했습니다"), "{typed}");
        } else {
            assert!(
                run.shows(cx, &count(changed)),
                "{typed} {:?}",
                run.names(cx)
            );
        }
        // Back to where the next round starts.
        run.fill(cx, "최대 인원", "20");
        run.press(cx, "ctrl-s");
    }
}

#[gpui_kit::test]
fn leaving_waits_for_a_save_that_is_under_way(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    run.backend.hold_config_saves();
    run.click(cx, "저장");

    run.click(cx, "현황");
    assert_eq!(run.page(cx), Page::Settings);
    assert!(!run.shows(cx, "저장하지 않은 항목"), "{:?}", run.names(cx));
    run.backend.hold_config_reads();
    run.backend.release_config_saves();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Settings);
    run.backend.release_config_reads();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Overview);
}

#[gpui_kit::test]
fn a_leave_that_waits_stays_if_something_is_not_saved(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    // Something newer was typed.
    run.fill(cx, "최대 인원", "30");
    run.backend.hold_config_saves();
    run.click(cx, "저장");
    run.click(cx, "현황");
    run.fill(cx, "최대 인원", "40");
    run.backend.release_config_saves();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Settings);
    assert_eq!(run.value(cx, "최대 인원"), "40");

    // The save did not go through.
    run.backend.fail_next_save(
        OAK,
        PROPERTIES,
        Error::Io {
            path: PathBuf::from(PROPERTIES),
            source: std::io::ErrorKind::PermissionDenied.into(),
        },
    );
    run.backend.hold_config_saves();
    run.click(cx, "저장");
    run.click(cx, "현황");
    run.backend.release_config_saves();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Settings);
    assert!(run.shows(cx, "'게임' 설정을 저장하지 못했습니다"));
}

#[gpui_kit::test]
fn the_raw_view_closes_only_over_what_was_saved(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# one\n");
    run.click(cx, "목록으로 보기");
    run.backend.hold_config_saves();
    run.answer(cx, "저장");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# two\n");
    run.backend.release_config_saves();
    cx.run_until_parked();

    assert!(run.has(cx, "원문"), "{:?}", run.names(cx));
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
    run.click(cx, "원문");
    run.press(cx, "ctrl-s");
    assert!(run.text_of(OAK, GLOBAL).contains("# two"));
}

// A typed value and the kind of its entry

#[gpui_kit::test]
fn a_typed_value_that_no_longer_fits_is_not_sent(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, PROPERTIES, "motd=a\ncustom=abc\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.fill(cx, "서버 소개 문구", "mine");
    run.click(cx, MORE);
    run.fill(cx, "custom", "def");
    run.backend.put_file(OAK, PROPERTIES, "motd=a\ncustom=5\n");
    run.click(cx, "저장");

    let after = run.text_of(OAK, PROPERTIES);
    assert!(after.contains("motd=mine"), "{after}");
    assert!(after.contains("custom=5"), "{after}");
    assert_eq!(run.value(cx, "custom"), "def");
    assert!(run.shows(cx, "정수를 적으세요"), "{:?}", run.names(cx));
    assert!(
        run.shows(cx, "'게임' 설정을 저장하지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
    assert!(!run.shows(cx, "저장했습니다"));
    assert!(run.shows(cx, &count(1)));
}

#[gpui_kit::test]
fn a_word_never_turns_into_a_yes_or_no(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "flag: default\nother: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.fill(cx, "flag", "maybe");
    run.backend.put_file(OAK, GLOBAL, "flag: true\nother: 1\n");
    run.click(cx, "저장");

    assert_eq!(run.saves(OAK), []);
    assert_eq!(run.text_of(OAK, GLOBAL), "flag: true\nother: 1\n");
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
    assert!(
        run.shows(cx, "'Paper 전체' 설정을 저장하지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
    // The field says why, and a pick of it is taken.
    assert!(
        run.shows(cx, "켜거나 꺼서 다시 고르세요"),
        "{:?}",
        run.names(cx)
    );
    run.click(cx, "flag");
    run.click(cx, "flag");
    run.click(cx, "저장");
    assert_eq!(run.text_of(OAK, GLOBAL), "flag: false\nother: 1\n");
}

// A draft is never dropped without the user's word

#[gpui_kit::test]
fn a_file_that_is_gone_keeps_its_tab_while_it_has_changes(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "enable-player-collisions");
    run.backend.remove_file(OAK, GLOBAL);
    run.set_state(cx, OAK, running());

    let marked = "Paper 전체, 확인 필요".to_string();
    assert!(run.tabs(cx).contains(&marked), "{:?}", run.tabs(cx));
    assert!(run.shows(cx, "파일이 없어졌습니다"), "{:?}", run.names(cx));
    assert!(run.shows(cx, UNSAVABLE_ONE));
    run.click(cx, "내 내용 복사");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(
        copied.as_deref(),
        Some("collisions.enable-player-collisions: false")
    );
    run.click(cx, "버리기");
    let left = run.tabs(cx);
    assert!(
        !left.iter().any(|name| name.starts_with("Paper 전체")),
        "{left:?}"
    );
    assert!(run.shows(cx, COUNT_NONE));
}

#[gpui_kit::test]
fn the_text_of_a_file_that_is_gone_stays(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# mine\n");
    run.backend.remove_file(OAK, GLOBAL);
    run.set_state(cx, OAK, running());

    assert!(run.shows(cx, "파일이 없어졌습니다"), "{:?}", run.names(cx));
    assert!(run.has(cx, "원문"));
    run.click(cx, "내 내용 복사");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert!(copied.is_some_and(|text| text.starts_with("# mine\n")));
    // It cannot be saved there, and says so.
    run.click(cx, "원문");
    run.press(cx, "ctrl-s");
    assert!(run.shows(cx, "'Paper 전체' 설정을 저장하지 못했습니다"));
    assert!(run.has(cx, "원문"));
    run.click(cx, "버리기");
    assert!(!run.has(cx, "원문"));
    assert!(run.shows(cx, COUNT_NONE));
}

#[gpui_kit::test]
fn a_reload_that_fails_keeps_the_text(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# mine\n");
    run.backend.put_file(OAK, GLOBAL, "a: 2\n");
    run.click(cx, "저장");
    run.backend.remove_file(OAK, GLOBAL);
    run.click(cx, "새로 불러오기");

    assert!(run.has(cx, "원문"), "{:?}", run.names(cx));
    assert!(run.has(cx, "새로 불러오기"));
    assert!(run.shows(cx, NOT_FOUND), "{:?}", run.names(cx));
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
}

// server.json

#[gpui_kit::test]
fn only_the_changed_fields_of_server_json_are_written(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    // Another one wrote the memory meanwhile.
    run.backend
        .change_config(OAK, |config| config.memory_mb = 4096);
    run.fill(cx, "서버 이름", "새 이름");
    run.click(cx, "저장");

    let config = run.backend.config_of(OAK);
    assert_eq!(config.name, "새 이름");
    assert_eq!(config.memory_mb, 4096);
}

// Removing

#[gpui_kit::test]
fn a_server_that_cannot_be_read_by_then_is_not_recycled(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    run.click(cx, "휴지통으로 보내기");
    run.backend.break_server(OAK, BrokenWhy::Unreadable);
    run.answer(cx, "휴지통으로 보내기");

    assert!(run.servers(cx).contains(&OAK.to_string()));
    assert!(
        run.shows(cx, "'참나무 마을'을 휴지통에 넣지 않았습니다"),
        "{:?}",
        run.names(cx)
    );
    assert!(run.shows(cx, "server.json을 읽을 수 없습니다"));
}

#[gpui_kit::test]
fn the_end_of_a_removal_changes_only_its_server(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    run.backend.hold_trash();
    run.click(cx, "휴지통으로 보내기");
    run.answer(cx, "휴지통으로 보내기");
    run.select(cx, BUILD);
    run.click(cx, "설정");
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "77");
    run.backend.release_trash();
    cx.run_until_parked();

    assert_eq!(run.page(cx), Page::Settings);
    assert_eq!(run.selected_server(cx), BUILD);
    assert_eq!(run.value(cx, "최대 인원"), "77");
    assert!(!run.servers(cx).contains(&OAK.to_string()));
    run.answer(cx, "닫기");
    // Leaving still asks.
    run.click(cx, "현황");
    assert!(run.shows(cx, "저장하지 않은 항목이 1개 있습니다"));
}

/// A server that is being made, which becomes the one of `server`.
fn making(id: u64, state: JobState, server: &str) -> JobView {
    let server_id = matches!(state, JobState::Done).then(|| server.to_string());
    JobView {
        id,
        title: "겨울 서버".to_string(),
        step: Step::Download,
        done: 1,
        total: Some(2),
        state,
        server_id,
        warnings: Vec::new(),
    }
}

fn set_jobs(run: &Run, cx: &mut TestAppContext, jobs: Vec<JobView>) {
    run.backend.set_jobs(jobs);
    cx.run_until_parked();
}

// Leaving for a server that is being made

#[gpui_kit::test]
fn watching_a_job_asks_about_what_is_not_saved(cx: &mut TestAppContext) {
    let run = settings(cx);
    set_jobs(&run, cx, vec![making(7, JobState::Active, "")]);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "77");
    run.click(cx, "겨울 서버, 만드는 중");
    assert_eq!(run.page(cx), Page::Settings);
    assert!(run.shows(cx, "저장하지 않은 항목이 1개 있습니다"));
    run.answer(cx, "계속 고치기");
    assert_eq!(run.page(cx), Page::Settings);
    assert_eq!(run.value(cx, "최대 인원"), "77");

    run.click(cx, "겨울 서버, 만드는 중");
    run.answer(cx, "저장");
    assert_eq!(run.page(cx), Page::AddServer);
    assert!(run.text_of(OAK, PROPERTIES).contains("max-players=77"));
}

/// The job ends while the question is open: nothing moves before the answer, and
/// after it the user is where the end leads to.
#[gpui_kit::test]
fn a_job_that_ends_during_the_question_changes_nothing_before_the_answer(cx: &mut TestAppContext) {
    for answer in ["계속 고치기", "버리기"] {
        let run = settings(cx);
        set_jobs(&run, cx, vec![making(7, JobState::Active, "")]);
        run.click(cx, COMMON);
        run.fill(cx, "최대 인원", "77");
        run.click(cx, "겨울 서버, 만드는 중");
        set_jobs(&run, cx, vec![making(7, JobState::Done, BUILD)]);
        assert_eq!(run.page(cx), Page::Settings, "{answer}");
        assert_eq!(run.selected_server(cx), OAK, "{answer}");
        run.answer(cx, answer);
        if answer == "계속 고치기" {
            assert_eq!(run.page(cx), Page::Settings);
            assert_eq!(run.value(cx, "최대 인원"), "77");
        } else {
            assert_eq!(run.page(cx), Page::Overview);
            assert_eq!(run.selected_server(cx), BUILD);
        }
        assert!(!run.text_of(OAK, PROPERTIES).contains("max-players=77"));
    }
}

/// The list of downloads leads to what was made: to the server and its overview.
#[gpui_kit::test]
fn a_finished_download_leads_to_its_server_after_the_question(cx: &mut TestAppContext) {
    let run = settings(cx);
    set_jobs(&run, cx, vec![making(7, JobState::Done, BUILD)]);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "77");
    run.click(cx, "다운로드");
    run.click(cx, "겨울 서버, 다 만들었습니다");
    run.answer(cx, "버리기");
    assert_eq!(run.selected_server(cx), BUILD);
    assert_eq!(run.page(cx), Page::Overview);

    // Once that server is gone, nothing leads to it.
    run.backend.forget_quietly(BUILD);
    run.model.update(cx, |model, cx| model.reload(cx));
    cx.run_until_parked();
    run.click(cx, "다운로드");
    assert!(run.has(cx, "끝난 항목 지우기"));
    assert!(!run.has(cx, "겨울 서버, 다 만들었습니다"));
}

#[gpui_kit::test]
fn a_finished_download_leads_nowhere_once_its_server_went_during_the_question(
    cx: &mut TestAppContext,
) {
    let run = settings(cx);
    set_jobs(&run, cx, vec![making(7, JobState::Done, BUILD)]);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "77");
    run.click(cx, "다운로드");
    run.click(cx, "겨울 서버, 다 만들었습니다");
    run.backend.forget_quietly(BUILD);
    run.model.update(cx, |model, cx| model.reload(cx));
    cx.run_until_parked();
    run.answer(cx, "버리기");
    assert_eq!(run.selected_server(cx), OAK);
    assert_eq!(run.page(cx), Page::Settings);
}

// Removing, and what is not saved

#[gpui_kit::test]
fn removing_asks_about_what_is_not_saved_first(cx: &mut TestAppContext) {
    for (button, asks) in [
        ("목록에서 빼기", "목록에서 뺄까요?"),
        ("휴지통으로 보내기", "휴지통으로 보낼까요?"),
    ] {
        let run = settings(cx);
        run.click(cx, COMMON);
        run.fill(cx, "최대 인원", "77");
        run.click(cx, "서버 실행");
        run.click(cx, button);
        assert!(run.shows(cx, "저장하지 않은 항목이 1개 있습니다"));
        assert!(!run.shows(cx, asks));
        run.answer(cx, "계속 고치기");
        assert!(!run.shows(cx, asks));
        run.click(cx, COMMON);
        assert_eq!(run.value(cx, "최대 인원"), "77");

        run.click(cx, "서버 실행");
        run.click(cx, button);
        run.answer(cx, "저장");
        assert!(run.text_of(OAK, PROPERTIES).contains("max-players=77"));
        assert!(run.shows(cx, asks), "{:?}", run.names(cx));
        run.answer(cx, button);
        assert!(!run.servers(cx).contains(&OAK.to_string()));
    }
}

/// What is typed while a server goes would go with it unasked.
#[gpui_kit::test]
fn nothing_can_be_typed_while_a_server_is_removed(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    run.backend.hold_trash();
    run.click(cx, "휴지통으로 보내기");
    run.answer(cx, "휴지통으로 보내기");
    for page in ["설정", "파일"] {
        run.click(cx, page);
        assert!(run.shows(cx, "서버를 삭제하고 있습니다"), "{page}");
        assert!(
            !run.has(cx, "서버 이름") && !run.has(cx, "새 폴더"),
            "{page}"
        );
    }
    run.backend.release_trash();
    cx.run_until_parked();
    assert!(!run.shows(cx, "서버를 삭제하고 있습니다"));
    assert!(!run.servers(cx).contains(&OAK.to_string()));
}

/// Its `server.json` is held by another program while a list is read.
#[gpui_kit::test]
fn what_is_typed_outlasts_a_server_that_cannot_be_read_for_a_moment(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "77");
    let reload = |cx: &mut TestAppContext| {
        run.model.update(cx, |model, cx| model.reload(cx));
        cx.run_until_parked();
    };
    run.backend.break_server(OAK, BrokenWhy::Unreadable);
    reload(cx);
    assert!(!run.has(cx, "최대 인원"));
    // Taking it off the list asks, too.
    run.click(cx, "목록에서 빼기");
    assert!(run.shows(cx, "저장하지 않은 항목이 1개 있습니다"));
    run.answer(cx, "계속 고치기");
    assert!(run.servers(cx).contains(&OAK.to_string()));

    run.backend.mend_server(OAK);
    reload(cx);
    assert_eq!(run.value(cx, "최대 인원"), "77");
    run.click(cx, "저장");
    assert!(run.text_of(OAK, PROPERTIES).contains("max-players=77"));
}

// The warning of the raw view

#[gpui_kit::test]
fn the_warning_of_the_raw_view_goes_by_its_text(cx: &mut TestAppContext) {
    const WARNING: &str = "이 파일에는 비밀번호가 들어 있습니다";
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "secret: ''\nname: a\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    assert!(!run.shows(cx, WARNING));
    run.click(cx, "원문");
    run.press(cx, "ctrl-a");
    run.type_text(cx, "proxies:\n  velocity:\n    secret: tulip\n");
    assert!(run.shows(cx, WARNING), "{:?}", run.names(cx));
    run.press(cx, "ctrl-a");
    run.type_text(cx, "# token: x\nsecret: \"\"  # none\npassword: \"\"\n");
    assert!(!run.shows(cx, WARNING), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_file_that_has_only_the_raw_view(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.kind = ServerKind::Arclight);
    backend.put_file(
        OAK,
        "arclight.conf",
        "async {\n  api-token = \"tulip\"\n}\n",
    );
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Arclight");

    assert!(run.has(cx, "원문"), "{:?}", run.names(cx));
    assert!(!run.has(cx, "목록으로 보기"));
    assert!(run.shows(cx, "이 파일에는 비밀번호가 들어 있을 수 있습니다"));
    assert!(run.shows(cx, COUNT_NONE));
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# mine\n");
    run.click(cx, "저장");
    assert_eq!(
        run.text_of(OAK, "arclight.conf"),
        "# mine\nasync {\n  api-token = \"tulip\"\n}\n"
    );
}

#[gpui_kit::test]
fn a_toml_file_keeps_the_kinds_of_its_values(cx: &mut TestAppContext) {
    const FML: &str = "config/fml.toml";
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.kind = ServerKind::Forge);
    backend.put_file(OAK, FML, "# How many.\nthreads = 1\nname = \"a\"\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "FML");

    assert!(run.shows(cx, "How many."), "{:?}", run.names(cx));
    run.fill(cx, "threads", "many");
    assert!(run.shows(cx, "정수를 적으세요"), "{:?}", run.names(cx));
    assert!(run.disabled(cx, "저장"));
    run.fill(cx, "threads", "4");
    run.fill(cx, "name", "5");
    run.click(cx, "저장");
    assert_eq!(
        run.saves(OAK),
        [(
            FML.to_string(),
            vec![
                (path(&["threads"]), Value::Int(4)),
                (path(&["name"]), text("5"))
            ]
        )]
    );
    assert_eq!(
        run.text_of(OAK, FML),
        "# How many.\nthreads = 4\nname = \"5\"\n"
    );
}

// Search

#[gpui_kit::test]
fn search_finds_the_entries_of_every_file(cx: &mut TestAppContext) {
    const ELSEWHERE: &str = "원문 보기에서 고치는 중입니다";
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    // Open as text, with no change there: as for any other.
    run.fill(cx, "설정 찾기", "enable-player-collisions");
    assert!(run.checked(cx, "enable-player-collisions"));
    assert!(!run.shows(cx, ELSEWHERE));
    run.click(cx, "enable-player-collisions");
    assert!(run.shows(cx, &count(1)));
    run.press(cx, "ctrl-s");
    assert_eq!(run.saves(OAK).len(), 1);
    assert!(run.raw_saves(OAK).is_empty());

    // With changes in the text, the entry is named and leads there.
    run.fill(cx, "설정 찾기", "");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# mine\n");
    run.fill(cx, "설정 찾기", "enable-player-collisions");
    assert!(run.shows(cx, ELSEWHERE), "{:?}", run.names(cx));
    assert!(!run.has(cx, "enable-player-collisions"));
    run.click(cx, "enable-player-collisions 원문 보기");
    assert!(run.has(cx, "원문"));
    assert!(run.shows(cx, &count(1)));
}

// Java

#[gpui_kit::test]
fn a_newer_choice_voids_the_java_that_is_asked(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    let ask = |run: &Run, cx: &mut TestAppContext| {
        run.backend.hold_probes();
        run.click(cx, "Java");
        run.click(cx, "이 PC의 Java 고르기");
        run.pick(cx, r"D:\jdk\bin\java.exe");
    };

    ask(&run, cx);
    run.click(cx, "Java");
    run.click(cx, "Adoptium");
    run.backend.release_probes();
    cx.run_until_parked();
    assert_eq!(run.value(cx, "Java"), "Adoptium");

    // A second question for a file that is given up chooses nothing.
    ask(&run, cx);
    run.click(cx, "Java");
    run.click(cx, "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(|_: &PathPromptOptions| None);
    run.backend.release_probes();
    cx.run_until_parked();
    assert_eq!(run.value(cx, "Java"), "이 PC의 Java (Java 25)");

    // Also one that is too old says nothing any more.
    run.backend.set_probed_java(Some(8));
    ask(&run, cx);
    run.click(cx, "되돌리기");
    run.backend.release_probes();
    cx.run_until_parked();
    assert!(!run.shows(cx, "고른 파일은"), "{:?}", run.names(cx));

    // Another server, and back.
    run.backend.set_probed_java(Some(25));
    ask(&run, cx);
    run.select(cx, BUILD);
    run.select(cx, OAK);
    run.backend.release_probes();
    cx.run_until_parked();
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    assert_eq!(run.value(cx, "Java"), "자동 (Mojang, Java 25)");
    assert!(run.shows(cx, COUNT_NONE));
}

#[gpui_kit::test]
fn a_huge_memory_does_not_break_the_page(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.memory_mb = u32::MAX - 100);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    assert!(run.shows(cx, "이 PC는 16 GB입니다"), "{:?}", run.names(cx));
}

// The settings of the app

#[gpui_kit::test]
fn the_last_folder_chosen_wins(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.set_folder_check(
        r"D:\locked",
        ParentFolder {
            writable: false,
            one_drive: false,
            own: false,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    let run = launch(cx, backend);
    run.click(cx, "구동기 설정");
    for older in [r"D:\older", r"D:\locked"] {
        run.backend.hold_check(older);
        run.click(cx, "만들 폴더 바꾸기");
        run.pick(cx, older);
        run.click(cx, "만들 폴더 바꾸기");
        run.pick(cx, r"D:\newer");
        run.backend.release_check(older);
        cx.run_until_parked();

        assert_eq!(
            run.backend.settings_now().servers_dir,
            Path::new(r"D:\newer"),
            "{older}"
        );
        assert!(!run.shows(cx, "이 폴더에는 쓸 수 없습니다"), "{older}");
    }
}

#[gpui_kit::test]
fn a_write_that_fails_puts_back_only_its_own_field(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    run.backend.hold_saves();
    run.backend.fail_next_settings_save(Error::Io {
        path: PathBuf::new(),
        source: std::io::ErrorKind::PermissionDenied.into(),
    });
    run.click(cx, "서버도 함께 끄기");
    run.click(cx, "Adoptium");
    run.backend.release_saves();
    cx.run_until_parked();

    run.answer(cx, "닫기");
    assert!(run.checked(cx, "백그라운드에서 계속 실행"));
    assert!(run.checked(cx, "Adoptium"));
    let kept = run.backend.settings_now();
    assert_eq!(kept.close, CloseBehavior::Background);
    assert_eq!(kept.java_vendor, JavaVendor::Adoptium);
}

#[gpui_kit::test]
fn a_folder_is_asked_about_once_while_the_answer_waits(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    let dir = backend.settings_now().servers_dir;
    backend.hold_check(dir.clone());
    let run = launch(cx, backend);
    run.click(cx, "구동기 설정");
    for _ in 0..3 {
        run.set_state(cx, OAK, running());
        run.set_state(cx, OAK, RunState::Stopped);
    }
    assert_eq!(run.backend.checked_folders(), std::slice::from_ref(&dir));
    run.backend.release_check(dir);
    cx.run_until_parked();
    assert_eq!(run.backend.checked_folders().len(), 1);
}

#[gpui_kit::test]
fn the_raw_view_opened_during_a_save_takes_nothing_back(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    // The text is read before the file is written, and arrives first.
    run.backend.hold_config_reads();
    run.click(cx, "원문 보기");
    run.backend.hold_config_reads();
    run.click(cx, "저장");
    run.backend.release_config_reads();
    cx.run_until_parked();
    run.backend.release_config_reads();
    cx.run_until_parked();

    assert!(run.text_of(OAK, PROPERTIES).contains("max-players=30"));
    assert!(!run.has(cx, "원문"), "what was asked before the save");
    assert!(run.shows(cx, CHANGING), "{:?}", run.names(cx));
    assert!(run.shows(cx, "저장했습니다"), "{:?}", run.names(cx));
    run.click(cx, "원문 보기");
    assert!(run.value(cx, "원문").contains("max-players=30"));
    assert!(!run.shows(cx, CHANGING), "{:?}", run.names(cx));
    run.click(cx, "목록으로 보기");
    assert_eq!(run.value(cx, "최대 인원"), "30");
    assert!(run.shows(cx, COUNT_NONE) || run.shows(cx, "저장했습니다"));
}

#[gpui_kit::test]
fn a_gone_file_that_is_back_is_a_file_again(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# mine\n");
    run.backend.remove_file(OAK, GLOBAL);
    run.set_state(cx, OAK, running());
    run.backend.put_file(OAK, GLOBAL, "a: 2\n");
    run.click(cx, RECHECK);

    assert!(!run.shows(cx, "파일이 없어졌습니다"), "{:?}", run.names(cx));
    assert!(run.value(cx, "원문").starts_with("# mine\n"));
    // It can be saved again, over what is there by now only after a new read.
    run.click(cx, "저장");
    assert!(run.has(cx, "새로 불러오기"));
    assert_eq!(run.text_of(OAK, GLOBAL), "a: 2\n");
}

// Drafts and saves, once more

#[gpui_kit::test]
fn a_draft_that_equals_what_was_just_read_outlives_the_save(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    let with = |players: &str| {
        let text = run.text_of(OAK, PROPERTIES);
        let now = text
            .lines()
            .find(|line| line.starts_with("max-players="))
            .unwrap();
        text.replace(now, &format!("max-players={players}"))
    };
    // 30 is being saved; 40 was written outside, and 40 is typed before the
    // read that finds it returns.
    run.fill(cx, "최대 인원", "30");
    run.backend.put_file(OAK, PROPERTIES, &with("40"));
    run.backend.hold_config_reads();
    run.click(cx, "저장");
    run.fill(cx, "최대 인원", "40");
    run.click(cx, "현황");
    run.backend.release_config_reads();
    cx.run_until_parked();

    assert!(run.text_of(OAK, PROPERTIES).contains("max-players=30"));
    assert_eq!(run.page(cx), Page::Settings);
    assert_eq!(run.value(cx, "최대 인원"), "40");
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));

    // The same when the read has arrived before it is typed.
    run.fill(cx, "최대 인원", "31");
    run.backend.put_file(OAK, PROPERTIES, &with("41"));
    run.backend.hold_config_saves();
    run.click(cx, "저장");
    run.fill(cx, "최대 인원", "41");
    run.backend.release_config_saves();
    cx.run_until_parked();

    assert!(run.text_of(OAK, PROPERTIES).contains("max-players=31"));
    assert_eq!(run.value(cx, "최대 인원"), "41");
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_text_typed_back_during_a_save_is_not_read_over(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# one\n");
    run.backend.hold_config_saves();
    run.press(cx, "ctrl-s");
    for _ in 0..6 {
        run.press(cx, "backspace");
    }
    // The files are read again while the save is under way.
    run.set_state(cx, OAK, running());
    run.backend.release_config_saves();
    cx.run_until_parked();

    assert!(run.text_of(OAK, GLOBAL).starts_with("# one\n"));
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
    run.click(cx, "원문");
    run.press(cx, "ctrl-s");
    assert!(!run.text_of(OAK, GLOBAL).starts_with("# one\n"));
}

#[gpui_kit::test]
fn a_refresh_before_the_first_write_cannot_settle_a_two_file_save(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, PROPERTIES, "max-players=20\n");
    backend.put_file(OAK, GLOBAL, "rate: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.fill(cx, "rate", "2");
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");

    // The save's first read and the refresh capture their values before the write.
    run.backend.hold_config_reads();
    run.click(cx, "저장");
    run.backend.put_file(OAK, PROPERTIES, "max-players=40\n");
    run.fill(cx, "최대 인원", "40");
    run.click(cx, "현황");
    run.backend.hold_config_reads();
    run.set_state(cx, OAK, running());

    // The first write is done, but the second file is still being read for save.
    run.backend.release_config_reads();
    cx.run_until_parked();
    assert_eq!(run.text_of(OAK, PROPERTIES), "max-players=30\n");
    assert_eq!(run.text_of(OAK, GLOBAL), "rate: 1\n");
    run.backend.hold_config_saves();
    run.backend.release_config_reads();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Settings);
    assert_eq!(run.text_of(OAK, GLOBAL), "rate: 2\n");

    // Even a leave that is already waiting must see the post-save comparison.
    run.backend.hold_config_reads();
    run.backend.release_config_saves();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Settings);
    run.backend.release_config_reads();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Settings);
    assert_eq!(run.value(cx, "최대 인원"), "40");
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_draft_is_what_the_file_holds_only_if_the_kind_is_too(cx: &mut TestAppContext) {
    const FML: &str = "config/fml.toml";
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.kind = ServerKind::Forge);
    backend.put_file(OAK, FML, "name = \"a\"\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "FML");
    run.fill(cx, "name", "5");
    run.backend.put_file(OAK, FML, "name = 5\n");
    run.click(cx, "저장");

    assert_eq!(run.saves(OAK), []);
    assert_eq!(run.text_of(OAK, FML), "name = 5\n");
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
    assert!(
        run.shows(cx, "값의 종류가 달라졌습니다"),
        "{:?}",
        run.names(cx)
    );
    assert!(run.shows(cx, "'FML' 설정을 저장하지 못했습니다"));
}

#[gpui_kit::test]
fn a_numeric_draft_is_not_sent_as_a_list(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "feature: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.fill(cx, "feature", "5");
    run.backend.put_file(OAK, GLOBAL, "feature: [old]\n");
    run.click(cx, "저장");

    assert_eq!(run.saves(OAK), []);
    assert_eq!(run.text_of(OAK, GLOBAL), "feature: [old]\n");
    assert_eq!(run.value(cx, "feature"), "5");
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
    assert!(run.shows(cx, "값의 종류가 달라졌습니다"));
    assert!(run.shows(cx, "'Paper 전체' 설정을 저장하지 못했습니다"));
}

#[gpui_kit::test]
fn an_entry_that_is_gone_keeps_its_draft(cx: &mut TestAppContext) {
    const TEXT: &str = "motd=a\ncustom=abc\n";
    let backend = stopped_demo();
    backend.put_file(OAK, PROPERTIES, TEXT);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, MORE);
    run.fill(cx, "custom", "def");
    // The whole file goes, and is read as its defaults.
    run.backend.remove_file(OAK, PROPERTIES);
    run.set_state(cx, OAK, running());

    assert!(run.shows(cx, UNSAVABLE_ONE), "{:?}", run.names(cx));
    assert!(
        run.shows(cx, "파일에 없는 항목입니다"),
        "{:?}",
        run.names(cx)
    );
    run.click(cx, "custom 내 내용 복사");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("custom=def"));
    // Saving does not add it, and says so.
    run.press(cx, "ctrl-s");
    assert_eq!(run.saves(OAK), []);
    assert_eq!(run.backend.file_text(OAK, PROPERTIES), None);
    assert!(
        run.shows(cx, "'custom' 항목은 파일에 없어 저장하지 않았습니다"),
        "{:?}",
        run.names(cx)
    );

    // It comes back: the draft is its field's again.
    run.backend.put_file(OAK, PROPERTIES, TEXT);
    run.set_state(cx, OAK, RunState::Stopped);
    run.set_state(cx, OAK, running());
    run.click(cx, MORE);
    assert_eq!(run.value(cx, "custom"), "def");
    assert!(run.shows(cx, &count(1)));

    run.backend.remove_file(OAK, PROPERTIES);
    run.set_state(cx, OAK, RunState::Stopped);
    run.set_state(cx, OAK, running());
    run.click(cx, "custom 버리기");
    assert!(run.shows(cx, COUNT_NONE), "{:?}", run.names(cx));
    assert!(!run.has(cx, "custom 버리기"));
}

#[gpui_kit::test]
fn the_warning_reads_the_text_as_its_format(cx: &mut TestAppContext) {
    const WARNING: &str = "이 파일에는 비밀번호가 들어 있습니다";
    const FML: &str = "config/fml.toml";
    let raw = |cx: &mut TestAppContext, kind: ServerKind, path: &str, tab: &str, text: &str| {
        let backend = stopped_demo();
        backend.change_config(OAK, |config| config.kind = kind);
        backend.put_file(OAK, path, text);
        let run = launch(cx, backend);
        run.click(cx, "설정");
        run.click(cx, tab);
        if path != "arclight.conf" {
            run.click(cx, "원문 보기");
        }
        assert!(run.has(cx, "원문"), "{text}");
        run
    };
    // In a properties file a `#` after the key is part of the value.
    let run = raw(
        cx,
        ServerKind::Paper,
        PROPERTIES,
        MORE,
        "rcon.password=#value\n",
    );
    assert!(run.shows(cx, WARNING), "{:?}", run.names(cx));

    let toml = "password = \"\"\"value\"\"\"\n";
    let run = raw(cx, ServerKind::Forge, FML, "FML", toml);
    assert!(run.shows(cx, WARNING), "{:?}", run.names(cx));
    let run = raw(cx, ServerKind::Forge, FML, "FML", "password = \"\"\n");
    assert!(!run.shows(cx, WARNING), "{:?}", run.names(cx));

    let toml = "[[password]]\nvalue = \"x\"\n";
    let run = raw(cx, ServerKind::Forge, FML, "FML", toml);
    assert!(run.shows(cx, WARNING), "{:?}", run.names(cx));

    // A text that cannot be understood: a line mentioning a secret is enough.
    const POSSIBLE: &str = "이 파일에는 비밀번호가 들어 있을 수 있습니다";
    let run = raw(cx, ServerKind::Paper, GLOBAL, "Paper 전체", "secret: ''\n");
    assert!(!run.shows(cx, WARNING));
    run.click(cx, "원문");
    run.press(cx, "ctrl-end");
    run.type_text(cx, "- a\n");
    assert!(run.shows(cx, POSSIBLE), "{:?}", run.names(cx));
    assert!(!run.shows(cx, WARNING));

    // And so for a kind of file that is never read.
    let text = "api-token = \"\"\n";
    let run = raw(cx, ServerKind::Arclight, "arclight.conf", "Arclight", text);
    assert!(run.shows(cx, POSSIBLE), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_raw_warning_is_tentative_even_for_a_secret_name_in_a_value(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.kind = ServerKind::Arclight);
    backend.put_file(OAK, "arclight.conf", "motd = \"token=a\"\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Arclight");
    assert!(run.shows(cx, "이 파일에는 비밀번호가 들어 있을 수 있습니다"));
    assert!(!run.shows(cx, "이 파일에는 비밀번호가 들어 있습니다"));
}

#[gpui_kit::test]
fn a_java_picked_later_beats_the_answer_about_an_earlier_one(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    run.backend.hold_probes();
    run.click(cx, "Java");
    run.click(cx, "이 PC의 Java 고르기");
    run.pick(cx, r"D:\first\bin\java.exe");
    // The second dialog is open when the first answer comes.
    run.click(cx, "Java");
    run.click(cx, "이 PC의 Java 고르기");
    run.backend.release_probes();
    cx.run_until_parked();
    run.pick(cx, r"D:\second\bin\java.exe");
    run.click(cx, "저장");

    assert_eq!(
        run.backend.config_of(OAK).java,
        JavaChoice::Custom {
            path: PathBuf::from(r"D:\second\bin\java.exe")
        }
    );
}

#[gpui_kit::test]
fn an_answer_counts_only_for_the_newest_check_of_a_folder(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    let first = backend.settings_now().servers_dir;
    let dir = first.display().to_string();
    backend.hold_check(first.clone());
    let run = launch(cx, backend);
    // The first check of the folder waits.
    run.click(cx, "구동기 설정");
    // By now it cannot be written to, and the next check of it waits too.
    run.backend.set_folder_check(
        &dir,
        ParentFolder {
            writable: false,
            one_drive: false,
            own: false,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    run.backend.hold_check(first.clone());
    // Another folder is taken and the write of it fails: back to the first.
    run.backend.fail_next_settings_save(Error::Io {
        path: PathBuf::new(),
        source: std::io::ErrorKind::PermissionDenied.into(),
    });
    run.click(cx, "만들 폴더 바꾸기");
    run.pick(cx, r"D:\other");
    run.answer(cx, "닫기");
    assert_eq!(run.backend.checked_folders().len(), 3);
    run.backend.release_check(first.clone());
    cx.run_until_parked();
    run.backend.release_check(first);
    cx.run_until_parked();

    assert!(
        run.shows(cx, "이 폴더에는 쓸 수 없습니다"),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn a_visit_does_not_show_what_became_of_an_earlier_save(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    for (players, fails) in [("30", false), ("31", true)] {
        run.fill(cx, "최대 인원", players);
        if fails {
            run.backend.fail_next_save(
                OAK,
                PROPERTIES,
                Error::Io {
                    path: PathBuf::from(PROPERTIES),
                    source: std::io::ErrorKind::PermissionDenied.into(),
                },
            );
        }
        run.backend.hold_config_saves();
        run.click(cx, "저장");
        run.switch(cx, BUILD);
        run.switch(cx, OAK);
        run.click(cx, "설정");
        run.backend.release_config_saves();
        cx.run_until_parked();

        assert!(run.shows(cx, "'참나무 마을'의 설정"), "{:?}", run.names(cx));
        run.answer(cx, "닫기");
        assert!(!run.shows(cx, "저장했습니다"), "{:?}", run.names(cx));
        assert!(!run.shows(cx, "저장하지 못했습니다"), "{:?}", run.names(cx));
        run.click(cx, COMMON);
    }
}

// What the check of the screens found

const FML: &str = "config/fml.toml";
const UNSAVABLE_ONE: &str = "저장할 수 없는 항목 1개";
const FIXED: &str = "서버가 쓰는 값이라 바꿀 수 없습니다";
const RECHECK: &str = "다시 확인";
const AFTER_SAVE: &str = "저장이 끝나면 열 수 있습니다";
const CHANGING: &str = "파일이 바뀌는 중이라 열지 못했습니다. 다시 눌러 주세요";
const NOT_FOUND: &str = "필요한 파일이나 폴더를 찾을 수 없습니다";
const WHOLE: &str = "이 항목이 정수로 바뀌었습니다. 정수를 적으세요";
const TOO_LARGE: &str = "이 항목에는 너무 큰 수입니다";

fn has_thumb(run: &Run, cx: &mut TestAppContext, id: &'static str) -> bool {
    run.step(cx, |window, _| common::has_thumb(window, id))
}

fn resize(run: &Run, cx: &mut TestAppContext, width: f32, height: f32) {
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
    cx.run_until_parked();
}

/// The names of the tabs that are shown as chosen.
fn chosen_tabs(run: &Run, cx: &mut TestAppContext) -> Vec<String> {
    run.step(cx, |window, _| {
        window
            .find_all_by_role(Role::Tab)
            .iter()
            .filter(|tab| tab.selected() == Some(true))
            .filter_map(|tab| tab.label().map(str::to_string))
            .collect()
    })
}

fn click_tab(run: &Run, cx: &mut TestAppContext, name: &str) {
    run.step(cx, |window, cx| {
        let tab = window
            .find_all_by_role(Role::Tab)
            .into_iter()
            .find(|tab| tab.label() == Some(name))
            .unwrap_or_else(|| panic!("no tab is called {name}"));
        let at = tab.bounds().center();
        click_at(window, at, cx);
    });
}

#[gpui_kit::test]
fn a_tab_longer_than_its_card_has_a_scroll_bar(cx: &mut TestAppContext) {
    let run = settings(cx);
    resize(&run, cx, 940., 600.);
    run.click(cx, START);
    assert!(has_thumb(&run, cx, "run-card"), "the page of the start");
    run.click(cx, COMMON);
    assert!(has_thumb(&run, cx, "settings-card"), "a long file");
    run.click(cx, "명령어");
    assert!(!has_thumb(&run, cx, "settings-card"), "a short one");
}

#[gpui_kit::test]
fn app_settings_longer_than_the_page_have_a_scroll_bar(cx: &mut TestAppContext) {
    let run = launch(cx, stopped_demo());
    resize(&run, cx, 940., 600.);
    run.click(cx, "구동기 설정");
    assert!(has_thumb(&run, cx, "app-settings-page"));
    resize(&run, cx, 1100., 1600.);
    assert!(!has_thumb(&run, cx, "app-settings-page"));
}

#[gpui_kit::test]
fn the_bar_counts_only_what_can_be_saved(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, PROPERTIES, "motd=a\ncustom=abc\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, MORE);
    run.fill(cx, "custom", "def");
    run.backend.put_file(OAK, PROPERTIES, "motd=a\n");
    run.set_state(cx, OAK, running());

    // Only what is gone is left.
    assert!(run.shows(cx, UNSAVABLE_ONE), "{:?}", run.names(cx));
    assert!(!run.shows(cx, "바꾼 항목"), "{:?}", run.names(cx));
    assert!(run.disabled(cx, "저장"));
    assert!(!run.disabled(cx, "되돌리기"));
    // Leaving would lose it, so it still asks.
    run.click(cx, "현황");
    assert!(run.shows(cx, "저장하지 않은 항목이 1개 있습니다"));
    run.answer(cx, "계속 고치기");

    // Both.
    run.fill(cx, "서버 소개 문구", "b");
    let both = format!("{}. {UNSAVABLE_ONE}", count(1));
    assert!(run.shows(cx, &both), "{:?}", run.names(cx));
    assert!(!run.disabled(cx, "저장"));
    run.click(cx, "저장");
    assert_eq!(run.text_of(OAK, PROPERTIES), "motd=b\n");
    assert!(run.shows(cx, UNSAVABLE_ONE), "{:?}", run.names(cx));
    assert!(run.disabled(cx, "저장"));
}

#[gpui_kit::test]
fn the_text_and_the_entries_of_a_gone_file_cannot_be_saved(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# mine\n");
    run.backend.remove_file(OAK, GLOBAL);
    run.set_state(cx, OAK, running());
    assert!(run.shows(cx, UNSAVABLE_ONE), "{:?}", run.names(cx));
    assert!(run.disabled(cx, "저장"));
}

#[gpui_kit::test]
fn a_wrong_value_of_a_gone_file_does_not_hold_the_others_back(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "rate: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.fill(cx, "rate", "");
    assert!(run.disabled(cx, "저장"));
    run.backend.remove_file(OAK, GLOBAL);
    run.set_state(cx, OAK, running());
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");

    assert!(!run.disabled(cx, "저장"));
    run.click(cx, "저장");
    assert!(run.text_of(OAK, PROPERTIES).contains("max-players=30"));
}

#[gpui_kit::test]
fn nothing_is_chosen_while_a_search_is_shown(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    assert_eq!(chosen_tabs(&run, cx), [COMMON]);
    run.fill(cx, "설정 찾기", "spawn");
    assert_eq!(chosen_tabs(&run, cx), Vec::<String>::new());

    // The one that was open before the search, too.
    click_tab(&run, cx, COMMON);
    assert_eq!(run.value(cx, "설정 찾기"), "");
    assert_eq!(chosen_tabs(&run, cx), [COMMON]);

    run.fill(cx, "설정 찾기", "spawn");
    click_tab(&run, cx, "서버 실행");
    assert_eq!(run.value(cx, "설정 찾기"), "");
    assert_eq!(chosen_tabs(&run, cx), ["서버 실행"]);
}

#[gpui_kit::test]
fn the_version_of_a_file_is_shown_but_not_changed(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(
        OAK,
        "spigot.yml",
        "config-version: 12\nsettings:\n  config-version: 3\n",
    );
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Spigot");
    assert!(run.shows(cx, FIXED), "{:?}", run.names(cx));
    assert!(run.has(cx, "12"), "{:?}", run.names(cx));
    assert!(!run.has(cx, "config-version (config-version)"));
    // Only the version of the file: what a part of it says is another thing.
    assert_eq!(run.value(cx, "config-version (settings)"), "3");

    run.click(cx, "Paper 전체");
    assert!(run.shows(cx, FIXED));
    assert!(run.has(cx, "31"));
    assert!(!run.has(cx, "_version"), "no field");
    // As text it is as any other.
    run.click(cx, "원문 보기");
    assert!(run.value(cx, "원문").contains("_version: 31"));
}

#[gpui_kit::test]
fn tab_passes_over_an_entry_that_cannot_be_changed(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    let first = "player-max-chunk-generate-rate";
    run.click(cx, first);
    assert!(run.focused(cx, first));
    run.press(cx, "shift-tab");
    assert!(!run.focused(cx, first), "it is not stuck");
}

#[gpui_kit::test]
fn a_whole_number_the_server_rewrites_as_a_decimal_is_saved(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "rate: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.fill(cx, "rate", "5");
    run.backend.put_file(OAK, GLOBAL, "rate: 1.0\n");
    run.click(cx, "저장");

    // A decimal stays one in the file.
    assert_eq!(run.text_of(OAK, GLOBAL), "rate: 5.0\n");
    assert!(run.shows(cx, "저장했습니다"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn the_same_in_a_toml_file(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.kind = ServerKind::Forge);
    backend.put_file(OAK, FML, "n = 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "FML");
    run.fill(cx, "n", "5");
    run.backend.put_file(OAK, FML, "n = 1.0\n");
    run.click(cx, "저장");

    assert_eq!(run.text_of(OAK, FML), "n = 5.0\n");
}

/// Holds the next reading of a file back, and no later one.
fn hold_one_read(run: &Run, cx: &mut TestAppContext, ask: impl FnOnce(&mut TestAppContext)) {
    run.backend.hold_config_reads();
    ask(cx);
    run.backend.pass_config_reads();
}

fn release_read(run: &Run, cx: &mut TestAppContext) {
    run.backend.release_config_reads();
    cx.run_until_parked();
}

// A text is read only while nothing writes, and counts only if nothing did

#[gpui_kit::test]
fn no_text_is_asked_for_while_the_server_is_saved(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "a: 1\nb:\n  deep:\n    - x: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.fill(cx, "a", "2");
    run.backend.hold_config_saves();
    run.click(cx, "저장");

    for name in ["원문 보기", "deep 원문 보기"] {
        assert!(run.disabled(cx, name), "{name}");
        assert_eq!(run.description(cx, name), AFTER_SAVE, "{name}");
    }
    run.backend.release_config_saves();
    cx.run_until_parked();
    for name in ["원문 보기", "deep 원문 보기"] {
        assert!(!run.disabled(cx, name), "{name}");
    }
}

#[gpui_kit::test]
fn nothing_is_read_anew_while_the_server_is_saved(cx: &mut TestAppContext) {
    let run = in_conflict(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    run.backend.hold_config_saves();
    run.click(cx, "저장");
    run.click(cx, "Paper 전체");

    assert!(run.disabled(cx, "새로 불러오기"));
    assert_eq!(run.description(cx, "새로 불러오기"), AFTER_SAVE);
    run.backend.release_config_saves();
    cx.run_until_parked();
    assert!(!run.disabled(cx, "새로 불러오기"));
}

#[gpui_kit::test]
fn a_text_read_over_a_save_takes_no_draft(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    hold_one_read(&run, cx, |cx| run.click(cx, "원문 보기"));
    run.click(cx, "저장");
    // Back to what the file held when the text was asked for.
    run.fill(cx, "최대 인원", "20");
    release_read(&run, cx);

    assert!(!run.has(cx, "원문"));
    assert_eq!(run.value(cx, "최대 인원"), "20");
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_save_that_failed_voids_a_text_that_was_asked_for(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    hold_one_read(&run, cx, |cx| run.click(cx, "원문 보기"));
    let error = Error::Io {
        path: PathBuf::from(PROPERTIES),
        source: std::io::ErrorKind::PermissionDenied.into(),
    };
    run.backend.fail_next_save(OAK, PROPERTIES, error);
    run.click(cx, "저장");
    assert!(run.shows(cx, "'게임' 설정을 저장하지 못했습니다"));
    release_read(&run, cx);

    assert!(!run.has(cx, "원문"));
    assert!(run.shows(cx, CHANGING), "{:?}", run.names(cx));
    assert_eq!(run.value(cx, "최대 인원"), "30");
    run.click(cx, "원문 보기");
    assert!(run.value(cx, "원문").contains("max-players=30"));
}

#[gpui_kit::test]
fn what_is_typed_before_the_text_arrives_is_in_it(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    hold_one_read(&run, cx, |cx| run.click(cx, "원문 보기"));
    run.fill(cx, "최대 인원", "30");
    release_read(&run, cx);

    assert!(run.value(cx, "원문").contains("max-players=30"));
}

#[gpui_kit::test]
fn a_text_that_cannot_hold_what_was_typed_meanwhile_is_said_so(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    hold_one_read(&run, cx, |cx| run.click(cx, "원문 보기"));
    run.fill(cx, "최대 인원", "");
    release_read(&run, cx);

    assert!(!run.has(cx, "원문"));
    assert!(run.shows(cx, "원문에 옮길 수 없어"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_text_asked_for_on_another_stay_at_the_server_is_dropped(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    hold_one_read(&run, cx, |cx| run.click(cx, "원문 보기"));
    run.switch(cx, BUILD);
    run.switch(cx, OAK);
    release_read(&run, cx);

    assert!(!run.has(cx, "원문"));
    assert!(!run.shows(cx, CHANGING), "{:?}", run.names(cx));
    run.click(cx, "Paper 전체");
    assert!(!run.has(cx, "원문"), "not opened behind the back");
}

#[gpui_kit::test]
fn a_leave_drops_the_text_that_was_asked_for(cx: &mut TestAppContext) {
    for answer in ["저장", "버리기"] {
        let run = settings(cx);
        run.click(cx, COMMON);
        run.fill(cx, "최대 인원", "30");
        hold_one_read(&run, cx, |cx| run.click(cx, "원문 보기"));
        run.click(cx, "현황");
        run.answer(cx, answer);
        assert_eq!(run.page(cx), Page::Overview, "{answer}");
        release_read(&run, cx);

        assert_eq!(run.page(cx), Page::Overview, "{answer}");
        run.click(cx, "설정");
        run.click(cx, COMMON);
        assert!(!run.has(cx, "원문"), "{answer}");
        assert!(!run.shows(cx, CHANGING), "{answer}: {:?}", run.names(cx));
        run.close_window(cx);
    }
}

#[gpui_kit::test]
fn a_text_takes_no_focus_from_where_the_user_has_gone(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "a:\n  deep:\n    - x: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    hold_one_read(&run, cx, |cx| run.click(cx, "deep 원문 보기"));
    run.click(cx, COMMON);
    run.click(cx, "최대 인원");
    release_read(&run, cx);

    assert!(run.focused(cx, "최대 인원"));
    assert!(!run.shows(cx, CHANGING), "{:?}", run.names(cx));
    run.click(cx, "Paper 전체");
    assert!(!run.has(cx, "원문"));
}

#[gpui_kit::test]
fn a_file_removed_while_its_text_is_read_is_said_to_be_gone(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    hold_one_read(&run, cx, |cx| run.click(cx, "원문 보기"));
    run.backend.remove_file(OAK, GLOBAL);
    run.set_state(cx, OAK, running());
    release_read(&run, cx);

    assert!(!run.has(cx, "원문"));
    assert!(
        run.shows(cx, "'Paper 전체' 파일이 없어졌습니다"),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn a_text_that_cannot_be_read_is_said_so_once(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.backend.remove_file(OAK, GLOBAL);
    run.click(cx, "원문 보기");
    run.click(cx, "원문 보기");

    assert!(!run.has(cx, "원문"));
    let said = run.names(cx);
    let said = said.iter().filter(|name| name.contains(NOT_FOUND)).count();
    assert_eq!(said, 1, "{:?}", run.names(cx));
}

/// The text of a file, typed in, that the server has written over meanwhile.
fn in_conflict(cx: &mut TestAppContext) -> Run {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "a: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# mine\n");
    run.backend.put_file(OAK, GLOBAL, "a: 2\n");
    run.click(cx, "저장");
    run
}

#[gpui_kit::test]
fn a_reload_asked_before_a_save_is_dropped(cx: &mut TestAppContext) {
    let run = in_conflict(cx);
    hold_one_read(&run, cx, |cx| run.click(cx, "새로 불러오기"));
    // The file is as it was again, so that the text can be saved over it.
    run.backend.put_file(OAK, GLOBAL, "a: 1\n");
    run.click(cx, "저장");
    assert_eq!(run.text_of(OAK, GLOBAL), "# mine\na: 1\n");
    release_read(&run, cx);

    assert_eq!(run.value(cx, "원문"), "# mine\na: 1\n");
    assert!(run.shows(cx, CHANGING), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn the_newer_of_two_reloads_is_the_one_that_counts(cx: &mut TestAppContext) {
    let run = in_conflict(cx);
    run.backend.hold_config_reads();
    run.click(cx, "새로 불러오기");
    run.backend.put_file(OAK, GLOBAL, "a: 3\n");
    run.backend.hold_config_reads();
    run.click(cx, "새로 불러오기");
    run.backend.pass_config_reads();

    release_read(&run, cx);
    assert_eq!(run.value(cx, "원문"), "# mine\na: 1\n", "the older one");
    assert!(!run.shows(cx, CHANGING), "{:?}", run.names(cx));
    release_read(&run, cx);
    assert_eq!(run.value(cx, "원문"), "a: 3\n");
}

#[gpui_kit::test]
fn what_is_typed_while_a_reload_is_read_stays(cx: &mut TestAppContext) {
    let run = in_conflict(cx);
    hold_one_read(&run, cx, |cx| run.click(cx, "새로 불러오기"));
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# more\n");
    release_read(&run, cx);

    assert_eq!(run.value(cx, "원문"), "# more\n# mine\na: 1\n");
    assert!(run.shows(cx, "그사이 글이 바뀌어"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_reload_takes_a_file_that_was_broken_at_the_last_look(cx: &mut TestAppContext) {
    let run = in_conflict(cx);
    run.backend.put_file(OAK, GLOBAL, "a: [\n");
    run.set_state(cx, OAK, running());
    run.click(cx, "새로 불러오기");
    assert!(run.shows(cx, "형식이 맞지 않습니다"), "{:?}", run.names(cx));
    assert_eq!(run.value(cx, "원문"), "# mine\na: 1\n");

    run.backend.put_file(OAK, GLOBAL, "a: 3\n");
    run.click(cx, "새로 불러오기");
    assert_eq!(run.value(cx, "원문"), "a: 3\n");
    assert!(
        !run.shows(cx, "형식이 맞지 않습니다"),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn both_ways_to_the_text_are_off_for_the_same_reason(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    let file = "n: 1\nm: 1\nb:\n  deep:\n    - x: 1\n";
    backend.put_file(OAK, GLOBAL, file);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    let off = |run: &Run, cx: &mut TestAppContext, why: &str| {
        for name in ["원문 보기", "deep 원문 보기"] {
            assert!(run.disabled(cx, name), "{why}: {name}");
            assert_eq!(run.description(cx, name), why, "{name}");
        }
    };

    run.fill(cx, "n", "");
    off(&run, cx, "값이 맞지 않는 항목을 먼저 고치거나 되돌리세요");
    run.click(cx, "되돌리기");
    assert!(!run.disabled(cx, "deep 원문 보기"));

    run.fill(cx, "m", "2");
    run.backend
        .put_file(OAK, GLOBAL, "n: 1\nb:\n  deep:\n    - x: 1\n");
    run.set_state(cx, OAK, running());
    off(&run, cx, "파일에 없는 항목을 먼저 복사하거나 버리세요");
}

#[gpui_kit::test]
fn a_file_of_text_only_opened_during_a_save_says_why_it_waits(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.kind = ServerKind::Arclight);
    backend.put_file(OAK, "arclight.conf", "a = 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, COMMON);
    run.fill(cx, "최대 인원", "30");
    run.backend.hold_config_saves();
    run.click(cx, "저장");
    run.click(cx, "Arclight");

    assert!(!run.has(cx, "원문"));
    assert!(run.shows(cx, AFTER_SAVE), "{:?}", run.names(cx));
    run.backend.release_config_saves();
    cx.run_until_parked();
    assert!(run.has(cx, "원문"), "{:?}", run.names(cx));
    assert!(!run.shows(cx, AFTER_SAVE), "{:?}", run.names(cx));
}

// The end of a visit ends its readings

#[gpui_kit::test]
fn a_text_asked_for_before_the_user_left_is_not_opened_after_the_return(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    hold_one_read(&run, cx, |cx| run.click(cx, "원문 보기"));
    run.click(cx, "현황");
    run.click(cx, "설정");
    release_read(&run, cx);

    assert!(!run.has(cx, "원문"));
    assert!(!run.shows(cx, CHANGING), "{:?}", run.names(cx));
    assert!(
        run.selected(cx, COMMON),
        "the same section of the same server"
    );
}

fn show(run: &Run, cx: &mut TestAppContext, visibility: WindowVisibility) {
    let window = run.open(cx);
    cx.simulate_window_visibility_change(window, visibility);
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_hidden_window_ends_the_visit(cx: &mut TestAppContext) {
    // The answer comes while the window is hidden, or once it is shown again.
    for while_hidden in [true, false] {
        let run = settings(cx);
        run.click(cx, COMMON);
        hold_one_read(&run, cx, |cx| run.click(cx, "원문 보기"));
        show(&run, cx, WindowVisibility::Hidden);
        if while_hidden {
            release_read(&run, cx);
        }
        show(&run, cx, WindowVisibility::Visible);
        if !while_hidden {
            release_read(&run, cx);
        }

        assert!(!run.has(cx, "원문"), "{while_hidden}");
        assert!(!run.shows(cx, CHANGING), "{:?}", run.names(cx));
        run.close_window(cx);
    }
}

#[gpui_kit::test]
fn a_window_closed_to_the_tray_ends_the_visit(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, COMMON);
    hold_one_read(&run, cx, |cx| run.click(cx, "원문 보기"));
    run.close_window(cx);
    assert!(run.window(cx).is_none(), "it is in the tray");
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    release_read(&run, cx);

    assert!(!run.has(cx, "원문"));
    assert!(!run.shows(cx, CHANGING), "{:?}", run.names(cx));
}

// What is gone can be looked for again

#[gpui_kit::test]
fn the_bar_has_a_way_to_look_again_for_what_is_gone(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, PROPERTIES, "motd=a\ncustom=abc\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, MORE);
    run.fill(cx, "custom", "def");
    assert!(!run.has(cx, RECHECK), "nothing is gone");
    run.backend.put_file(OAK, PROPERTIES, "motd=a\n");
    run.set_state(cx, OAK, running());
    assert!(run.shows(cx, UNSAVABLE_ONE), "{:?}", run.names(cx));

    // Still gone: the draft stays.
    run.click(cx, RECHECK);
    assert!(run.shows(cx, UNSAVABLE_ONE), "{:?}", run.names(cx));

    run.backend
        .put_file(OAK, PROPERTIES, "motd=a\ncustom=abc\n");
    run.click(cx, RECHECK);
    assert!(!run.shows(cx, UNSAVABLE_ONE), "{:?}", run.names(cx));
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
    assert!(!run.has(cx, RECHECK));
    run.click(cx, MORE);
    assert_eq!(run.value(cx, "custom"), "def");
    run.click(cx, "저장");
    assert_eq!(run.text_of(OAK, PROPERTIES), "motd=a\ncustom=def\n");
}

#[gpui_kit::test]
fn the_entries_of_a_file_that_is_back_can_be_saved_again(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "a: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.fill(cx, "a", "2");
    run.backend.remove_file(OAK, GLOBAL);
    run.set_state(cx, OAK, running());
    assert!(run.disabled(cx, "저장"));
    run.backend.put_file(OAK, GLOBAL, "a: 1\n");
    run.click(cx, RECHECK);

    assert_eq!(run.value(cx, "a"), "2");
    run.click(cx, "저장");
    assert_eq!(run.text_of(OAK, GLOBAL), "a: 2\n");
}

// A decimal the server writes as a whole number

/// A Forge server whose FML file holds `text`, on that tab.
fn fml(cx: &mut TestAppContext, text: &str) -> Run {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.kind = ServerKind::Forge);
    backend.put_file(OAK, FML, text);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "FML");
    run
}

#[gpui_kit::test]
fn a_decimal_draft_has_no_place_in_a_toml_entry_that_holds_a_whole_number_now(
    cx: &mut TestAppContext,
) {
    let run = fml(cx, "n = 1.0\nm = 1\n");
    run.fill(cx, "n", "5.5");
    run.backend.put_file(OAK, FML, "n = 1\nm = 1\n");
    run.set_state(cx, OAK, running());

    assert_eq!(run.value(cx, "n"), "5.5");
    assert!(run.shows(cx, WHOLE), "{:?}", run.names(cx));
    assert!(run.shows(cx, UNSAVABLE_ONE), "{:?}", run.names(cx));
    assert!(run.disabled(cx, "저장"));
    assert!(
        !run.has(cx, RECHECK),
        "neither the file nor the entry is gone"
    );

    // It holds nothing else back.
    run.fill(cx, "m", "2");
    let both = format!("{}. {UNSAVABLE_ONE}", count(1));
    assert!(run.shows(cx, &both), "{:?}", run.names(cx));
    run.click(cx, "저장");
    assert_eq!(run.text_of(OAK, FML), "n = 1\nm = 2\n");
    assert_eq!(run.value(cx, "n"), "5.5");
    assert!(run.shows(cx, UNSAVABLE_ONE), "{:?}", run.names(cx));

    // A whole number typed for it is taken.
    run.fill(cx, "n", "7");
    run.click(cx, "저장");
    assert_eq!(run.text_of(OAK, FML), "n = 7\nm = 2\n");
}

#[gpui_kit::test]
fn a_save_that_finds_a_whole_number_sends_no_decimal(cx: &mut TestAppContext) {
    let run = fml(cx, "n = 1.0\n");
    run.fill(cx, "n", "5.");
    run.backend.put_file(OAK, FML, "n = 1\n");
    run.click(cx, "저장");

    assert_eq!(run.saves(OAK), []);
    assert_eq!(run.value(cx, "n"), "5.");
    assert!(run.shows(cx, WHOLE), "{:?}", run.names(cx));
    assert!(run.shows(cx, UNSAVABLE_ONE), "{:?}", run.names(cx));
    assert!(!run.shows(cx, "저장했습니다"));
}

#[gpui_kit::test]
fn a_whole_draft_is_saved_as_a_whole_number(cx: &mut TestAppContext) {
    let run = fml(cx, "n = 1.0\nm = 1.0\n");
    run.fill(cx, "n", "5");
    run.fill(cx, "m", "5.0");
    run.backend.put_file(OAK, FML, "n = 1\nm = 1\n");
    run.click(cx, "저장");

    assert_eq!(run.text_of(OAK, FML), "n = 5\nm = 5\n");
    assert!(run.shows(cx, "저장했습니다"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_yaml_decimal_draft_is_saved_over_a_whole_number(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "rate: 1.0\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.fill(cx, "rate", "5.5");
    run.backend.put_file(OAK, GLOBAL, "rate: 1\n");
    run.click(cx, "저장");

    assert_eq!(run.text_of(OAK, GLOBAL), "rate: 5.5\n");
    assert!(run.shows(cx, "저장했습니다"), "{:?}", run.names(cx));
}

// A whole number a decimal cannot hold

/// One more than 2 to the 53rd, the first a 64-bit float cannot hold.
const TOO_EXACT: &str = "9007199254740993";

#[gpui_kit::test]
fn a_whole_number_a_decimal_would_round_is_not_written(cx: &mut TestAppContext) {
    let run = fml(cx, "n = 1\n");
    run.fill(cx, "n", TOO_EXACT);
    run.backend.put_file(OAK, FML, "n = 1.0\n");
    run.click(cx, "저장");

    assert_eq!(run.saves(OAK), []);
    assert_eq!(run.text_of(OAK, FML), "n = 1.0\n");
    assert_eq!(run.value(cx, "n"), TOO_EXACT);
    assert!(run.shows(cx, TOO_LARGE), "{:?}", run.names(cx));
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn the_same_number_in_a_yaml_file(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "rate: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.fill(cx, "rate", TOO_EXACT);
    run.backend.put_file(OAK, GLOBAL, "rate: 1.0\n");
    run.click(cx, "저장");

    assert_eq!(run.saves(OAK), []);
    assert_eq!(run.text_of(OAK, GLOBAL), "rate: 1.0\n");
    assert_eq!(run.value(cx, "rate"), TOO_EXACT);
    assert!(run.shows(cx, TOO_LARGE), "{:?}", run.names(cx));
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_trailing_point_draft_that_would_round_is_not_written_in_yaml(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "rate: 1.5\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    let typed = format!("{TOO_EXACT}.");
    run.fill(cx, "rate", &typed);
    run.click(cx, "저장");

    assert_eq!(run.text_of(OAK, GLOBAL), "rate: 1.5\n");
    assert_eq!(run.value(cx, "rate"), typed);
    assert!(run.shows(cx, TOO_LARGE), "{:?}", run.names(cx));

    run.fill(cx, "rate", "5.");
    run.click(cx, "저장");
    assert_eq!(run.text_of(OAK, GLOBAL), "rate: 5.\n");
}

#[gpui_kit::test]
fn a_rewrite_between_the_read_and_the_write_is_refused_not_rounded(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, GLOBAL, "rate: 1\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "Paper 전체");
    run.fill(cx, "rate", TOO_EXACT);
    // The save reads a whole number, and writes to what is a decimal by then.
    hold_one_read(&run, cx, |cx| run.click(cx, "저장"));
    run.backend.put_file(OAK, GLOBAL, "rate: 1.5\n");
    release_read(&run, cx);

    assert_eq!(run.text_of(OAK, GLOBAL), "rate: 1.5\n");
    assert_eq!(run.value(cx, "rate"), TOO_EXACT);
    assert!(run.shows(cx, TOO_LARGE), "{:?}", run.names(cx));
    assert!(
        run.shows(cx, "'Paper 전체' 설정을 저장하지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
}

#[gpui_kit::test]
fn the_tabs_and_the_choices_of_app_settings_have_names(cx: &mut TestAppContext) {
    let run = settings(cx);
    let of = |cx: &mut TestAppContext, role: Role| {
        run.step(cx, |window, _| {
            window
                .find_all_by_role(role)
                .iter()
                .map(|group| group.label().unwrap_or_default().to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(of(cx, Role::TabList), ["설정 분류"]);
    run.click(cx, "구동기 설정");
    assert_eq!(of(cx, Role::RadioGroup), ["창을 닫을 때", PACE, "Java"]);
}

// The cards "서버" and "백업" of the app's settings.

const REVIVE: &str = "비정상 종료되면 다시 켜기";
const WITH_WINDOWS: &str = "Windows를 켤 때 구동기도 켜기";
const WITH_WINDOWS_NOTE: &str = "예약은 구동기가 켜져 있어야 동작합니다";
const NOT_SAVED: &str = "설정을 저장하지 못했습니다";
const NOT_READ: &str = "설정을 읽지 못했습니다";

fn refused() -> Error {
    Error::Io {
        path: PathBuf::new(),
        source: std::io::ErrorKind::PermissionDenied.into(),
    }
}

/// The app's settings, on a backend that may have been told what to answer.
fn app_settings(cx: &mut TestAppContext, backend: Rc<DemoBackend>) -> Run {
    let run = launch_with(cx, backend);
    run.click(cx, "구동기 설정");
    run
}

/// Leaves the app's settings and comes back.
fn open_again(run: &Run, cx: &mut TestAppContext) {
    cx.update(|cx| {
        run.model.update(cx, |model, cx| {
            model.open(Page::Overview, cx);
        });
    });
    cx.run_until_parked();
    run.click(cx, "구동기 설정");
}

fn count_of(run: &Run, call: &Call) -> usize {
    run.calls().iter().filter(|other| *other == call).count()
}

#[gpui_kit::test]
fn both_switches_are_in_the_settings_of_the_app(cx: &mut TestAppContext) {
    let backend = Rc::new(DemoBackend::settings_mockup());
    let run = app_settings(cx, backend.clone());
    let headings = run.step(cx, |window, _| {
        window
            .find_all_by_role(Role::Heading)
            .iter()
            .map(|heading| heading.label().unwrap_or_default().to_string())
            .collect::<Vec<_>>()
    });
    let at = |title: &str| headings.iter().position(|heading| heading == title);
    assert_eq!(
        at("서버"),
        at("창을 닫을 때").map(|ix| ix + 1),
        "{headings:?}"
    );
    assert!(run.shows(cx, WITH_WINDOWS_NOTE), "{:?}", run.names(cx));
    assert!(!run.checked(cx, REVIVE));
    assert!(!run.checked(cx, WITH_WINDOWS));

    run.click(cx, REVIVE);
    assert!(run.checked(cx, REVIVE));
    assert!(run.backend.settings_now().restart_after_crash);

    run.click(cx, WITH_WINDOWS);
    assert!(run.checked(cx, WITH_WINDOWS));
    assert_eq!(count_of(&run, &Call::StartWithWindows(true)), 1);

    // Opened anew, both are as they were left.
    let again = app_settings(cx, backend);
    assert!(again.checked(cx, REVIVE));
    assert!(again.checked(cx, WITH_WINDOWS));
    again.click(cx, REVIVE);
    again.click(cx, WITH_WINDOWS);
    assert!(!again.backend.settings_now().restart_after_crash);
    assert_eq!(count_of(&again, &Call::StartWithWindows(false)), 1);
}

#[gpui_kit::test]
fn the_switch_of_windows_cannot_be_used_until_the_answer_is_there(cx: &mut TestAppContext) {
    let backend = Rc::new(DemoBackend::settings_mockup());
    backend.hold_autostart();
    let run = app_settings(cx, backend);
    assert!(run.disabled(cx, WITH_WINDOWS));
    run.click(cx, WITH_WINDOWS);
    assert_eq!(count_of(&run, &Call::StartWithWindows(true)), 0);

    run.backend.release_autostart();
    cx.run_until_parked();
    assert!(!run.disabled(cx, WITH_WINDOWS));
    run.click(cx, WITH_WINDOWS);
    assert_eq!(count_of(&run, &Call::StartWithWindows(true)), 1);
}

#[gpui_kit::test]
fn the_switch_of_windows_cannot_be_used_while_it_is_read_again(cx: &mut TestAppContext) {
    let run = app_settings(cx, Rc::new(DemoBackend::settings_mockup()));
    assert!(!run.checked(cx, WITH_WINDOWS));
    // Changed outside the page while it was away.
    gpui_kit::block_on(run.backend.set_starts_with_windows(true)).unwrap();
    run.backend.hold_autostart();
    open_again(&run, cx);
    assert!(run.disabled(cx, WITH_WINDOWS));
    run.click(cx, WITH_WINDOWS);
    assert_eq!(count_of(&run, &Call::StartWithWindows(false)), 0);

    run.backend.release_autostart();
    cx.run_until_parked();
    assert!(!run.disabled(cx, WITH_WINDOWS));
    assert!(run.checked(cx, WITH_WINDOWS));

    // What a refusal puts back is what was read last.
    run.backend.fail_next_backup(refused());
    run.click(cx, WITH_WINDOWS);
    assert_eq!(count_of(&run, &Call::StartWithWindows(false)), 1);
    run.answer(cx, "닫기");
    assert!(run.checked(cx, WITH_WINDOWS));
}

#[gpui_kit::test]
fn a_switch_that_cannot_be_set_goes_back(cx: &mut TestAppContext) {
    let run = app_settings(cx, Rc::new(DemoBackend::settings_mockup()));

    run.backend.fail_next_backup(refused());
    run.click(cx, WITH_WINDOWS);
    assert!(run.shows(cx, NOT_SAVED), "{:?}", run.names(cx));
    run.answer(cx, "닫기");
    assert!(!run.shows(cx, NOT_SAVED), "told once");
    assert!(!run.checked(cx, WITH_WINDOWS));
    assert!(!run.disabled(cx, WITH_WINDOWS));

    run.backend.fail_next_settings_save(refused());
    run.click(cx, REVIVE);
    assert!(run.shows(cx, NOT_SAVED), "{:?}", run.names(cx));
    run.answer(cx, "닫기");
    assert!(!run.checked(cx, REVIVE));
    assert!(!run.backend.settings_now().restart_after_crash);
}

#[gpui_kit::test]
fn a_switch_of_windows_that_cannot_be_read_is_told_once(cx: &mut TestAppContext) {
    let backend = Rc::new(DemoBackend::settings_mockup());
    backend.fail_autostart_reads(true);
    let run = app_settings(cx, backend);
    assert!(run.shows(cx, NOT_READ), "{:?}", run.names(cx));
    run.answer(cx, "닫기");
    assert!(run.disabled(cx, WITH_WINDOWS));
    assert!(!run.checked(cx, WITH_WINDOWS));

    open_again(&run, cx);
    assert!(!run.shows(cx, NOT_READ), "told once: {:?}", run.names(cx));
    assert!(run.disabled(cx, WITH_WINDOWS));

    // It is asked for again each time the page comes up.
    run.backend.fail_autostart_reads(false);
    open_again(&run, cx);
    assert!(!run.disabled(cx, WITH_WINDOWS));
}

#[gpui_kit::test]
fn the_card_of_the_server_works_with_the_keyboard(cx: &mut TestAppContext) {
    let run = app_settings(cx, Rc::new(DemoBackend::settings_mockup()));
    tab_to(&run, cx, REVIVE);
    run.press(cx, "space");
    assert!(run.backend.settings_now().restart_after_crash);
    run.press(cx, "enter");
    assert!(!run.backend.settings_now().restart_after_crash);

    tab_to(&run, cx, WITH_WINDOWS);
    run.press(cx, "space");
    assert_eq!(count_of(&run, &Call::StartWithWindows(true)), 1);
    assert!(run.focused(cx, WITH_WINDOWS), "the focus stays");
    run.press(cx, "space");
    assert_eq!(count_of(&run, &Call::StartWithWindows(false)), 1);
}

fn tab_to(run: &Run, cx: &mut TestAppContext, name: &str) {
    for _ in 0..60 {
        run.press(cx, "tab");
        if run.focused(cx, name) {
            return;
        }
    }
    panic!("Tab does not reach {name}");
}

const LIMIT: &str = "모든 서버의 백업 용량 제한";
const LIMIT_GB: &str = "모든 서버의 백업 용량 제한, GB";
const SHRINK: &str = "지우고 줄이기";
const GIB: u64 = 1024 * 1024 * 1024;

fn goes(count: usize) -> String {
    format!("자동 백업 {count}개가 지워집니다")
}

fn limit_of(run: &Run) -> Option<u32> {
    run.backend.settings_now().backups_limit_gb
}

/// How often it was asked what goes with a limit of so many GB.
fn asked(run: &Run, limit: u32) -> usize {
    count_of(run, &Call::TotalBackupDeletes(limit))
}

fn type_limit(run: &Run, cx: &mut TestAppContext, text: &str) {
    run.fill(cx, LIMIT_GB, text);
    run.press(cx, "enter");
}

/// A backend whose settings have a limit of `limit` GB already.
fn limited(limit: u32) -> Rc<DemoBackend> {
    let backend = DemoBackend::settings_mockup();
    let mut settings = backend.settings_now();
    settings.backups_limit_gb = Some(limit);
    backend.set_settings(settings);
    Rc::new(backend)
}

/// An answer that deletes counts only once the question had time to be read.
fn read_question(cx: &mut TestAppContext) {
    cx.executor()
        .advance_clock(mcsm_ui::tokens::motion::ARM + Duration::from_millis(1));
}

#[gpui_kit::test]
fn lowering_the_total_asks_how_many_go(cx: &mut TestAppContext) {
    let backend = Rc::new(DemoBackend::settings_mockup());
    backend.set_total_backup_bytes(86 * GIB);
    backend.set_total_backup_deletes(12);
    let run = app_settings(cx, backend);
    let headings = run.step(cx, |window, _| {
        window
            .find_all_by_role(Role::Heading)
            .iter()
            .map(|heading| heading.label().unwrap_or_default().to_string())
            .collect::<Vec<_>>()
    });
    let at = |title: &str| headings.iter().position(|heading| heading == title);
    assert_eq!(at("백업"), at("서버").map(|ix| ix + 1), "{headings:?}");
    assert!(run.shows(cx, "모두 86.0 GB"), "{:?}", run.names(cx));
    assert!(!run.checked(cx, LIMIT));
    // Switched off, the field takes nothing.
    type_limit(&run, cx, "50");
    assert_eq!(run.value(cx, LIMIT_GB), "");
    assert_eq!(limit_of(&run), None);

    // Switched on it begins with 100, and asks before anything is kept.
    run.click(cx, LIMIT);
    assert_eq!(asked(&run, 100), 1);
    assert!(run.shows(cx, &goes(12)), "{:?}", run.names(cx));
    assert_eq!(limit_of(&run), None, "nothing is kept before the answer");
    run.answer(cx, "취소");
    assert!(!run.shows(cx, &goes(12)));
    assert!(!run.checked(cx, LIMIT));
    assert_eq!(limit_of(&run), None);

    run.click(cx, LIMIT);
    read_question(cx);
    run.answer(cx, SHRINK);
    assert_eq!(limit_of(&run), Some(100));
    assert!(run.checked(cx, LIMIT));
    assert_eq!(run.value(cx, LIMIT_GB), "100");

    // Under every limit that follows, so that no size asks anything more.
    run.backend.set_total_backup_bytes(GIB);
    cx.run_until_parked();

    // Raised, nothing can go: not asked.
    type_limit(&run, cx, "200");
    assert_eq!(limit_of(&run), Some(200));
    assert_eq!(asked(&run, 200), 0);

    // Lowered with nothing to delete: kept without a question.
    run.backend.set_total_backup_deletes(0);
    type_limit(&run, cx, "50");
    assert_eq!(asked(&run, 50), 1);
    assert_eq!(limit_of(&run), Some(50));
    assert!(!run.shows(cx, "지워집니다"));

    run.backend.set_total_backup_deletes(3);
    type_limit(&run, cx, "10");
    assert!(run.shows(cx, &goes(3)), "{:?}", run.names(cx));
    run.answer(cx, "취소");
    assert_eq!(run.value(cx, LIMIT_GB), "50");
    assert_eq!(limit_of(&run), Some(50));

    // Switching off deletes nothing.
    run.click(cx, LIMIT);
    assert_eq!(limit_of(&run), None);
    assert!(!run.checked(cx, LIMIT));
    assert_eq!(run.value(cx, LIMIT_GB), "");
}

#[gpui_kit::test]
fn only_a_whole_number_of_gigabytes_is_taken_as_the_limit(cx: &mut TestAppContext) {
    let run = app_settings(cx, limited(100));
    for wrong in ["0", "100001", ""] {
        type_limit(&run, cx, wrong);
        assert_eq!(run.value(cx, LIMIT_GB), "100", "after {wrong:?}");
    }
    // Nor by leaving the field, which must not make a 1 of a 0.
    run.fill(cx, LIMIT_GB, "0");
    run.press(cx, "tab");
    assert_eq!(run.value(cx, LIMIT_GB), "100");
    assert_eq!(limit_of(&run), Some(100));
    assert!(
        !run.calls()
            .iter()
            .any(|call| matches!(call, Call::TotalBackupDeletes(_)))
    );

    type_limit(&run, cx, "100000");
    assert_eq!(limit_of(&run), Some(100_000));
    // What is typed is taken when the field is left, too.
    run.fill(cx, LIMIT_GB, "70");
    run.press(cx, "tab");
    assert_eq!(limit_of(&run), Some(70));
}

#[gpui_kit::test]
fn a_late_answer_is_dropped(cx: &mut TestAppContext) {
    let backend = limited(100);
    backend.hold_total_backup_deletes();
    let run = app_settings(cx, backend);

    run.backend.set_total_backup_deletes(3);
    type_limit(&run, cx, "10");
    run.backend.set_total_backup_deletes(5);
    type_limit(&run, cx, "50");
    assert_eq!((asked(&run, 10), asked(&run, 50)), (1, 1));

    run.backend.release_total_backup_deletes();
    cx.run_until_parked();
    assert!(!run.shows(cx, "지워집니다"), "{:?}", run.names(cx));
    assert_eq!(run.value(cx, LIMIT_GB), "50", "the newest is shown");
    run.backend.release_total_backup_deletes();
    cx.run_until_parked();
    assert!(run.shows(cx, &goes(5)), "{:?}", run.names(cx));
    run.answer(cx, "취소");
    assert_eq!(limit_of(&run), Some(100));

    // Switched off before the answer came: nothing is asked any more.
    type_limit(&run, cx, "10");
    run.click(cx, LIMIT);
    run.backend.release_total_backup_deletes();
    cx.run_until_parked();
    assert!(!run.shows(cx, "지워집니다"));
    assert_eq!(limit_of(&run), None);
}

#[gpui_kit::test]
fn a_question_is_not_asked_on_another_page(cx: &mut TestAppContext) {
    let backend = limited(100);
    backend.hold_total_backup_deletes();
    backend.set_total_backup_deletes(3);
    let run = app_settings(cx, backend);
    type_limit(&run, cx, "10");

    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Overview, cx));
    });
    cx.run_until_parked();
    run.backend.release_total_backup_deletes();
    cx.run_until_parked();
    assert!(!run.shows(cx, "지워집니다"), "{:?}", run.names(cx));
    assert_eq!(limit_of(&run), Some(100));
    run.click(cx, "구동기 설정");
    assert_eq!(run.value(cx, LIMIT_GB), "100");
}

#[gpui_kit::test]
fn a_limit_that_cannot_be_saved_goes_back(cx: &mut TestAppContext) {
    let run = app_settings(cx, limited(100));
    run.backend.fail_next_settings_save(refused());
    type_limit(&run, cx, "200");
    assert!(run.shows(cx, NOT_SAVED), "{:?}", run.names(cx));
    run.answer(cx, "닫기");
    assert_eq!(run.value(cx, LIMIT_GB), "100");
    assert_eq!(limit_of(&run), Some(100));
}

#[gpui_kit::test]
fn what_all_backups_take_follows_them(cx: &mut TestAppContext) {
    let backend = limited(100);
    backend.set_total_backup_bytes(86 * GIB);
    let run = app_settings(cx, backend);
    assert!(run.shows(cx, "모두 86.0 GB"));

    // Over the limit, it is asked whether something can still go.
    run.backend.set_total_backup_bytes(130 * GIB);
    cx.run_until_parked();
    assert!(run.shows(cx, "모두 130 GB"), "{:?}", run.names(cx));
    assert_eq!(asked(&run, 100), 1);
}

#[gpui_kit::test]
fn the_card_of_the_backups_works_with_the_keyboard(cx: &mut TestAppContext) {
    let backend = Rc::new(DemoBackend::settings_mockup());
    backend.set_total_backup_deletes(12);
    let run = app_settings(cx, backend);

    tab_to(&run, cx, LIMIT);
    run.press(cx, "space");
    assert!(run.focused(cx, "취소"), "a stray Enter deletes nothing");
    run.press(cx, "enter");
    assert_eq!(limit_of(&run), None);

    tab_to(&run, cx, LIMIT);
    run.press(cx, "enter");
    run.press(cx, "tab");
    assert!(run.focused(cx, SHRINK));
    read_question(cx);
    run.press(cx, "enter");
    assert_eq!(limit_of(&run), Some(100));

    run.backend.set_total_backup_deletes(0);
    tab_to(&run, cx, LIMIT_GB);
    run.press(cx, "ctrl-a");
    run.type_text(cx, "40");
    run.press(cx, "enter");
    assert_eq!(limit_of(&run), Some(40));
}

// The list at the left and the sections of the game settings

const NOT_READY: &str = "서버를 처음 켜면 나머지 설정이 나옵니다";
const WRONG_MARK: &str = ", 확인 필요";
const GONE_HEADING: &str = "파일에서 없어진 항목";
const OTHERS_HEADING: &str = "그 밖의 항목";

/// The headings that are drawn, from the top, the one of the list included.
fn headings(run: &Run, cx: &mut TestAppContext) -> Vec<String> {
    run.step(cx, |window, _| {
        window
            .find_all_by_role(Role::Heading)
            .iter()
            .filter_map(|heading| heading.label().map(str::to_string))
            .collect()
    })
}

/// The headings above the lines of the settings.
fn groups(run: &Run, cx: &mut TestAppContext) -> Vec<String> {
    let mut headings = headings(run, cx);
    headings.retain(|heading| heading != "서버 파일");
    headings
}

/// A window so tall that every line of a section is drawn.
fn whole(run: &Run, cx: &mut TestAppContext) {
    resize(run, cx, 1100., 5000.);
}

fn bounds(run: &Run, cx: &mut TestAppContext, name: &str) -> gpui_kit::Bounds<Pixels> {
    run.step(cx, |window, _| window.find_by_label(name).bounds())
}

/// The names of the controls of one kind that are drawn.
fn controls_of(run: &Run, cx: &mut TestAppContext, role: Role) -> Vec<String> {
    run.step(cx, |window, _| {
        window
            .find_all_by_role(role)
            .iter()
            .map(|control| control.label().unwrap_or_default().to_string())
            .collect()
    })
}

#[gpui_kit::test]
fn the_settings_are_in_sections(cx: &mut TestAppContext) {
    let run = settings(cx);
    assert_eq!(
        run.tabs(cx),
        [
            COMMON,
            START,
            "접속과 보안",
            "월드",
            "몹과 플레이",
            "성능",
            MORE,
            "Paper 전체",
            "Paper 월드",
            "명령어"
        ]
    );
    assert_eq!(chosen_tabs(&run, cx), [COMMON]);
    assert_eq!(headings(&run, cx), ["서버 파일"]);

    // The entries that are used often, in their order.
    whole(&run, cx);
    let text = run.text_of(OAK, PROPERTIES);
    let document = Document::parse(Format::Properties, &text).unwrap();
    let there = |key: &str| document.entries().iter().any(|entry| entry.path == [key]);
    let often = schema::common_fields().iter();
    let tops: Vec<Pixels> = often
        .filter(|field| there(field.key))
        .map(|field| bounds(&run, cx, field.label).top())
        .collect();
    assert!(tops.len() > 5 && tops.is_sorted(), "{tops:?}");

    // Each section under its own small headings.
    for (section, expected) in [
        ("접속과 보안", &["접속", "보안", "리소스 팩"][..]),
        ("월드", &["새 월드"][..]),
        // The mobs are not in a file of this version.
        ("몹과 플레이", &["플레이", "권한"][..]),
        ("성능", &[][..]),
        (MORE, &["원격 콘솔", "정보 조회", "기타"][..]),
    ] {
        click_tab(&run, cx, section);
        assert_eq!(groups(&run, cx), expected, "{section}");
    }
}

#[gpui_kit::test]
fn every_entry_of_the_file_is_somewhere(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    let mut text = backend.file_text(OAK, PROPERTIES).unwrap();
    text.push_str("custom.key=1\n");
    backend.put_file(OAK, PROPERTIES, &text);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    whole(&run, cx);
    let document = Document::parse(Format::Properties, &text).unwrap();
    let expected: Vec<String> = document
        .entries()
        .iter()
        .map(|entry| {
            let key = entry.path.join(".");
            schema::field(&key).map_or(key, |field| field.label.to_string())
        })
        .collect();
    assert!(expected.len() > 40, "{expected:?}");

    // What the file holds, and what each section draws of it: those very
    // lines, none twice.
    let keys: Vec<String> = document
        .entries()
        .iter()
        .map(|entry| entry.path.join("."))
        .collect();
    let named = |key: &str| schema::field(key).map_or(key.to_string(), |f| f.label.to_string());
    let mut all = Vec::new();
    for section in schema::sections() {
        let mut lines: Vec<String> = section
            .groups
            .iter()
            .flat_map(|group| group.keys)
            .filter(|key| keys.iter().any(|there| there == *key))
            .map(|key| named(key))
            .collect();
        if section.id == "more" {
            let unknown = keys.iter().filter(|key| schema::field(key).is_none());
            lines.extend(unknown.map(|key| named(key)));
        }
        click_tab(&run, cx, section.title);
        assert_eq!(
            sorted(drawn_controls(&run, cx)),
            sorted(lines.clone()),
            "{}",
            section.title
        );
        let heading = groups(&run, cx).last().cloned();
        assert_eq!(
            heading.as_deref() == Some(OTHERS_HEADING),
            section.id == "more",
            "{}: {heading:?}",
            section.title
        );
        all.extend(lines);
    }
    assert_eq!(sorted(all), sorted(expected));

    let often = schema::common_fields().iter();
    let often = often.filter(|field| keys.iter().any(|there| there == field.key));
    click_tab(&run, cx, COMMON);
    assert_eq!(
        sorted(drawn_controls(&run, cx)),
        sorted(often.map(|field| field.label.to_string()).collect())
    );
}

/// The names of the controls of the entries that are drawn.
fn drawn_controls(run: &Run, cx: &mut TestAppContext) -> Vec<String> {
    let kinds = [
        Role::Switch,
        Role::TextInput,
        Role::PasswordInput,
        Role::ComboBox,
        Role::Slider,
    ];
    let mut names: Vec<String> = kinds
        .into_iter()
        .flat_map(|role| controls_of(run, cx, role))
        .collect();
    names.retain(|name| name != "설정 찾기");
    names
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

#[gpui_kit::test]
fn a_section_without_entries_is_not_listed(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.settings_ready = false);
    backend.put_file(OAK, PROPERTIES, "server-port=25565\nmotd=a\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");

    assert_eq!(
        run.tabs(cx),
        [
            COMMON,
            START,
            "접속과 보안",
            "Paper 전체",
            "Paper 월드",
            "명령어"
        ]
    );
    for section in [COMMON, "접속과 보안"] {
        click_tab(&run, cx, section);
        assert!(run.shows(cx, NOT_READY), "{section}");
    }
}

#[gpui_kit::test]
fn a_section_that_is_gone_after_a_read_is_left(cx: &mut TestAppContext) {
    let run = settings(cx);
    click_tab(&run, cx, "성능");
    run.backend
        .put_file(OAK, PROPERTIES, "motd=a\nmax-players=20\n");
    run.set_state(cx, OAK, running());
    assert_eq!(chosen_tabs(&run, cx), [COMMON]);
    assert!(run.has(cx, "최대 인원"));

    // Nor one of the often used: the start is left.
    click_tab(&run, cx, "접속과 보안");
    run.set_state(cx, OAK, RunState::Stopped);
    run.backend
        .put_file(OAK, PROPERTIES, "enable-rcon=true\nallow-nether=true\n");
    run.set_state(cx, OAK, running());
    assert_eq!(chosen_tabs(&run, cx), [START]);
    assert!(run.shows(cx, "이 PC는 16 GB입니다"));
}

#[gpui_kit::test]
fn the_same_entry_has_one_value(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "난이도");
    run.click(cx, "어려움");
    assert_eq!(run.value(cx, "난이도"), "어려움");
    assert!(run.shows(cx, &count(1)));

    click_tab(&run, cx, "몹과 플레이");
    assert_eq!(run.value(cx, "난이도"), "어려움");
    run.fill(cx, "설정 찾기", "난이도");
    assert_eq!(run.value(cx, "난이도"), "어려움");
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_search_names_the_section_and_finds_each_entry_once(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.fill(cx, "설정 찾기", "시야");
    assert_eq!(groups(&run, cx), ["성능"]);
    let found = run.step(cx, |window, _| window.find_all_by_label("시야 거리").len());
    assert_eq!(found, 1);
    assert_eq!(chosen_tabs(&run, cx), Vec::<String>::new());

    // The entries of the other files come under the name of their file.
    run.fill(cx, "설정 찾기", "spawn");
    assert_eq!(groups(&run, cx), ["월드", "Paper 월드"]);

    click_tab(&run, cx, "월드");
    assert_eq!(run.value(cx, "설정 찾기"), "");
    assert_eq!(chosen_tabs(&run, cx), ["월드"]);
    assert!(run.has(cx, "시작 지점 보호 범위"));
}

#[gpui_kit::test]
fn the_text_of_the_game_settings_stays_in_every_section(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "원문 보기");
    assert!(run.has(cx, "원문"));
    for section in ["접속과 보안", "월드", "성능"] {
        click_tab(&run, cx, section);
        assert!(run.has(cx, "원문"), "{section}");
    }
    click_tab(&run, cx, START);
    assert!(!run.has(cx, "원문"));
    assert!(run.shows(cx, "이 PC는 16 GB입니다"));
    click_tab(&run, cx, "성능");
    assert!(run.has(cx, "원문"));

    run.click(cx, "목록으로 보기");
    assert_eq!(chosen_tabs(&run, cx), ["성능"]);
    assert!(run.has(cx, "시야 거리"));
}

#[gpui_kit::test]
fn a_wrong_value_marks_its_section(cx: &mut TestAppContext) {
    let run = settings(cx);
    let marked = |run: &Run, cx: &mut TestAppContext| -> Vec<String> {
        let mut names = run.tabs(cx);
        names.retain(|name| name.ends_with(WRONG_MARK));
        names
            .iter()
            .map(|name| name.trim_end_matches(WRONG_MARK).to_string())
            .collect()
    };
    assert_eq!(marked(&run, cx), Vec::<String>::new());

    run.fill(cx, "최대 인원", "abc");
    click_tab(&run, cx, "월드");
    assert_eq!(marked(&run, cx), [COMMON, "접속과 보안"]);
    assert!(run.disabled(cx, "저장"));
    click_tab(&run, cx, "접속과 보안, 확인 필요");
    run.fill(cx, "최대 인원", "30");
    assert_eq!(marked(&run, cx), Vec::<String>::new());

    // One of another file at that file, one of the start at the start.
    click_tab(&run, cx, "Paper 전체");
    run.fill(cx, "player-max-chunk-send-rate", "");
    click_tab(&run, cx, "월드");
    assert_eq!(marked(&run, cx), ["Paper 전체"]);
    click_tab(&run, cx, START);
    run.fill(cx, "서버 이름", "");
    click_tab(&run, cx, "월드");
    assert_eq!(marked(&run, cx), [START, "Paper 전체"]);
}

#[gpui_kit::test]
fn without_the_file_of_the_game_the_start_is_open(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.link_properties(OAK);
    let run = launch(cx, backend);
    run.click(cx, "설정");

    assert_eq!(run.tabs(cx), [START, "Paper 전체", "Paper 월드", "명령어"]);
    assert_eq!(chosen_tabs(&run, cx), [START]);
    assert!(run.shows(cx, "이 PC는 16 GB입니다"));
}

/// A file that has no entry at all has no section, and its text must still be
/// reached.
#[gpui_kit::test]
fn a_file_of_the_game_without_entries_is_listed_with_the_others(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, PROPERTIES, "");
    let run = launch(cx, backend);
    run.click(cx, "설정");

    assert_eq!(
        run.tabs(cx),
        [START, "게임", "Paper 전체", "Paper 월드", "명령어"]
    );
    assert_eq!(chosen_tabs(&run, cx), [START]);
    click_tab(&run, cx, "게임");
    assert!(run.shows(cx, "설정이 없습니다"), "{:?}", run.names(cx));
    run.click(cx, "원문 보기");
    assert!(run.has(cx, "원문"));
}

#[gpui_kit::test]
fn what_is_gone_from_the_file_is_seen_in_every_section(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, PROPERTIES, "motd=a\nspawn-protection=3\ncustom=abc\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    click_tab(&run, cx, MORE);
    run.fill(cx, "custom", "def");
    run.backend
        .put_file(OAK, PROPERTIES, "motd=a\nspawn-protection=3\n");
    run.set_state(cx, OAK, running());

    // Its own section went with it: the first one has the dot.
    for section in ["자주 쓰는 것, 확인 필요", "접속과 보안", "월드"] {
        click_tab(&run, cx, section);
        assert_eq!(groups(&run, cx)[0], GONE_HEADING, "{section}");
        assert!(run.has(cx, "custom 버리기"), "{section}");
        assert!(run.shows(cx, UNSAVABLE_ONE), "{section}");
    }
}

#[gpui_kit::test]
fn the_type_of_the_world_is_chosen_from_a_list(cx: &mut TestAppContext) {
    // What the file says, what is shown, what is picked and what is written.
    for (stored, shown, pick, written) in [
        (
            "minecraft\\:large_biomes",
            "넓은 지형",
            "평지",
            "minecraft:flat",
        ),
        ("default", "기본", "증폭", "amplified"),
        ("LARGEBIOMES", "넓은 지형", "평지", "FLAT"),
    ] {
        let backend = stopped_demo();
        backend.put_file(OAK, PROPERTIES, &format!("level-type={stored}\n"));
        let run = launch(cx, backend);
        run.click(cx, "설정");
        click_tab(&run, cx, "월드");
        assert_eq!(run.value(cx, "월드 종류"), shown, "{stored}");
        run.click(cx, "월드 종류");
        run.click(cx, pick);
        run.click(cx, "저장");
        let text = run.text_of(OAK, PROPERTIES);
        let document = Document::parse(Format::Properties, &text).unwrap();
        assert_eq!(
            document.entries()[0].value,
            Value::Text(written.to_string()),
            "{stored}: {text}"
        );
        run.close_window(cx);
    }
}

#[gpui_kit::test]
fn a_world_type_of_its_own_is_shown_as_written_and_kept(cx: &mut TestAppContext) {
    const OWN: &str = "minecraft:single_biome_surface";
    let backend = stopped_demo();
    backend.put_file(
        OAK,
        PROPERTIES,
        "level-type=minecraft\\:single_biome_surface\n",
    );
    let run = launch(cx, backend);
    run.click(cx, "설정");
    click_tab(&run, cx, "월드");
    assert_eq!(run.value(cx, "월드 종류"), OWN);
    assert!(run.shows(cx, COUNT_NONE));

    // It stays in the list, to be chosen again.
    run.click(cx, "월드 종류");
    run.click(cx, "평지");
    assert!(run.shows(cx, &count(1)));
    run.click(cx, "월드 종류");
    run.click(cx, OWN);
    assert!(run.shows(cx, COUNT_NONE), "{:?}", run.names(cx));
    assert_eq!(run.value(cx, "월드 종류"), OWN);
}

fn world(name: &str, in_use: bool) -> World {
    World {
        name: name.to_string(),
        folders: vec![name.to_string()],
        in_use,
        last_played: None,
        version: None,
    }
}

#[gpui_kit::test]
fn a_new_name_of_the_world_says_what_a_restart_does(cx: &mut TestAppContext) {
    const SAID: &str = "다시 시작하면 '";
    let backend = stopped_demo();
    backend.set_worlds(
        OAK,
        vec![(world("world", true), 1), (world("Old", false), 1)],
    );
    let run = launch(cx, backend);
    run.click(cx, "설정");
    click_tab(&run, cx, "월드");
    assert!(!run.shows(cx, SAID), "{:?}", run.names(cx));

    // Windows takes a name in any letters.
    run.fill(cx, "월드 폴더 이름", "old");
    assert!(
        run.shows(cx, "다시 시작하면 'old' 월드를 엽니다."),
        "{:?}",
        run.names(cx)
    );
    run.fill(cx, "월드 폴더 이름", "새것");
    assert!(
        run.shows(cx, "다시 시작하면 '새것' 월드를 새로 만듭니다."),
        "{:?}",
        run.names(cx)
    );
    for same in ["world", ""] {
        run.fill(cx, "월드 폴더 이름", same);
        assert!(!run.shows(cx, SAID), "{same}: {:?}", run.names(cx));
    }
}

#[gpui_kit::test]
fn every_control_is_named_after_its_line(cx: &mut TestAppContext) {
    let run = settings(cx);
    whole(&run, cx);
    let kinds = [Role::Switch, Role::TextInput, Role::ComboBox, Role::Slider];
    for section in ["접속과 보안", "월드", "몹과 플레이", "성능", MORE] {
        click_tab(&run, cx, section);
        let mut found = 0;
        for role in kinds {
            for name in controls_of(&run, cx, role) {
                if name == "설정 찾기" {
                    continue;
                }
                let line = run.step(cx, |window, _| window.find_all_by_label(&name).len());
                assert!(
                    schema_names().contains(&name) && line == 1,
                    "{section}: {role:?} {name:?} {line}"
                );
                found += 1;
            }
        }
        assert!(found > 0, "{section}");
    }

    click_tab(&run, cx, START);
    assert_eq!(
        controls_of(&run, cx, Role::TextInput),
        ["설정 찾기", "서버 이름", "JVM 옵션"]
    );
    assert_eq!(controls_of(&run, cx, Role::Slider), ["서버 메모리"]);
    assert_eq!(controls_of(&run, cx, Role::ComboBox), ["Java"]);
}

/// The names the lines of the game settings can have.
fn schema_names() -> Vec<String> {
    let keys = schema::sections()
        .iter()
        .flat_map(|section| section.groups)
        .flat_map(|group| group.keys);
    keys.filter_map(|key| schema::field(key))
        .map(|field| field.label.to_string())
        .collect()
}

#[gpui_kit::test]
fn choosing_a_section_with_the_keys_keeps_the_focus_in_the_list(cx: &mut TestAppContext) {
    let run = settings(cx);
    click_tab(&run, cx, COMMON);
    let names = run.tabs(cx);
    // Down through all, and back up: each press goes on from the last.
    let down = names.iter().skip(1).map(|name| ("down", name));
    let up = names.iter().rev().skip(1).map(|name| ("up", name));
    for (key, name) in down.chain(up) {
        run.press(cx, key);
        assert_eq!(chosen_tabs(&run, cx), [name.as_str()], "{key}");
        // "성능" is a page of the menu as well.
        let focused = run.step(cx, |window, _| {
            let items = window.find_all_by_role(Role::Tab);
            let held = items.iter().find(|item| item.focused() == Some(true));
            held.and_then(|item| item.label().map(str::to_string))
        });
        assert_eq!(focused.as_ref(), Some(name), "{key}");
    }
}

#[gpui_kit::test]
fn the_controls_stand_as_the_draft_has_them(cx: &mut TestAppContext) {
    let run = launch_in(cx, Rc::new(stopped_demo()));
    resize(&run, cx, 1100., 720.);
    run.click(cx, "설정");

    // What is read of a field is its text's room, inside the field's own.
    let field = |run: &Run, cx: &mut TestAppContext, name: &str| {
        let text = bounds(run, cx, name);
        (
            text.size.width + sizes::FIELD_PAD * 2.,
            text.right() + sizes::FIELD_PAD,
        )
    };
    let card = run.step(cx, |window, _| window.find("settings-card").bounds());
    let right = card.right() - sizes::FORM_PAD_X;

    // A text stands under its name, as wide as the card.
    let (wide, end) = field(&run, cx, "서버 소개 문구");
    assert_eq!(wide, card.size.width - sizes::FORM_PAD_X * 2.);
    assert_eq!(end, right);
    let list = bounds(&run, cx, COMMON);
    assert_eq!(list.size.width, sizes::SIDE_WIDTH);
    // The others stand at the right end, at one edge.
    let number = field(&run, cx, "최대 인원");
    assert_eq!(number, (sizes::SETTINGS_NUMBER, right));
    let choice = bounds(&run, cx, "난이도");
    assert_eq!(choice.size.width, sizes::SETTINGS_CONTROL);
    assert_eq!(choice.right(), right);
    let slide = bounds(&run, cx, "시야 거리");
    assert!(slide.left() >= choice.left(), "{slide:?}");
    let switch = bounds(&run, cx, "화이트리스트 사용");
    assert_eq!(switch.right(), right);

    run.click(cx, START);
    let card = run.step(cx, |window, _| window.find("run-card").bounds());
    let right = card.right() - sizes::FORM_PAD_X;
    let (wide, end) = field(&run, cx, "JVM 옵션");
    assert_eq!(wide, card.size.width - sizes::FORM_PAD_X * 2.);
    assert_eq!(end, right);
    let java = bounds(&run, cx, "Java");
    assert_eq!(java.size.width, sizes::SETTINGS_CHOICE_WIDE);
    assert_eq!(java.right(), right);
    assert_eq!(
        field(&run, cx, "서버 이름"),
        (sizes::SETTINGS_CONTROL, right)
    );
}

#[gpui_kit::test]
fn the_save_bar_stands_at_the_bottom_in_every_section(cx: &mut TestAppContext) {
    let run = launch_in(cx, Rc::new(stopped_demo()));
    resize(&run, cx, 1100., 720.);
    run.click(cx, "설정");
    let at = bounds(&run, cx, "저장");
    assert_eq!(at.bottom(), px(720.) - sizes::PAGE_PAD_BOTTOM);
    for section in [START, "월드", "성능", "명령어"] {
        click_tab(&run, cx, section);
        assert_eq!(bounds(&run, cx, "저장"), at, "{section}");
    }
    run.fill(cx, "설정 찾기", "qqqq");
    assert_eq!(bounds(&run, cx, "저장"), at);
}

/// The file is blank or nearly so before the server was ever started, and the
/// page opens on the start.
fn says_on_the_start_that_the_rest_comes(cx: &mut TestAppContext, text: &str) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.settings_ready = false);
    backend.put_file(OAK, PROPERTIES, text);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    assert_eq!(chosen_tabs(&run, cx), [START]);
    assert!(run.shows(cx, NOT_READY), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_blank_file_says_on_the_start_that_the_first_start_brings_the_rest(cx: &mut TestAppContext) {
    says_on_the_start_that_the_rest_comes(cx, "");
}

#[gpui_kit::test]
fn a_nearly_blank_file_says_the_same_on_the_start(cx: &mut TestAppContext) {
    says_on_the_start_that_the_rest_comes(cx, "allow-nether=true\n");
}

#[gpui_kit::test]
fn a_server_that_was_started_says_nothing_of_a_first_start(cx: &mut TestAppContext) {
    let run = settings(cx);
    click_tab(&run, cx, START);
    assert!(!run.shows(cx, NOT_READY), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_section_left_empty_by_reading_the_text_anew_is_left(cx: &mut TestAppContext) {
    let run = settings(cx);
    click_tab(&run, cx, "성능");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# mine\n");
    // Written by another one meanwhile, the section still there.
    run.backend
        .put_file(OAK, PROPERTIES, "view-distance=10\nmotd=a\n");
    run.click(cx, "저장");
    assert_eq!(chosen_tabs(&run, cx), ["성능"]);
    // And once more, without anything of the section.
    run.backend
        .put_file(OAK, PROPERTIES, "motd=a\nmax-players=20\n");
    // A draft of another thing, which is to stay.
    click_tab(&run, cx, START);
    run.fill(cx, "서버 이름", "떡갈나무 마을");
    click_tab(&run, cx, "성능");
    run.click(cx, "새로 불러오기");

    assert_eq!(chosen_tabs(&run, cx), [COMMON]);
    let text = run.value(cx, "원문");
    assert!(text.starts_with("motd=a"), "{text:?}");
    assert!(run.shows(cx, &count(1)), "{:?}", run.names(cx));
    click_tab(&run, cx, START);
    assert_eq!(run.value(cx, "서버 이름"), "떡갈나무 마을");
}

#[gpui_kit::test]
fn an_answer_for_the_text_counts_only_where_it_was_asked(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.backend.hold_config_reads();
    run.click(cx, "원문 보기");
    click_tab(&run, cx, "성능");
    run.backend.release_config_reads();
    cx.run_until_parked();

    assert!(!run.has(cx, "원문"), "it was asked for elsewhere");
    assert_eq!(chosen_tabs(&run, cx), ["성능"]);
    assert!(!run.shows(cx, CHANGING), "{:?}", run.names(cx));
    // Asked here it opens, and the other sections share it.
    run.click(cx, "원문 보기");
    assert!(run.has(cx, "원문"));
    click_tab(&run, cx, "월드");
    assert!(run.has(cx, "원문"));
}

#[gpui_kit::test]
fn a_draft_whose_entry_is_gone_marks_the_sections_it_was_of(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.fill(cx, "최대 인원", "30");
    click_tab(&run, cx, "월드");
    run.fill(cx, "월드 폴더 이름", "새것");
    let text = run.text_of(OAK, PROPERTIES);
    let without: String = text
        .lines()
        .filter(|line| !line.starts_with("max-players=") && !line.starts_with("level-name="))
        .map(|line| format!("{line}\n"))
        .collect();
    run.backend.put_file(OAK, PROPERTIES, &without);
    run.set_state(cx, OAK, running());

    for marked in [COMMON, "접속과 보안", "월드"] {
        let item = format!("{marked}, 확인 필요");
        assert!(run.has(cx, &item), "{item}: {:?}", run.tabs(cx));
    }
    assert!(!run.has(cx, "성능, 확인 필요"));
    // Dropped, they hold nothing back.
    run.click(cx, "최대 인원 버리기");
    run.click(cx, "월드 폴더 이름 버리기");
    assert!(!run.shows(cx, "확인 필요"), "{:?}", run.tabs(cx));
}

/// The section went with its entry, so that the first one says it.
#[gpui_kit::test]
fn a_draft_whose_section_went_with_it_marks_the_first_one(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.put_file(OAK, PROPERTIES, "motd=a\ncustom=abc\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    click_tab(&run, cx, MORE);
    run.fill(cx, "custom", "def");
    run.backend.put_file(OAK, PROPERTIES, "motd=a\n");
    run.set_state(cx, OAK, running());

    assert!(run.has(cx, "자주 쓰는 것, 확인 필요"), "{:?}", run.tabs(cx));
}

#[gpui_kit::test]
fn a_text_of_the_game_that_cannot_be_saved_marks_what_is_open(cx: &mut TestAppContext) {
    let run = settings(cx);
    click_tab(&run, cx, "성능");
    run.click(cx, "원문 보기");
    run.click(cx, "원문");
    run.press(cx, "ctrl-home");
    run.type_text(cx, "# mine\n");
    run.backend.fail_next_save(
        OAK,
        PROPERTIES,
        Error::Parse {
            file: PROPERTIES.to_string(),
            source: ParseError {
                line: 1,
                message: String::new(),
            },
        },
    );
    run.click(cx, "저장");

    assert!(run.shows(cx, "1번째 줄의 형식이 맞지 않습니다"));
    assert!(run.has(cx, "성능, 확인 필요"), "{:?}", run.tabs(cx));
    assert!(!run.has(cx, "월드, 확인 필요"));
    click_tab(&run, cx, "월드");
    assert!(run.has(cx, "월드, 확인 필요"), "{:?}", run.tabs(cx));
    // From the start it is found under the first section.
    click_tab(&run, cx, START);
    assert!(run.has(cx, "자주 쓰는 것, 확인 필요"), "{:?}", run.tabs(cx));
}

#[gpui_kit::test]
fn a_bare_word_of_both_forms_is_written_as_the_version_reads_it(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.game = "1.16.5".to_string());
    backend.put_file(OAK, PROPERTIES, "motd=a\nlevel-type=flat\n");
    let run = launch(cx, backend);
    run.click(cx, "설정");
    click_tab(&run, cx, "월드");
    run.click(cx, "월드 종류");
    run.click(cx, "기본");
    run.click(cx, "저장");

    assert!(
        run.text_of(OAK, PROPERTIES).contains("level-type=default"),
        "{}",
        run.text_of(OAK, PROPERTIES)
    );
}

#[gpui_kit::test]
fn the_latest_look_for_worlds_counts(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.set_worlds(OAK, vec![(world("world", true), 1)]);
    backend.hold_worlds();
    let run = launch(cx, backend);
    run.click(cx, "설정");
    // Another is made, and looked at before the first answer came.
    run.backend.set_worlds(
        OAK,
        vec![(world("world", true), 1), (world("Old", false), 1)],
    );
    run.backend.pass_worlds();
    run.set_state(cx, OAK, running());
    run.backend.release_worlds();
    cx.run_until_parked();

    click_tab(&run, cx, "월드");
    run.fill(cx, "월드 폴더 이름", "old");
    assert!(
        run.shows(cx, "다시 시작하면 'old' 월드를 엽니다."),
        "{:?}",
        run.names(cx)
    );
}
