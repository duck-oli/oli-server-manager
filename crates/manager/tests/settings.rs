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
    Pixels, Point, Role, TestAppContext, VisualTestContext, Window, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    config::{Change, Value},
    jobs::{JobState, JobView},
    model::{JavaChoice, JavaVendor},
    run::RunState,
    store::CloseBehavior,
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Page, ParentFolder, Place,
    demo::{Call, ConfigCall, DemoBackend},
    open_main_window,
};
use serde_json::Value as Json;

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

    fn value(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            window
                .find_by_label(name)
                .value()
                .unwrap_or_default()
                .to_string()
        })
    }

    /// The labels of the tabs, from the left.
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

fn count(n: usize) -> String {
    format!("바꾼 항목 {n}개, 저장한 뒤 다시 시작하면 적용됩니다")
}

// What the brief names

#[gpui_kit::test]
fn one_tab_per_file(cx: &mut TestAppContext) {
    let run = settings(cx);
    assert_eq!(
        run.tabs(cx),
        ["서버 실행", "게임", "Paper 전체", "Paper 월드", "명령어"]
    );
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
    assert_eq!(run.tabs(cx), ["서버 실행", "게임"]);
}

#[gpui_kit::test]
fn tabs_appear_after_first_run(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.change_config(OAK, |config| config.settings_ready = false);
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "게임");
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
    assert!(run.selected(cx, "게임"), "the open tab stays");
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
    run.click(cx, "게임");

    assert!(run.shows(cx, "서버를 처음 켜면 나머지 설정이 나옵니다"));
    assert_eq!(run.value(cx, "포트"), "25565");
    assert_eq!(run.value(cx, "최대 인원"), "20");
    assert_eq!(run.tabs(cx), ["서버 실행", "게임"]);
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
    run.click(cx, "게임");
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
    run.click(cx, "게임");

    assert!(run.has(cx, "서버 소개 문구"));
    assert!(run.has(cx, "최대 인원"));
    assert!(!run.has(cx, "플레이어끼리 공격"));
}

#[gpui_kit::test]
fn change_count_and_undo(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "게임");
    assert!(run.shows(cx, COUNT_NONE));
    assert!(run.disabled(cx, "저장"));

    run.fill(cx, "최대 인원", "30");
    run.click(cx, "허용한 사람만 접속");
    assert!(run.shows(cx, &count(2)), "{:?}", run.names(cx));

    run.click(cx, "되돌리기");
    assert!(run.shows(cx, COUNT_NONE));
    assert_eq!(run.value(cx, "최대 인원"), "20");
    assert!(run.checked(cx, "허용한 사람만 접속"));

    // Set back by hand counts as no change.
    run.fill(cx, "최대 인원", "30");
    run.fill(cx, "최대 인원", "20");
    run.click(cx, "허용한 사람만 접속");
    run.click(cx, "허용한 사람만 접속");
    assert!(run.shows(cx, COUNT_NONE), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn save_while_running(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::settings_mockup());
    run.click(cx, "설정");
    run.click(cx, "게임");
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
    run.click(cx, "게임");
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
    assert!(headings.contains(&"게임".to_string()), "{headings:?}");
    assert!(headings.contains(&"Paper 월드".to_string()), "{headings:?}");
    assert!(!headings.contains(&"명령어".to_string()), "{headings:?}");

    // An explanation alone finds it: a Korean word of the schema.
    run.fill(cx, "설정 찾기", "화이트리스트");
    assert!(run.has(cx, "허용한 사람만 접속"));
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
    run.click(cx, "게임");
    run.fill(cx, "최대 인원", "30");
    run.click(cx, "허용한 사람만 접속");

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
    run.click(cx, "게임");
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
    run.click(cx, "메모리");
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

    // A job that works on it holds it too.
    run.backend.set_jobs(vec![JobView {
        id: 9,
        title: "참나무 마을".to_string(),
        step: mcsm_core::install::Step::Download,
        done: 0,
        total: None,
        state: JobState::Active,
        server_id: Some(OAK.to_string()),
        warnings: Vec::new(),
    }]);
    cx.run_until_parked();
    assert!(run.disabled(cx, "휴지통으로 보내기"));
    assert!(run.shows(cx, "받는 중인 작업이 끝난 뒤에 삭제할 수 있습니다"));
}

#[gpui_kit::test]
fn delete_choices(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "서버 실행");
    run.click(cx, "목록에서 빼기");
    assert!(run.shows(
        cx,
        "파일은 그대로 남습니다. 서버 추가에서 이 폴더를 고르면 다시 넣을 수 있습니다"
    ));
    // The button that goes on does not have the focus.
    assert!(run.focused(cx, "취소"));
    run.answer(cx, "목록에서 빼기");
    assert!(run.calls().contains(&Call::Forget(OAK.to_string())));
    assert!(!run.calls().contains(&Call::Trash(OAK.to_string())));
    assert!(!run.servers(cx).contains(&OAK.to_string()));

    cx.update(|cx| run.model.update(cx, |model, cx| model.select(BUILD, cx)));
    cx.run_until_parked();
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run.click(cx, "휴지통으로 보내기");
    assert!(run.shows(cx, "'건축 서버' 서버를 휴지통으로 보낼까요?"));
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
    run.click(cx, "게임");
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
    run.click(cx, "게임");
    run.fill(cx, "서버 소개 문구", "mine");
    run.fill(cx, "최대 인원", "30");
    run.click(cx, "허용한 사람만 접속");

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
    assert!(run.shows(cx, "허용한 사람만 접속"), "{:?}", run.names(cx));
    assert!(run.shows(cx, "서버도 바꾼 항목"), "{:?}", run.names(cx));
    assert!(run.shows(cx, "없어진 항목"), "{:?}", run.names(cx));
    assert!(run.shows(cx, "저장했습니다"));
}

#[gpui_kit::test]
fn one_file_failing_keeps_the_others(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "게임");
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
        run.shows(cx, "'Paper 전체' 탭을 저장하지 못했습니다"),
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
    run.click(cx, "게임");
    run.click(cx, "성능");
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
    assert!(
        run.shows(cx, "지금 설치된 Java는 Adoptium입니다"),
        "{:?}",
        run.names(cx)
    );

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
    backend.break_server(BUILD, false);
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

#[gpui_kit::test]
fn the_folder_for_new_servers_is_checked(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    backend.set_folder_check(
        r"D:\locked",
        ParentFolder {
            writable: false,
            one_drive: false,
        },
    );
    backend.set_folder_check(
        r"D:\OneDrive\servers",
        ParentFolder {
            writable: true,
            one_drive: true,
        },
    );
    let run = launch(cx, backend);
    run.click(cx, "구동기 설정");
    let before = run.backend.settings_now().servers_dir;
    for dir in [r"D:\locked", r"D:\OneDrive\servers"] {
        run.click(cx, "만들 폴더 바꾸기");
        cx.simulate_path_prompt_response(move |_: &PathPromptOptions| {
            Some(vec![PathBuf::from(dir)])
        });
        cx.run_until_parked();
        if dir == r"D:\locked" {
            assert!(
                run.shows(cx, "이 폴더에는 쓸 수 없습니다"),
                "{:?}",
                run.names(cx)
            );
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
fn a_long_file_draws_only_what_is_seen(cx: &mut TestAppContext) {
    let backend = stopped_demo();
    let mut file = String::new();
    for n in 0..300 {
        file.push_str(&format!("k{n:03}={n}\n"));
    }
    backend.put_file(OAK, PROPERTIES, &file);
    let run = launch_in(cx, Rc::new(backend));
    run.click(cx, "설정");
    run.click(cx, "게임");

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
    run.click(cx, "게임");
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
    run.click(cx, "게임");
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
    assert!(run.shows(cx, "'Paper 전체' 탭의 파일을 다시 읽지 못했습니다"));
}

#[gpui_kit::test]
fn saving_on_the_way_out_says_why_it_did_not(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "게임");
    run.fill(cx, "포트", "70000");
    run.click(cx, "서버 실행");
    run.click(cx, "현황");
    run.answer(cx, "저장");

    assert_eq!(run.page(cx), Page::Settings);
    assert!(
        run.shows(cx, "'게임' 탭에 잘못 적은 항목이 있어 저장하지 않았습니다"),
        "{:?}",
        run.names(cx)
    );
    assert_eq!(run.saves(OAK), []);
}

#[gpui_kit::test]
fn a_file_that_is_gone_says_that_its_changes_are(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "Paper 전체");
    run.click(cx, "enable-player-collisions");
    run.backend.remove_file(OAK, GLOBAL);
    run.set_state(cx, OAK, running());

    assert!(!run.tabs(cx).contains(&"Paper 전체".to_string()));
    assert!(
        run.shows(cx, "'Paper 전체' 탭의 파일이 없어져 바꾼 값을 버렸습니다"),
        "{:?}",
        run.names(cx)
    );
    assert!(run.shows(cx, COUNT_NONE));
}
