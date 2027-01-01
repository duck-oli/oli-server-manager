//! The files page against a backend whose folders are only in memory. Nothing
//! here touches the disk, the network or a server.

use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, ExternalPaths, FileDropEvent, InputEvent as _,
    Modifiers, PathPromptOptions, Pixels, Point, ScrollDelta, TestAppContext, VisualTestContext,
    Window, WindowVisibility, point, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    files::{OnConflict, RelPath},
    run::RunState,
};
use mcsm_manager::{
    AppModel, BrokenWhy, Desktop, Notification, Page, Place,
    demo::{Call, DemoBackend, FileCall},
    open_main_window,
};
use serde_json::Value;

mod common;

const OAK: &str = "oak";
const EDITOR: &str = "파일 내용";
const LOCKED_WORLD: &str = "켜져 있을 때는 지울 수 없습니다";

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
    desktop: Rc<FakeDesktop>,
    model: Entity<AppModel>,
}

/// The mockup with its files page in front.
fn files(cx: &mut TestAppContext) -> Run {
    let run = launch(cx, DemoBackend::mockup());
    run.click(cx, "파일");
    run
}

fn stopped(cx: &mut TestAppContext) -> Run {
    let run = files(cx);
    run.set_state(cx, RunState::Stopped);
    run.later(cx, 2000);
    run
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run {
        backend,
        desktop,
        model,
    };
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
        result
    }

    /// Lets this much time pass, in small steps so that one timer can start
    /// the next.
    fn later(&self, cx: &mut TestAppContext, millis: u64) {
        for _ in 0..millis.div_ceil(100) {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }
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

    fn click_with(&self, cx: &mut TestAppContext, name: &str, modifiers: Modifiers) {
        self.step(cx, |window, cx| {
            let found = window.find_by_label(name);
            let id = found.path().last().unwrap().clone();
            window.click_with_modifiers(id, modifiers, cx);
        });
    }

    /// Presses the answer of a dialog or a notice, whatever else is called
    /// like it.
    fn answer(&self, cx: &mut TestAppContext, label: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .find_all_by_label(label)
                .into_iter()
                .find(|found| {
                    let path = format!("{:?}", found.path());
                    path.contains("dialog-") || path.contains("toast-action")
                })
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

    fn set_state(&self, cx: &mut TestAppContext, state: RunState) {
        self.backend.set_state(OAK, state);
        cx.run_until_parked();
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.model.read(cx).page())
    }

    fn selected_server(&self, cx: &mut TestAppContext) -> String {
        cx.read(|cx| self.model.read(cx).selected().unwrap().id.clone())
    }

    fn tree(&self, cx: &mut TestAppContext) -> Value {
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

    /// Whether a dialog or a notice offers this answer.
    fn offers(&self, cx: &mut TestAppContext, label: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_all_by_label(label).into_iter().any(|found| {
                let path = format!("{:?}", found.path());
                path.contains("dialog-") || path.contains("toast-action")
            })
        })
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| !window.find_all_by_label(name).is_empty())
    }

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    /// Whether the row of this name is one of those chosen.
    fn chosen(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window
                .find_all_by_role(gpui_kit::Role::ListBoxOption)
                .into_iter()
                .find(|row| row.label() == Some(name))
                .unwrap_or_else(|| panic!("no row called {name}"))
                .selected()
                == Some(true)
        })
    }

    /// The names of the rows that are laid out, from the top.
    fn rows(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.step(cx, |window, _| {
            window
                .find_all_by_role(gpui_kit::Role::ListBoxOption)
                .iter()
                .filter_map(|row| row.label().map(str::to_string))
                .collect()
        })
    }

    /// The part of the location that is written out, as "참나무 마을 / config".
    fn location(&self, cx: &mut TestAppContext) -> String {
        let names = self.names(cx);
        names
            .iter()
            .find_map(|name| {
                name.strip_prefix("폴더 위치: ")
                    .or_else(|| name.strip_prefix("파일 위치: "))
            })
            .unwrap_or_else(|| panic!("no location in {names:?}"))
            .to_string()
    }

    fn file_calls(&self) -> Vec<FileCall> {
        self.backend.file_calls(OAK)
    }

    /// What was asked that changes a folder or a file.
    fn changes(&self) -> Vec<FileCall> {
        self.file_calls()
            .into_iter()
            .filter(|call| {
                !matches!(
                    call,
                    FileCall::List(_) | FileCall::Read(_) | FileCall::Search(_)
                )
            })
            .collect()
    }

    fn lists(&self) -> usize {
        self.file_calls()
            .iter()
            .filter(|call| matches!(call, FileCall::List(_)))
            .count()
    }

    fn opened(&self) -> Vec<Place> {
        self.backend
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Open(_, place) => Some(place),
                _ => None,
            })
            .collect()
    }

    fn recounts(&self) -> usize {
        let counted = Call::Recount(OAK.to_string());
        self.backend
            .calls()
            .iter()
            .filter(|call| **call == counted)
            .count()
    }

    fn there(&self, path: &str) -> bool {
        self.backend
            .file_paths(OAK)
            .iter()
            .any(|there| there == path)
    }

    fn text_of(&self, path: &str) -> String {
        self.backend.file_text(OAK, path).expect("a text file")
    }

    /// What the editor holds, as copied from it.
    fn editor(&self, cx: &mut TestAppContext) -> String {
        self.click(cx, EDITOR);
        self.press(cx, "ctrl-a");
        self.press(cx, "ctrl-c");
        cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .unwrap_or_default()
    }

    /// Writes this at the top of the open file.
    fn edit(&self, cx: &mut TestAppContext, text: &str) {
        self.click(cx, EDITOR);
        self.press(cx, "ctrl-home");
        self.type_text(cx, text);
    }

    /// Lets go of files over the list, as Explorer does.
    fn drop_files(&self, cx: &mut TestAppContext, names: &[&str]) {
        let paths: Vec<String> = names
            .iter()
            .map(|name| format!(r"D:\받은 것\{name}"))
            .collect();
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        self.drop_paths(cx, &paths);
    }

    fn drop_paths(&self, cx: &mut TestAppContext, paths: &[&str]) {
        let paths = ExternalPaths(paths.iter().map(PathBuf::from).collect());
        // Each is its own message of Windows, with frames in between.
        let position = self.step(cx, |window, cx| {
            let position = window.find_by_label("파일 목록").bounds().center();
            let entered = FileDropEvent::Entered { position, paths };
            window.dispatch_event(entered.to_platform_input(), cx);
            position
        });
        self.step(cx, |window, cx| {
            let submit = FileDropEvent::Submit { position };
            window.dispatch_event(submit.to_platform_input(), cx);
        });
    }

    fn close(&self, cx: &mut TestAppContext) {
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
        since: SystemTime::now() - Duration::from_secs(60),
    }
}

fn ctrl() -> Modifiers {
    Modifiers {
        control: true,
        ..Modifiers::default()
    }
}

fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Modifiers::default()
    }
}

fn at(path: &str) -> RelPath {
    RelPath::parse(path).unwrap()
}

// What the brief names

#[gpui_kit::test]
fn open_folder_and_go_back(cx: &mut TestAppContext) {
    let run = files(cx);
    assert_eq!(run.location(cx), "참나무 마을");
    // Folders first, then names.
    assert_eq!(run.rows(cx)[..4], ["config", "logs", "plugins", "world"]);

    run.click(cx, "config");
    assert_eq!(run.location(cx), "참나무 마을 / config");
    assert_eq!(
        run.rows(cx),
        ["paper-global.yml", "paper-world-defaults.yml"]
    );
    run.click(cx, "참나무 마을");
    assert_eq!(run.location(cx), "참나무 마을");
    assert!(run.has(cx, "server.properties"));

    run.click(cx, "config");
    run.press(cx, "backspace");
    assert_eq!(run.location(cx), "참나무 마을");
    // It is back where it came from, for the keyboard to go on there.
    assert!(run.chosen(cx, "config"));
    run.press(cx, "enter");
    assert_eq!(run.location(cx), "참나무 마을 / config");
}

#[gpui_kit::test]
fn text_opens_in_editor(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    assert_eq!(run.location(cx), "참나무 마을 / server.properties");
    assert!(
        run.editor(cx)
            .starts_with("motd=참나무 마을에 어서 오세요\n")
    );
    run.click(cx, "파일 닫기");
    assert_eq!(run.location(cx), "참나무 마을");

    // What would run is never opened: Explorer shows it.
    run.click(cx, "paper-26.4.1-90.jar");
    assert_eq!(run.opened(), [Place::Show(at("paper-26.4.1-90.jar"))]);
    assert!(run.shows(cx, "JAR 파일은 열지 않고 탐색기에서 보여줍니다"));
    run.backend.put_data(OAK, "start.bat", 100);
    run.later(cx, 2000);
    run.click(cx, "start.bat");
    assert_eq!(run.opened()[1..], [Place::Show(at("start.bat"))]);

    // Anything else is opened only after a yes that says what it is.
    run.backend.put_data(OAK, "map.zip", 3 * 1024 * 1024);
    run.later(cx, 2000);
    run.click(cx, "map.zip");
    assert!(run.shows(cx, "map.zip 파일을 Windows에서 정해진 프로그램으로 열까요?"));
    assert!(run.shows(cx, "ZIP 파일"));
    assert_eq!(run.opened().len(), 2, "not before the yes");
    run.answer(cx, "취소");
    assert_eq!(run.opened().len(), 2);
    run.click(cx, "map.zip");
    run.answer(cx, "열기");
    assert_eq!(run.opened()[2..], [Place::File(at("map.zip"))]);
}

#[gpui_kit::test]
fn a_file_the_editor_does_not_take_says_why(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.put_data(OAK, "huge.log", 6 * 1024 * 1024);
    run.backend.put_data(OAK, "odd.txt", 100);
    run.later(cx, 2000);
    run.click(cx, "huge.log");
    assert!(run.shows(cx, "5 MB가 넘어 여기에서 고칠 수 없습니다"));
    run.answer(cx, "취소");
    run.click(cx, "odd.txt");
    assert!(run.shows(cx, "글 파일이 아니라 여기에서 고칠 수 없습니다"));
    run.answer(cx, "열기");
    assert_eq!(run.opened(), [Place::File(at("odd.txt"))]);
}

#[gpui_kit::test]
fn save_and_restart_hint(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    assert!(run.disabled(cx, "저장"), "nothing to save yet");
    run.edit(cx, "#1\n");
    assert!(run.shows(cx, "저장하지 않음"));
    run.click(cx, "저장");
    assert!(run.shows(cx, "저장했습니다. 다시 시작하면 적용됩니다"));
    assert!(run.text_of("server.properties").starts_with("#1\nmotd="));
    assert_eq!(run.recounts(), 1);

    run.edit(cx, "#2\n");
    run.press(cx, "ctrl-s");
    assert!(run.text_of("server.properties").starts_with("#2\n#1\n"));

    // Nothing waits for a server that is off.
    run.set_state(cx, RunState::Stopped);
    run.edit(cx, "#3\n");
    run.press(cx, "ctrl-s");
    let names = run.names(cx);
    assert!(names.iter().any(|name| name == "저장했습니다"), "{names:?}");
}

#[gpui_kit::test]
fn leaving_editor_asks(cx: &mut TestAppContext) {
    let run = files(cx);
    let original = run.text_of("server.properties");
    run.click(cx, "server.properties");
    run.edit(cx, "#1\n");
    run.click(cx, "파일 닫기");
    assert!(run.shows(cx, "저장하지 않은 내용이 있습니다"));
    run.answer(cx, "계속 고치기");
    assert!(run.editor(cx).starts_with("#1\n"));

    run.press(cx, "escape");
    run.answer(cx, "버리기");
    assert_eq!(run.location(cx), "참나무 마을");
    assert_eq!(run.text_of("server.properties"), original);

    run.click(cx, "server.properties");
    run.edit(cx, "#2\n");
    run.click(cx, "참나무 마을");
    run.answer(cx, "저장");
    assert_eq!(run.location(cx), "참나무 마을");
    assert!(run.text_of("server.properties").starts_with("#2\n"));

    // Text that is as it was asks nothing.
    run.click(cx, "server.properties");
    run.click(cx, "파일 닫기");
    assert_eq!(run.location(cx), "참나무 마을");
}

#[gpui_kit::test]
fn leaving_the_page_asks(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.edit(cx, "#1\n");

    run.click(cx, "현황");
    assert!(run.shows(cx, "저장하지 않은 내용이 있습니다"));
    assert_eq!(run.page(cx), Page::Files);
    run.answer(cx, "계속 고치기");
    assert_eq!(run.page(cx), Page::Files);

    run.click(cx, "모드 실험실, 꺼짐");
    assert_eq!(run.selected_server(cx), OAK);
    run.answer(cx, "계속 고치기");

    run.click(cx, "구동기 설정");
    assert_eq!(run.page(cx), Page::Files);
    run.answer(cx, "계속 고치기");
    assert!(run.editor(cx).starts_with("#1\n"));

    run.click(cx, "현황");
    run.answer(cx, "버리기");
    assert_eq!(run.page(cx), Page::Overview);
    run.click(cx, "파일");
    assert_eq!(run.location(cx), "참나무 마을");

    run.click(cx, "server.properties");
    run.edit(cx, "#2\n");
    run.click(cx, "모드 실험실, 꺼짐");
    run.answer(cx, "저장");
    assert_eq!(run.selected_server(cx), "lab");
    assert!(run.text_of("server.properties").starts_with("#2\n"));
}

#[gpui_kit::test]
fn closing_the_window_asks(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.edit(cx, "#1\n");
    run.close(cx);
    assert!(run.window(cx).is_some());
    assert!(run.shows(cx, "저장하지 않은 내용이 있습니다"));
    run.answer(cx, "계속 고치기");
    assert!(run.window(cx).is_some());

    run.close(cx);
    run.answer(cx, "저장");
    assert!(run.window(cx).is_none(), "the servers run on in the tray");
    assert!(run.text_of("server.properties").starts_with("#1\n"));
}

#[gpui_kit::test]
fn quitting_asks(cx: &mut TestAppContext) {
    let run = files(cx);
    run.set_state(cx, RunState::Stopped);
    run.backend.set_jobs(Vec::new());
    run.click(cx, "server.properties");
    run.edit(cx, "#1\n");
    run.model.update(cx, |model, cx| model.quit_from_tray(cx));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0);
    run.answer(cx, "계속 고치기");
    assert_eq!(run.desktop.quits.get(), 0);

    run.model.update(cx, |model, cx| model.quit_from_tray(cx));
    cx.run_until_parked();
    run.answer(cx, "버리기");
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_save_that_fails_keeps_the_page(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.edit(cx, "#1\n");
    run.backend.put_file(OAK, "server.properties", "other=1\n");
    run.click(cx, "현황");
    run.answer(cx, "저장");
    assert_eq!(run.page(cx), Page::Files);
    assert!(run.shows(cx, "다른 곳에서 이 파일이 바뀌었습니다"));
    assert!(run.editor(cx).starts_with("#1\n"));
}

#[gpui_kit::test]
fn each_file_has_its_own_undo(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.edit(cx, "#1\n");
    run.press(cx, "ctrl-s");
    run.click(cx, "파일 닫기");
    run.click(cx, "eula.txt");
    run.click(cx, EDITOR);
    run.press(cx, "ctrl-z");
    assert_eq!(run.editor(cx), "eula=true\n");
}

#[gpui_kit::test]
fn bad_syntax_warns(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend
        .put_file(OAK, "a.json", "{\n  \"a\": 1,\n  oops\n}\n");
    run.later(cx, 2000);
    run.click(cx, "a.json");
    run.edit(cx, " ");
    run.press(cx, "ctrl-s");
    assert!(run.shows(cx, "3번째 줄의 형식이 맞지 않습니다. 그래도 저장할까요?"));
    run.answer(cx, "계속 고치기");
    assert!(run.changes().is_empty());
    assert!(run.shows(cx, "저장하지 않음"));

    run.press(cx, "ctrl-s");
    run.answer(cx, "그래도 저장");
    assert!(run.text_of("a.json").starts_with(" {"));
}

#[gpui_kit::test]
fn changed_on_disk_offers_choice(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.edit(cx, "#mine\n");
    run.backend.put_file(OAK, "server.properties", "theirs=1\n");
    run.press(cx, "ctrl-s");
    assert!(run.shows(cx, "다른 곳에서 이 파일이 바뀌었습니다"));
    assert!(run.has(cx, "새로 불러오기"));
    assert!(run.has(cx, "내 내용 복사"));
    assert!(!run.shows(cx, "덮어"));
    assert_eq!(run.text_of("server.properties"), "theirs=1\n");

    run.click(cx, "내 내용 복사");
    let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert!(copied.unwrap().starts_with("#mine\n"));

    run.click(cx, "새로 불러오기");
    assert!(!run.shows(cx, "다른 곳에서 이 파일이 바뀌었습니다"));
    assert_eq!(run.editor(cx), "theirs=1\n");
}

#[gpui_kit::test]
fn a_korean_file_that_cannot_hold_the_text_is_saved_as_utf8_if_wanted(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.put_korean_file(OAK, "old.txt", "안녕\n");
    run.later(cx, 2000);
    run.click(cx, "old.txt");
    run.edit(cx, "🌱");
    run.press(cx, "ctrl-s");
    assert!(run.shows(cx, "CP949로 적을 수 없는 글자가 있습니다"));
    run.answer(cx, "UTF-8로 저장");
    assert_eq!(run.text_of("old.txt"), "🌱안녕\n");
}

#[gpui_kit::test]
fn delete_shows_undo(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    assert!(run.shows(cx, "whitelist.json: 휴지통으로 보냈습니다"));
    assert!(!run.has(cx, "whitelist.json"));
    assert!(!run.there("whitelist.json"));
    assert_eq!(run.recounts(), 1);

    run.answer(cx, "되돌리기");
    assert!(run.there("whitelist.json"));
    assert!(run.has(cx, "whitelist.json"));
    assert_eq!(run.recounts(), 2);

    // The key does the same, and Ctrl+Z takes it back.
    run.click_with(cx, "whitelist.json", ctrl());
    run.press(cx, "delete");
    assert!(!run.there("whitelist.json"));
    run.press(cx, "ctrl-z");
    assert!(run.there("whitelist.json"));
}

#[gpui_kit::test]
fn what_stays_in_the_bin_is_said(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.keep_in_bin(OAK, "whitelist.json");
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    run.answer(cx, "되돌리기");
    assert!(run.shows(cx, "휴지통에 남았습니다: whitelist.json"));
    assert!(run.shows(cx, "휴지통에서 직접 복원하세요"));
}

#[gpui_kit::test]
fn without_a_bin_one_question_covers_all(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.refuse_bin(OAK, "eula.txt");
    run.click_with(cx, "eula.txt", ctrl());
    run.click_with(cx, "whitelist.json", ctrl());
    run.press(cx, "delete");
    // Each was tried on its own, and nothing is deleted before the question.
    let trash = |paths: &[&str]| {
        FileCall::Trash(paths.iter().map(|path| path.to_string()).collect(), false)
    };
    assert_eq!(
        run.changes(),
        [
            trash(&["eula.txt", "whitelist.json"]),
            trash(&["eula.txt"]),
            trash(&["whitelist.json"]),
        ]
    );
    assert!(run.shows(cx, "휴지통에 넣을 수 없습니다. 완전히 지울까요?"));
    assert!(run.shows(cx, "완전히 지우면 되돌릴 수 없습니다"));
    assert!(run.shows(cx, "eula.txt"));
    assert!(run.there("eula.txt"));
    run.answer(cx, "취소");
    assert!(run.there("eula.txt"));

    run.click(cx, "휴지통으로 보내기, eula.txt");
    run.answer(cx, "완전히 지우기");
    assert!(!run.there("eula.txt"));
    assert_eq!(
        run.changes().last(),
        Some(&FileCall::DeleteForGood(vec!["eula.txt".into()], false))
    );
}

#[gpui_kit::test]
fn what_is_in_use_for_a_moment_is_tried_again(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.hold_in_use(OAK, "whitelist.json", 3);
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    assert!(run.there("whitelist.json"));
    run.later(cx, 1000);
    assert!(!run.there("whitelist.json"));
    assert!(!run.shows(cx, "다른 프로그램이 쓰고 있습니다"));

    // Not for ever.
    run.backend.hold_in_use(OAK, "eula.txt", 1000);
    run.click(cx, "휴지통으로 보내기, eula.txt");
    run.later(cx, 1500);
    assert!(!run.shows(cx, "다른 프로그램이 쓰고 있습니다"));
    run.later(cx, 1500);
    assert!(run.shows(cx, "eula.txt을(를) 다른 프로그램이 쓰고 있습니다"));
    let tries = run.changes().len();
    run.later(cx, 3000);
    assert_eq!(run.changes().len(), tries);
}

#[gpui_kit::test]
fn locked_entries_explain(cx: &mut TestAppContext) {
    let run = files(cx);
    assert!(run.disabled(cx, "이름 바꾸기, world"));
    assert!(run.disabled(cx, "휴지통으로 보내기, world"));
    assert!(run.shows(cx, LOCKED_WORLD));
    assert!(run.shows(cx, "서버를 켜는 데 쓰는 파일입니다"));
    assert!(run.shows(cx, "구동기가 쓰는 파일입니다"));
    run.click_with(cx, "world", ctrl());
    run.press(cx, "delete");
    run.press(cx, "f2");
    assert!(run.changes().is_empty());
    assert!(run.shows(cx, LOCKED_WORLD));

    // Off, and it is free at once.
    run.set_state(cx, RunState::Stopped);
    // Past the time of the notice that the key gave.
    run.later(cx, 7000);
    assert!(!run.disabled(cx, "휴지통으로 보내기, world"));
    assert!(!run.disabled(cx, "이름 바꾸기, paper-26.4.1-90.jar"));
    assert!(!run.shows(cx, LOCKED_WORLD));
    run.set_state(cx, running());
    assert!(run.disabled(cx, "휴지통으로 보내기, world"));
}

#[gpui_kit::test]
fn world_delete_needs_name(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, "휴지통으로 보내기, world");
    assert!(run.shows(cx, "'world' 월드를 휴지통으로 보낼까요?"));
    assert!(run.changes().is_empty());
    run.answer(cx, "취소");
    assert!(run.there("world/level.dat"));

    run.click(cx, "휴지통으로 보내기, world");
    run.answer(cx, "휴지통으로 보내기");
    assert!(!run.there("world"));
    assert_eq!(run.changes(), [FileCall::Trash(vec!["world".into()], true)]);
    run.answer(cx, "되돌리기");
    assert!(run.there("world/level.dat"));
}

#[gpui_kit::test]
fn renaming_a_world_asks_first(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, "이름 바꾸기, world");
    run.press(cx, "ctrl-a");
    run.type_text(cx, "old");
    run.press(cx, "enter");
    assert!(run.shows(cx, "'world' 월드의 이름을 'old'(으)로 바꿀까요?"));
    assert!(run.changes().is_empty());
    run.answer(cx, "이름 바꾸기");
    assert!(run.there("old/level.dat"));
}

#[gpui_kit::test]
fn rename_with_the_keyboard(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click_with(cx, "whitelist.json", ctrl());
    run.press(cx, "f2");
    // What is before the extension is taken, so typing keeps it.
    run.type_text(cx, "friends");
    run.backend.hold_in_use(OAK, "whitelist.json", 2);
    run.press(cx, "enter");
    run.later(cx, 1000);
    assert!(run.there("friends.json"));
    assert!(run.chosen(cx, "friends.json"));
    assert_eq!(run.recounts(), 1);

    run.press(cx, "f2");
    run.type_text(cx, "gone");
    run.press(cx, "escape");
    assert!(run.there("friends.json"));
    run.press(cx, "f2");
    run.type_text(cx, "eula");
    run.press(cx, "ctrl-a");
    run.type_text(cx, "eula.txt");
    run.press(cx, "enter");
    assert!(run.shows(cx, "eula.txt이(가) 이미 있습니다"));
}

#[gpui_kit::test]
fn a_new_folder_is_named_at_once(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "새 폴더");
    assert!(run.there("새 폴더"));
    run.type_text(cx, "백업");
    run.press(cx, "enter");
    assert!(run.there("백업"));
    assert!(run.chosen(cx, "백업"));
    // The key does what the button does.
    run.press(cx, "ctrl-shift-n");
    run.press(cx, "escape");
    run.press(cx, "ctrl-shift-n");
    assert!(run.there("새 폴더 2"));
}

#[gpui_kit::test]
fn links_are_shown_and_not_followed(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.put_link(OAK, "maps");
    run.later(cx, 2000);
    assert!(run.shows(cx, "바로가기"));
    run.click(cx, "maps");
    assert_eq!(run.location(cx), "참나무 마을");
    assert!(run.shows(cx, "바로가기라서 따라가지 않습니다"));
    assert!(run.opened().is_empty());
}

#[gpui_kit::test]
fn drop_files(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "plugins");
    run.drop_files(cx, &["WorldEdit.jar"]);
    assert!(run.there("plugins/WorldEdit.jar"));
    assert!(run.has(cx, "WorldEdit.jar"));
    assert_eq!(run.recounts(), 1);

    run.drop_files(cx, &["EssentialsX.jar"]);
    assert!(run.shows(cx, "EssentialsX.jar이(가) 이미 있습니다"));
    assert!(run.has(cx, "바꾸기") && run.has(cx, "둘 다 두기"));
    run.answer(cx, "취소");
    assert!(!run.there("plugins/EssentialsX (2).jar"));

    run.drop_files(cx, &["EssentialsX.jar"]);
    run.answer(cx, "둘 다 두기");
    assert!(run.there("plugins/EssentialsX (2).jar"));

    run.drop_files(cx, &["EssentialsX.jar"]);
    run.answer(cx, "바꾸기");
    let last = run.changes().pop();
    assert_eq!(
        last,
        Some(FileCall::Import(
            vec!["EssentialsX.jar".into()],
            "plugins".into(),
            OnConflict::Replace
        ))
    );
}

#[gpui_kit::test]
fn taken_names_are_asked_about_once_each_with_its_choice(cx: &mut TestAppContext) {
    let run = files(cx);
    run.drop_files(cx, &["eula.txt", "new.txt", "whitelist.json"]);
    assert!(run.shows(cx, "같은 이름이 있습니다"));
    assert!(!run.there("new.txt"), "nothing before the answer");
    // Replace the second of the two that are taken. Each choice says whose it
    // is.
    assert!(run.has(cx, "바꾸기, eula.txt") && run.has(cx, "둘 다 두기, eula.txt"));
    run.step(cx, |window, cx| {
        let chosen = window.find_by_label("바꾸기, whitelist.json");
        click_at(window, chosen.bounds().center(), cx);
    });
    run.answer(cx, "넣기");
    assert!(run.there("new.txt"));
    assert!(run.there("eula (2).txt"));
    assert!(!run.there("whitelist (2).json"));
    assert_eq!(run.text_of("whitelist.json"), "");
    assert_eq!(run.text_of("eula.txt"), "eula=true\n");
}

#[gpui_kit::test]
fn replacing_a_world_asks_again(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.drop_files(cx, &["world"]);
    run.answer(cx, "바꾸기");
    assert!(run.shows(cx, "'world' 월드를 바꿀까요?"));
    assert!(run.there("world/level.dat"));
    run.answer(cx, "취소");
    assert!(run.there("world/level.dat"));
}

#[gpui_kit::test]
fn files_are_chosen_with_the_button_too(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "파일 넣기");
    cx.simulate_path_prompt_response(|options: &PathPromptOptions| {
        assert!(options.files && options.multiple);
        Some(vec![PathBuf::from(r"D:\받은 것\pack.zip")])
    });
    cx.run_until_parked();
    assert!(run.there("pack.zip"));
}

#[gpui_kit::test]
fn select_many(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click_with(cx, "bukkit.yml", ctrl());
    run.click_with(cx, "server.properties", shift());
    for name in [
        "bukkit.yml",
        "eula.txt",
        "paper-26.4.1-90.jar",
        "server.json",
    ] {
        assert!(run.chosen(cx, name), "{name}");
    }
    run.click_with(cx, "eula.txt", ctrl());
    assert!(!run.chosen(cx, "eula.txt"));

    // What is locked is left out, and it is said which.
    run.press(cx, "delete");
    assert!(run.shows(cx, "bukkit.yml 외 1개: 휴지통으로 보냈습니다"));
    assert!(run.shows(
        cx,
        "paper-26.4.1-90.jar, server.json은(는) 지울 수 없어 남겼습니다"
    ));
    assert!(!run.there("bukkit.yml") && !run.there("server.properties"));
    assert!(run.there("eula.txt") && run.there("server.json"));
    run.answer(cx, "되돌리기");
    assert!(run.there("bukkit.yml") && run.there("server.properties"));
}

#[gpui_kit::test]
fn the_keyboard_chooses_many(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click_with(cx, "config", ctrl());
    run.press(cx, "shift-down");
    run.press(cx, "shift-down");
    assert!(run.chosen(cx, "config") && run.chosen(cx, "plugins"));
    run.press(cx, "down");
    assert!(run.chosen(cx, "world") && !run.chosen(cx, "config"));
    run.press(cx, "ctrl-a");
    assert!(run.chosen(cx, "config") && run.chosen(cx, "whitelist.json"));
    run.press(cx, "escape");
    assert!(!run.chosen(cx, "config"));
    run.press(cx, "home");
    assert!(run.chosen(cx, "config"));
    run.press(cx, "end");
    assert!(run.chosen(cx, "whitelist.json"));
}

#[gpui_kit::test]
fn list_follows_changes(cx: &mut TestAppContext) {
    let run = files(cx);
    for ix in 0..100 {
        run.backend.put_file(OAK, &format!("note-{ix:03}.txt"), "");
    }
    run.later(cx, 2000);
    run.step(cx, |window, cx| {
        let delta = ScrollDelta::Pixels(point(px(0.), px(-800.)));
        window.scroll("file-list", delta, cx);
    });
    let seen = run.rows(cx);
    let name = seen[3].clone();
    run.click_with(cx, &name, ctrl());
    let was = run.step(cx, |window, _| window.find_by_label(&name).bounds());

    // The server makes files that sort before what is on the screen.
    run.backend.put_file(OAK, "aaa.txt", "");
    run.backend.put_file(OAK, "aab.txt", "");
    run.later(cx, 2000);
    let now = run.step(cx, |window, _| window.find_by_label(&name).bounds());
    assert_eq!(now, was, "the place stays");
    assert!(run.chosen(cx, &name));
    assert_eq!(run.rows(cx), seen);

    run.press(cx, "home");
    assert!(run.has(cx, "aaa.txt") || run.has(cx, "config"));
}

#[gpui_kit::test]
fn a_folder_of_thousands_draws_what_is_seen(cx: &mut TestAppContext) {
    let run = stopped(cx);
    for ix in 0..3000 {
        run.backend
            .put_data(OAK, &format!("world/region/r.{ix}.0.mca"), 1);
    }
    run.click(cx, "world");
    run.click(cx, "region");
    let rows = run.rows(cx).len();
    assert!((5..40).contains(&rows), "{rows} rows");
    run.press(cx, "end");
    assert!(run.has(cx, "r.999.0.mca"));
}

#[gpui_kit::test]
fn the_list_is_read_only_while_it_is_seen(cx: &mut TestAppContext) {
    let run = files(cx);
    let read = run.lists();
    run.later(cx, 2000);
    assert_eq!(run.lists(), read + 1);

    let window = run.open(cx);
    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    cx.run_until_parked();
    let read = run.lists();
    run.later(cx, 6000);
    assert_eq!(run.lists(), read, "not while the window is not seen");
    cx.simulate_window_visibility_change(window, WindowVisibility::Visible);
    cx.run_until_parked();
    assert_eq!(run.lists(), read + 1, "at once when it is seen again");

    run.click(cx, "현황");
    let read = run.lists();
    run.later(cx, 6000);
    assert_eq!(run.lists(), read, "not behind another page");
    run.click(cx, "파일");
    assert_eq!(run.lists(), read + 1);

    // Nor behind the editor.
    run.click(cx, "eula.txt");
    let read = run.lists();
    run.later(cx, 6000);
    assert_eq!(run.lists(), read);
}

#[gpui_kit::test]
fn a_slow_answer_is_not_asked_for_twice(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.hold_file_lists();
    let read = run.lists();
    run.later(cx, 10_000);
    assert_eq!(run.lists(), read + 1);

    // Only the answer for the folder that is open counts.
    run.click(cx, "config");
    run.press(cx, "backspace");
    run.backend.release_file_lists();
    cx.run_until_parked();
    assert_eq!(run.location(cx), "참나무 마을");
    let rows = run.rows(cx);
    assert!(rows.contains(&"server.properties".to_string()), "{rows:?}");
    assert!(!rows.contains(&"paper-global.yml".to_string()), "{rows:?}");
}

#[gpui_kit::test]
fn explorer_opens_the_folder_that_is_shown(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "탐색기로 열기");
    run.click(cx, "config");
    run.click(cx, "탐색기로 열기");
    assert_eq!(
        run.opened(),
        [Place::Folder(RelPath::root()), Place::Folder(at("config"))]
    );
}

#[gpui_kit::test]
fn files_are_found_by_name(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "이름으로 찾기");
    run.type_text(cx, "paper");
    run.later(cx, 500);
    assert_eq!(
        run.rows(cx),
        [
            "paper-26.4.1-90.jar",
            "paper-global.yml",
            "paper-world-defaults.yml"
        ]
    );
    // One cross: the one that closes the search.
    run.step(cx, |window, _| {
        assert!(window.try_find("clear-search").is_none());
    });
    // Where each is, also to who only hears it.
    assert!(run.shows(cx, "config"));
    let described = run.step(cx, |window, _| {
        let row = window.find_by_label("paper-global.yml");
        row.description().map(str::to_string)
    });
    assert_eq!(described.as_deref(), Some("파일, config 폴더"));
    run.click(cx, "paper-global.yml");
    assert_eq!(run.location(cx), "참나무 마을 / config / paper-global.yml");
    run.click(cx, "파일 닫기");
    assert_eq!(run.location(cx), "참나무 마을 / config");

    run.press(cx, "ctrl-f");
    run.type_text(cx, "없는 이름");
    run.later(cx, 500);
    assert!(run.shows(cx, "찾는 이름이 없습니다"));
    // The way out of it stands with the words, and the search stays.
    run.step(cx, |window, cx| window.click("found-none-clear", cx));
    run.later(cx, 500);
    assert!(!run.shows(cx, "찾는 이름이 없습니다"));
    assert!(run.has(cx, "찾기 닫기"));
    run.press(cx, "escape");
    assert!(run.has(cx, "paper-global.yml"));
}

#[gpui_kit::test]
fn tab_walks_the_page(cx: &mut TestAppContext) {
    let run = files(cx);
    let mut reached = Vec::new();
    for _ in 0..30 {
        run.press(cx, "tab");
        let focused = run.step(cx, |window, _| {
            window
                .elements()
                .into_iter()
                .rev()
                .find(|element| element.focused() == Some(true))
                .and_then(|element| element.label().map(str::to_string))
        });
        reached.extend(focused);
    }
    for name in [
        "이름으로 찾기",
        "새 폴더",
        "파일 넣기",
        "탐색기로 열기",
        "파일 목록",
    ] {
        assert!(reached.iter().any(|at| at == name), "{name}: {reached:?}");
    }
}

#[gpui_kit::test]
fn another_server_shows_its_own_folder(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "config");
    run.click(cx, "모드 실험실, 꺼짐");
    run.click(cx, "파일");
    assert_eq!(run.location(cx), "모드 실험실");
    assert!(run.shows(cx, "빈 폴더입니다. 파일을 끌어다 놓으면 들어갑니다."));
    run.click(cx, "참나무 마을, 켜짐");
    assert_eq!(run.location(cx), "참나무 마을");
}

/// What is on the screen may not be read yet; the folder itself says what is a
/// world.
#[gpui_kit::test]
fn a_world_asks_again_before_its_folder_is_read(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, "config");
    run.backend.hold_file_lists();
    run.press(cx, "backspace");
    run.drop_files(cx, &["world"]);
    assert!(
        !run.offers(cx, "바꾸기"),
        "not before it is known what stands there"
    );
    run.backend.release_file_lists();
    cx.run_until_parked();
    run.answer(cx, "바꾸기");
    assert!(run.shows(cx, "'world' 월드를 바꿀까요?"));
}

/// Nothing tells a window that the pointer came back with files, so what was
/// done with the keyboard before must not stand in the way.
#[gpui_kit::test]
fn files_can_be_dropped_after_the_keyboard_was_used(cx: &mut TestAppContext) {
    let run = files(cx);
    run.press(cx, "tab");
    run.drop_files(cx, &["pack.zip"]);
    assert!(run.there("pack.zip"));
}

// Text that is not saved, while something is under way

const ASKS: &str = "저장하지 않은 내용이 있습니다";
const BUSY: &str = "다른 작업이 끝난 뒤 다시 하세요";

/// The files page with `server.properties` open and "#1" written at its top,
/// and the answers of saves held back.
fn saving(cx: &mut TestAppContext) -> Run {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.edit(cx, "#1\n");
    run.backend.hold_file_writes();
    run.press(cx, "ctrl-s");
    run
}

fn writes(run: &Run) -> usize {
    run.file_calls()
        .iter()
        .filter(|call| matches!(call, FileCall::Write(_)))
        .count()
}

#[gpui_kit::test]
fn a_text_that_is_being_written_is_not_clean(cx: &mut TestAppContext) {
    let run = saving(cx);
    // Back to what the disk had, while "#1" is on its way to it.
    run.press(cx, "ctrl-z");
    run.press(cx, "ctrl-z");
    run.press(cx, "ctrl-z");
    assert!(run.editor(cx).starts_with("motd="));

    run.click(cx, "현황");
    run.close(cx);
    assert_eq!(run.page(cx), Page::Files);
    assert!(run.window(cx).is_some());

    run.backend.release_file_writes();
    cx.run_until_parked();
    // The disk has "#1" now, and the editor has not: it is asked about.
    assert!(run.shows(cx, ASKS));
    run.answer(cx, "저장");
    assert!(run.text_of("server.properties").starts_with("motd="));
}

#[gpui_kit::test]
fn leaving_goes_on_once_the_save_is_over(cx: &mut TestAppContext) {
    let run = saving(cx);
    run.click(cx, "모드 실험실, 꺼짐");
    assert_eq!(run.selected_server(cx), OAK);
    assert!(!run.shows(cx, ASKS));
    run.backend.release_file_writes();
    cx.run_until_parked();
    assert_eq!(run.selected_server(cx), "lab");
}

#[gpui_kit::test]
fn closing_the_file_waits_for_the_save(cx: &mut TestAppContext) {
    let run = saving(cx);
    run.click(cx, "파일 닫기");
    assert!(run.location(cx).ends_with("server.properties"));
    run.backend.release_file_writes();
    cx.run_until_parked();
    assert_eq!(run.location(cx), "참나무 마을");
}

#[gpui_kit::test]
fn a_save_asked_for_during_one_is_done_after_it(cx: &mut TestAppContext) {
    let run = saving(cx);
    run.edit(cx, "#2\n");
    run.press(cx, "ctrl-s");
    assert_eq!(writes(&run), 1);
    run.backend.release_file_writes();
    cx.run_until_parked();
    assert_eq!(writes(&run), 2);
    assert!(run.text_of("server.properties").starts_with("#2\n#1\n"));
    assert!(run.shows(cx, "저장했습니다"));
}

#[gpui_kit::test]
fn a_save_that_fails_while_leaving_waits_asks(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.edit(cx, "#1\n");
    run.backend.put_file(OAK, "server.properties", "theirs=1\n");
    run.backend.hold_file_writes();
    run.press(cx, "ctrl-s");
    run.click(cx, "현황");
    assert!(!run.shows(cx, ASKS));
    run.backend.release_file_writes();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Files);
    assert!(run.shows(cx, ASKS));
    // It cannot be saved over what is there now.
    assert!(!run.offers(cx, "저장"));
    run.answer(cx, "버리기");
    assert_eq!(run.page(cx), Page::Overview);
    assert_eq!(run.text_of("server.properties"), "theirs=1\n");
}

/// The files page with "#mine" written, on a file that changed on disk.
fn conflicted(cx: &mut TestAppContext) -> Run {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.edit(cx, "#mine\n");
    run.backend.put_file(OAK, "server.properties", "theirs=1\n");
    run.press(cx, "ctrl-s");
    run
}

#[gpui_kit::test]
fn reloading_keeps_the_text_until_the_new_one_is_there(cx: &mut TestAppContext) {
    let run = conflicted(cx);
    run.backend.hold_file_reads();
    run.click(cx, "새로 불러오기");
    // No leaving meanwhile.
    run.click(cx, "현황");
    assert_eq!(run.page(cx), Page::Files);
    assert!(!run.shows(cx, ASKS));

    run.backend.release_file_reads();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Overview);
    // The file was clean by then, so it was left with the page.
    run.click(cx, "파일");
    assert_eq!(run.location(cx), "참나무 마을");
}

#[gpui_kit::test]
fn a_reload_that_fails_changes_nothing(cx: &mut TestAppContext) {
    let run = conflicted(cx);
    run.backend.put_data(OAK, "server.properties", 100);
    run.click(cx, "새로 불러오기");
    run.answer(cx, "닫기");
    assert!(run.shows(cx, "다른 곳에서 이 파일이 바뀌었습니다"));
    assert!(run.editor(cx).starts_with("#mine\n"));
    run.click(cx, "현황");
    assert_eq!(run.page(cx), Page::Files);
    assert!(run.shows(cx, ASKS));
    assert!(!run.offers(cx, "저장"));
}

// What was begun in one place stays there

#[gpui_kit::test]
fn files_chosen_go_where_they_were_asked_for(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "파일 넣기");
    run.click(cx, "config");
    cx.simulate_path_prompt_response(|_: &PathPromptOptions| {
        Some(vec![PathBuf::from(r"D:\받은 것\pack.zip")])
    });
    cx.run_until_parked();
    assert!(run.there("pack.zip"), "{:?}", run.changes());
    assert!(!run.there("config/pack.zip"));
}

#[gpui_kit::test]
fn a_new_folder_made_late_takes_no_typing_elsewhere(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.hold_file_changes();
    run.click(cx, "새 폴더");
    run.click(cx, "config");
    // A folder of the same name stands here.
    run.backend.put_dir(OAK, "config/새 폴더");
    run.later(cx, 2000);
    run.backend.release_file_changes();
    cx.run_until_parked();
    run.type_text(cx, "gone");
    run.press(cx, "enter");
    assert_eq!(run.changes(), [FileCall::CreateDir("새 폴더".into())]);
}

#[gpui_kit::test]
fn a_file_read_late_does_not_open_elsewhere(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.hold_file_reads();
    run.click(cx, "eula.txt");
    run.click(cx, "현황");
    run.backend.release_file_reads();
    cx.run_until_parked();
    run.click(cx, "파일");
    assert_eq!(run.location(cx), "참나무 마을");

    run.backend.hold_file_reads();
    run.click(cx, "eula.txt");
    run.click(cx, "config");
    run.backend.release_file_reads();
    cx.run_until_parked();
    assert_eq!(run.location(cx), "참나무 마을 / config");
}

// Replacing what is there

#[gpui_kit::test]
fn what_changed_since_the_question_is_asked_about_again(cx: &mut TestAppContext) {
    let run = files(cx);
    run.drop_files(cx, &["eula.txt"]);
    run.backend
        .put_file(OAK, "eula.txt", "eula=true\n# since\n");
    run.answer(cx, "바꾸기");
    let replaced = |run: &Run| {
        run.changes()
            .iter()
            .any(|call| matches!(call, FileCall::Import(_, _, OnConflict::Replace)))
    };
    assert!(!replaced(&run));
    assert!(run.shows(cx, "eula.txt이(가) 이미 있습니다"));
    run.answer(cx, "바꾸기");
    assert!(replaced(&run));
}

/// The core looks again once the files are copied.
#[gpui_kit::test]
fn what_changed_during_the_copying_is_asked_about_again(cx: &mut TestAppContext) {
    const SAID: &str = "켜지거나 꺼져서 아무것도 바꾸지 않았습니다";
    for run_since in [false, true] {
        let run = files(cx);
        run.drop_files(cx, &["eula.txt"]);
        let error = if run_since {
            mcsm_core::Error::RunSince(OAK.into())
        } else {
            mcsm_core::Error::Changed {
                name: "eula.txt".into(),
            }
        };
        run.backend.fail_next_import(OAK, error);
        run.answer(cx, "바꾸기");
        assert_eq!(run.text_of("eula.txt"), "eula=true\n");
        assert_eq!(run.shows(cx, SAID), run_since);
        assert!(run.shows(cx, "eula.txt이(가) 이미 있습니다"));
        run.answer(cx, "바꾸기");
        assert_eq!(run.text_of("eula.txt"), "");
    }
}

#[gpui_kit::test]
fn half_an_import_says_what_went_in(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.refuse_import(OAK, "new.txt");
    run.drop_files(cx, &["eula.txt", "new.txt"]);
    run.answer(cx, "바꾸기");
    assert!(run.shows(cx, "일부만 넣었습니다"));
    assert!(run.shows(cx, "넣은 것: eula.txt"));
    assert!(run.shows(cx, "넣지 못한 것: new.txt"));
}

// One change at a time

#[gpui_kit::test]
fn a_retry_gives_up_if_the_entry_is_another_one(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.hold_in_use(OAK, "whitelist.json", 3);
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    run.backend
        .put_file(OAK, "whitelist.json", "[ \"somebody else\" ]\n");
    run.later(cx, 2000);
    assert!(run.there("whitelist.json"));
    assert!(run.shows(cx, "whitelist.json이(가) 그사이 바뀌어 그만두었습니다"));
    assert_eq!(run.changes().len(), 1);
}

#[gpui_kit::test]
fn a_retry_gives_up_if_the_server_started_meanwhile(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.hold_in_use(OAK, "eula.txt", 3);
    run.click(cx, "휴지통으로 보내기, eula.txt");
    run.set_state(cx, running());
    run.later(cx, 2000);
    assert!(run.there("eula.txt"));
    assert!(run.shows(cx, "서버가 켜지거나 꺼져서 그만두었습니다"));
    assert_eq!(run.changes().len(), 1);
}

#[gpui_kit::test]
fn one_change_at_a_time(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.hold_file_changes();
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    for off in [
        "새 폴더",
        "파일 넣기",
        "휴지통으로 보내기, eula.txt",
        "이름 바꾸기, eula.txt",
    ] {
        assert!(run.disabled(cx, off), "{off}");
    }
    run.press(cx, "ctrl-shift-n");
    assert!(run.shows(cx, BUSY));
    run.drop_files(cx, &["pack.zip"]);
    run.click_with(cx, "eula.txt", ctrl());
    run.press(cx, "delete");
    run.press(cx, "f2");
    assert_eq!(run.changes().len(), 1, "{:?}", run.changes());

    // A save waits for its turn.
    run.click(cx, "eula.txt");
    run.edit(cx, "#1\n");
    run.press(cx, "ctrl-s");
    assert_eq!(writes(&run), 0);
    run.backend.release_file_changes();
    cx.run_until_parked();
    assert_eq!(writes(&run), 1);
    run.click(cx, "파일 닫기");
    assert!(!run.disabled(cx, "새 폴더"));
}

#[gpui_kit::test]
fn delete_does_nothing_with_nothing_chosen(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click_with(cx, "whitelist.json", ctrl());
    run.press(cx, "escape");
    run.press(cx, "delete");
    run.click_with(cx, "eula.txt", ctrl());
    run.click_with(cx, "eula.txt", ctrl());
    run.press(cx, "delete");
    assert!(run.changes().is_empty(), "{:?}", run.changes());
}

// Undo and its notice belong to a server

#[gpui_kit::test]
fn undo_stays_with_its_server(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    assert!(run.offers(cx, "되돌리기"));
    run.click(cx, "모드 실험실, 꺼짐");
    assert!(!run.offers(cx, "되돌리기"), "the notice goes");
    run.click(cx, "파일 목록");
    run.press(cx, "ctrl-z");
    assert!(!run.there("whitelist.json"));
    run.click(cx, "참나무 마을, 켜짐");
    run.click_with(cx, "eula.txt", ctrl());
    run.press(cx, "ctrl-z");
    assert!(run.there("whitelist.json"));
}

#[gpui_kit::test]
fn what_ends_elsewhere_gives_no_notice_there(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.hold_file_changes();
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    run.click(cx, "모드 실험실, 꺼짐");
    run.backend.release_file_changes();
    cx.run_until_parked();
    assert!(!run.offers(cx, "되돌리기"));
    assert_eq!(run.recounts(), 1, "it counts where it was begun");
    run.click(cx, "참나무 마을, 켜짐");
    run.click_with(cx, "eula.txt", ctrl());
    run.press(cx, "ctrl-z");
    assert!(run.there("whitelist.json"));
}

// What Windows' own program is given

#[gpui_kit::test]
fn what_is_not_known_to_be_data_is_only_shown(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.put_data(OAK, "thing.xyz", 100);
    run.backend.put_data(OAK, "shot.png", 100);
    run.later(cx, 2000);
    run.click(cx, "thing.xyz");
    assert_eq!(run.opened(), [Place::Show(at("thing.xyz"))]);
    assert!(run.shows(cx, "XYZ 파일은 열지 않고 탐색기에서 보여줍니다"));
    run.click(cx, "shot.png");
    assert!(run.shows(
        cx,
        "shot.png 파일을 Windows에서 정해진 프로그램으로 열까요?"
    ));
    assert!(run.shows(cx, "PNG 파일"));
}

// Reading the folder

#[gpui_kit::test]
fn a_folder_is_read_once_at_a_time(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.hold_file_lists();
    run.later(cx, 2000);
    let read = run.lists();
    run.set_state(cx, RunState::Stopped);
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    run.later(cx, 6000);
    assert_eq!(run.lists(), read, "one is out already");
    run.backend.release_file_lists();
    cx.run_until_parked();
    assert_eq!(run.lists(), read + 1, "and one more, for what changed");
}

#[gpui_kit::test]
fn what_changes_out_of_sight_is_read_once_when_seen(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.hold_file_changes();
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    run.click(cx, "현황");
    let read = run.lists();
    run.set_state(cx, RunState::Stopped);
    run.backend.release_file_changes();
    cx.run_until_parked();
    run.later(cx, 6000);
    assert_eq!(run.lists(), read, "not behind another page");
    run.click(cx, "파일");
    assert_eq!(run.lists(), read + 1);

    let window = run.open(cx);
    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    cx.run_until_parked();
    let read = run.lists();
    run.set_state(cx, running());
    run.later(cx, 6000);
    assert_eq!(run.lists(), read, "not while the window is not seen");
    cx.simulate_window_visibility_change(window, WindowVisibility::Visible);
    cx.run_until_parked();
    assert_eq!(run.lists(), read + 1);
}

#[gpui_kit::test]
fn a_search_that_fails_says_so(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.fail_file_search(OAK);
    run.click(cx, "이름으로 찾기");
    run.type_text(cx, "paper");
    run.later(cx, 500);
    assert!(!run.shows(cx, "찾는 이름이 없습니다"));
    assert!(run.shows(cx, "권한"), "{:?}", run.names(cx));
}

// What is seen of the focus

fn marked(run: &Run, cx: &mut TestAppContext) -> bool {
    run.step(cx, |window, _| window.try_find("list-mark").is_some())
}

#[gpui_kit::test]
fn the_list_marks_the_focus_when_its_row_is_out_of_sight(cx: &mut TestAppContext) {
    let run = files(cx);
    for ix in 0..60 {
        run.backend.put_file(OAK, &format!("note-{ix:02}.txt"), "");
    }
    run.later(cx, 2000);
    run.click_with(cx, "config", ctrl());
    run.press(cx, "down");
    assert!(!marked(&run, cx), "the row shows it");
    run.step(cx, |window, cx| {
        let delta = ScrollDelta::Pixels(point(px(0.), px(-800.)));
        window.scroll("file-list", delta, cx);
    });
    // A key that moves nothing.
    run.press(cx, "x");
    assert!(marked(&run, cx));
}

#[gpui_kit::test]
fn row_actions_go_with_the_focus(cx: &mut TestAppContext) {
    let run = files(cx);
    let seen = |run: &Run, cx: &mut TestAppContext| {
        run.step(cx, |window, _| window.find("actions:config").visible())
    };
    // To the list by the keyboard, and to its first row.
    for _ in 0..30 {
        run.press(cx, "tab");
        let at_list = run.step(cx, |window, _| {
            window.find_by_label("파일 목록").focused() == Some(true)
        });
        if at_list {
            break;
        }
    }
    run.press(cx, "down");
    assert!(seen(&run, cx));
    // On to the row's own buttons, which stay.
    run.press(cx, "tab");
    assert!(seen(&run, cx));
    // And past them.
    run.press(cx, "tab");
    run.press(cx, "tab");
    assert!(!seen(&run, cx));
}

#[gpui_kit::test]
fn a_save_asked_for_during_a_failed_one_is_still_made(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.edit(cx, "#1\n");
    run.backend.fail_file_writes(OAK, 1);
    run.backend.hold_file_writes();
    run.press(cx, "ctrl-s");
    run.edit(cx, "#2\n");
    run.press(cx, "ctrl-s");
    run.backend.release_file_writes();
    cx.run_until_parked();
    assert_eq!(writes(&run), 2);
    assert!(run.text_of("server.properties").starts_with("#2\n#1\n"));
}

#[gpui_kit::test]
fn who_waits_to_leave_hears_why_the_save_failed(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.edit(cx, "#1\n");
    run.backend.fail_file_writes(OAK, 1);
    run.backend.hold_file_writes();
    run.press(cx, "ctrl-s");
    run.click(cx, "현황");
    run.backend.release_file_writes();
    cx.run_until_parked();
    assert!(run.shows(cx, ASKS));
    assert!(run.shows(cx, "파일을 읽거나 쓸 권한이 없습니다."));
    run.answer(cx, "저장");
    assert_eq!(run.page(cx), Page::Overview);
    assert!(run.text_of("server.properties").starts_with("#1\n"));
}

// Round 2

#[gpui_kit::test]
fn what_is_changed_during_a_reload_is_not_exchanged(cx: &mut TestAppContext) {
    let run = conflicted(cx);
    run.backend.hold_file_reads();
    run.click(cx, "새로 불러오기");
    run.edit(cx, "#typed\n");
    assert!(run.editor(cx).starts_with("#typed\n#mine\n"));
    run.backend.release_file_reads();
    cx.run_until_parked();
    assert!(run.shows(cx, "그사이 글이 바뀌어 새로 불러오지 않았습니다"));
    assert!(run.shows(cx, "다른 곳에서 이 파일이 바뀌었습니다"));
    assert!(run.editor(cx).starts_with("#typed\n#mine\n"));

    // Who waits to leave is asked.
    run.backend.hold_file_reads();
    run.click(cx, "새로 불러오기");
    run.edit(cx, "#again\n");
    run.click(cx, "현황");
    run.backend.release_file_reads();
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Files);
    assert!(run.shows(cx, ASKS));
    assert!(run.shows(cx, "그사이 글이 바뀌어 새로 불러오지 않았습니다"));
}

#[gpui_kit::test]
fn a_reload_that_fails_keeps_the_undo_steps(cx: &mut TestAppContext) {
    let run = conflicted(cx);
    run.backend.hold_file_reads();
    run.backend.put_data(OAK, "server.properties", 100);
    run.click(cx, "새로 불러오기");
    run.backend.release_file_reads();
    cx.run_until_parked();
    run.answer(cx, "닫기");
    run.click(cx, EDITOR);
    for _ in 0..3 {
        run.press(cx, "ctrl-z");
    }
    assert!(run.editor(cx).starts_with("motd="));
}

#[gpui_kit::test]
fn a_late_file_does_not_take_the_place_of_a_search_or_a_name(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.hold_file_reads();
    run.click(cx, "eula.txt");
    run.click(cx, "이름으로 찾기");
    run.backend.release_file_reads();
    cx.run_until_parked();
    assert!(run.has(cx, "찾기 닫기"));
    assert!(!run.has(cx, "파일 닫기"));
    run.press(cx, "escape");

    run.backend.hold_file_reads();
    run.click(cx, "eula.txt");
    run.press(cx, "f2");
    run.backend.release_file_reads();
    cx.run_until_parked();
    assert!(!run.has(cx, "파일 닫기"));
}

/// The files page with a question about `eula.txt`, which is dropped on it.
fn asked_about_eula(cx: &mut TestAppContext) -> Run {
    let run = files(cx);
    run.drop_files(cx, &["eula.txt"]);
    run
}

#[gpui_kit::test]
fn a_later_try_to_replace_asks_anew_about_another_file(cx: &mut TestAppContext) {
    let run = asked_about_eula(cx);
    run.backend.hold_in_use(OAK, "eula.txt", 3);
    run.answer(cx, "바꾸기");
    run.backend
        .put_file(OAK, "eula.txt", "eula=true\n# others\n");
    run.later(cx, 2000);
    assert_eq!(run.text_of("eula.txt"), "eula=true\n# others\n");
    assert!(run.shows(cx, "eula.txt이(가) 이미 있습니다"));
    run.answer(cx, "바꾸기");
    run.later(cx, 2000);
    assert_eq!(run.text_of("eula.txt"), "");
}

#[gpui_kit::test]
fn a_server_that_starts_while_the_folder_is_looked_at_stops_the_try(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.hold_in_use(OAK, "eula.txt", 3);
    run.click(cx, "휴지통으로 보내기, eula.txt");
    run.backend.hold_file_lists();
    run.later(cx, 200);
    run.set_state(cx, running());
    run.backend.release_file_lists();
    cx.run_until_parked();
    run.later(cx, 2000);
    assert!(run.there("eula.txt"));
    assert!(run.shows(cx, "서버가 켜지거나 꺼져서 그만두었습니다"));
    assert_eq!(run.changes().len(), 1);
}

#[gpui_kit::test]
fn a_yes_to_a_world_is_not_used_after_the_server_started(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, "이름 바꾸기, world");
    run.press(cx, "ctrl-a");
    run.type_text(cx, "old");
    run.press(cx, "enter");
    run.set_state(cx, running());
    run.answer(cx, "이름 바꾸기");
    assert!(run.changes().is_empty(), "{:?}", run.changes());
    assert!(run.shows(cx, "서버가 켜지거나 꺼져서 그만두었습니다"));
}

#[gpui_kit::test]
fn a_yes_to_a_world_is_not_used_on_something_else(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, "휴지통으로 보내기, world");
    run.backend.put_data(OAK, "world", 100);
    run.answer(cx, "휴지통으로 보내기");
    assert!(run.changes().is_empty(), "{:?}", run.changes());
    assert!(run.shows(cx, "world이(가) 그사이 바뀌어 그만두었습니다"));
}

#[gpui_kit::test]
fn a_yes_to_deleting_for_good_is_not_used_on_another_file(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.refuse_bin(OAK, "eula.txt");
    run.click(cx, "휴지통으로 보내기, eula.txt");
    run.backend
        .put_file(OAK, "eula.txt", "eula=true\n# another\n");
    run.answer(cx, "완전히 지우기");
    assert!(run.there("eula.txt"));
    assert!(run.shows(cx, "eula.txt이(가) 그사이 바뀌어 그만두었습니다"));
}

/// Whatever takes the user to another server, its page shows its own files, and what
/// was typed is there again at its own server.
#[gpui_kit::test]
fn an_editor_is_never_shown_under_another_server(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "server.properties");
    run.type_text(cx, "#kept\n");
    let choose = |cx: &mut TestAppContext, id: &str| {
        run.model.update(cx, |model, cx| {
            model.set_edited(false);
            model.select(id, cx);
        });
        cx.run_until_parked();
    };
    choose(cx, "build");
    assert!(!run.has(cx, "파일 닫기"));
    assert!(!run.shows(cx, "저장하지 않음"));
    assert_eq!(run.location(cx), "건축 서버");
    choose(cx, OAK);
    assert!(run.editor(cx).starts_with("#kept\n"));
    run.click(cx, "현황");
    assert!(run.shows(cx, "저장하지 않은 내용이 있습니다"));
}

// A card in the place of the page

#[gpui_kit::test]
fn nothing_is_read_behind_the_card_of_a_server_that_cannot_be_read(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.break_server("lab", BrokenWhy::Unreadable);
    run.model.update(cx, |model, cx| model.reload(cx));
    cx.run_until_parked();
    run.click(cx, "모드 실험실, 열 수 없음");
    let read = run.lists();
    run.later(cx, 6000);
    assert_eq!(run.lists(), read, "the chosen server has no files page");
    run.click(cx, "참나무 마을, 켜짐");
    assert_eq!(run.lists(), read + 1);

    // One that runs and can no longer be read has a card too.
    run.backend.break_server(OAK, BrokenWhy::Unreadable);
    run.model.update(cx, |model, cx| model.reload(cx));
    cx.run_until_parked();
    let read = run.lists();
    run.later(cx, 6000);
    assert_eq!(run.lists(), read);
}

// Two of one name

const ONE: &str = r"D:\받은 것\하나\eula.txt";
const TWO: &str = r"D:\받은 것\둘\eula.txt";

fn replaced(run: &Run) -> Vec<PathBuf> {
    run.backend
        .file_imports(OAK)
        .into_iter()
        .filter(|(_, on_conflict)| *on_conflict == OnConflict::Replace)
        .flat_map(|(sources, _)| sources)
        .collect()
}

#[gpui_kit::test]
fn two_files_of_one_name_are_each_a_choice(cx: &mut TestAppContext) {
    let run = files(cx);
    run.drop_paths(cx, &[ONE, TWO]);
    assert!(run.shows(cx, "하나 폴더") && run.shows(cx, "둘 폴더"));
    assert!(run.has(cx, "둘 다 두기, eula.txt, 하나 폴더"));
    run.click(cx, "바꾸기, eula.txt, 둘 폴더");
    run.answer(cx, "넣기");
    assert_eq!(replaced(&run), [PathBuf::from(TWO)]);
    assert!(run.there("eula (2).txt"));
}

#[gpui_kit::test]
fn only_one_of_two_files_of_one_name_replaces(cx: &mut TestAppContext) {
    let run = files(cx);
    run.drop_paths(cx, &[ONE, TWO]);
    run.click(cx, "바꾸기, eula.txt, 둘 폴더");
    run.click(cx, "바꾸기, eula.txt, 하나 폴더");
    run.answer(cx, "넣기");
    assert_eq!(replaced(&run), [PathBuf::from(ONE)]);
}

#[gpui_kit::test]
fn two_new_files_of_one_name_are_both_kept_without_a_question(cx: &mut TestAppContext) {
    let run = files(cx);
    run.drop_paths(cx, &[r"D:\하나\new.txt", r"D:\둘\new.txt"]);
    assert!(run.there("new.txt") && run.there("new (2).txt"));
}

#[gpui_kit::test]
fn a_missing_import_destination_does_not_adopt_a_new_run(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.drop_files(cx, &["whitelist.json"]);
    run.backend.remove_file(OAK, "whitelist.json");
    run.set_state(cx, running());
    run.answer(cx, "바꾸기");

    assert!(!run.there("whitelist.json"), "{:?}", run.changes());
    assert_eq!(run.backend.file_imports(OAK).len(), 1);
    assert!(run.shows(cx, "서버가 켜지거나 꺼져서 그만두었습니다"));
}

#[gpui_kit::test]
fn a_run_during_import_conflict_discovery_voids_the_drop(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.hold_file_lists();
    run.drop_files(cx, &["whitelist.json", "new.txt"]);
    run.set_state(cx, running());
    run.set_state(cx, RunState::Stopped);
    run.backend.release_file_lists();
    cx.run_until_parked();

    assert!(run.shows(cx, "서버가 켜지거나 꺼져서 그만두었습니다"));
    assert!(!run.offers(cx, "둘 다 두기"));
    assert!(!run.there("new.txt"));
    assert_eq!(run.backend.file_imports(OAK).len(), 1);
}

#[gpui_kit::test]
fn files_chosen_in_the_picker_keep_the_run_through_the_conflict_question(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "파일 넣기");
    cx.simulate_path_prompt_response(|_: &PathPromptOptions| {
        Some(vec![PathBuf::from(r"D:\받은 것\whitelist.json")])
    });
    cx.run_until_parked();
    run.set_state(cx, RunState::Stopped);
    run.answer(cx, "둘 다 두기");

    assert_eq!(run.backend.file_imports(OAK).len(), 1);
    assert!(!run.there("whitelist (2).json"));
    assert!(run.shows(cx, "서버가 켜지거나 꺼져서 그만두었습니다"));
}

#[gpui_kit::test]
fn a_rewrite_of_the_same_size_is_not_deleted_for_good(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.refuse_bin(OAK, "whitelist.json");
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    // The demo entry is a text file of 1 KiB, written several days earlier.
    let new_text = " ".repeat(1024);
    run.backend.put_file(OAK, "whitelist.json", &new_text);
    run.answer(cx, "완전히 지우기");

    assert_eq!(run.changes().len(), 1, "{:?}", run.changes());
    assert_eq!(run.text_of("whitelist.json"), new_text);
    assert!(run.shows(cx, "whitelist.json이(가) 그사이 바뀌어 그만두었습니다"));
}

#[gpui_kit::test]
fn undo_keeps_going_when_the_server_starts_between_restores(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.backend.refuse_bin(OAK, "bukkit.yml");
    for name in ["bukkit.yml", "server.properties", "whitelist.json"] {
        run.click_with(cx, name, ctrl());
    }
    run.press(cx, "delete");
    run.answer(cx, "취소");
    run.backend.hold_file_changes();
    run.answer(cx, "되돌리기");
    assert_eq!(
        usize::from(run.there("server.properties")) + usize::from(run.there("whitelist.json")),
        1
    );
    run.set_state(cx, running());
    run.backend.release_file_changes();
    cx.run_until_parked();

    assert!(run.there("server.properties") && run.there("whitelist.json"));
    assert!(!run.shows(cx, "되돌리지 못했습니다"));
}

#[gpui_kit::test]
fn undo_can_retry_only_what_stayed_in_the_bin(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.keep_in_bin(OAK, "whitelist.json");
    for name in ["server.properties", "whitelist.json"] {
        run.click_with(cx, name, ctrl());
    }
    run.press(cx, "delete");
    run.answer(cx, "되돌리기");
    assert!(run.there("server.properties") && !run.there("whitelist.json"));
    assert!(run.shows(cx, "휴지통에 남았습니다: whitelist.json"));
    run.backend.allow_restore(OAK, "whitelist.json");
    run.answer(cx, "되돌리기");
    assert!(run.there("whitelist.json"));
    assert!(!run.shows(cx, "되돌리지 못했습니다"));
}

#[gpui_kit::test]
fn failed_reload_shows_what_to_do_even_if_the_text_was_edited(cx: &mut TestAppContext) {
    let run = conflicted(cx);
    run.backend.put_data(OAK, "server.properties", 100);
    run.backend.hold_file_reads();
    run.click(cx, "새로 불러오기");
    run.edit(cx, "#kept\n");
    run.backend.release_file_reads();
    cx.run_until_parked();

    assert!(run.shows(cx, "글 파일이 아니라 여기서 고칠 수 없습니다"));
    assert!(run.shows(cx, "Windows에서 정해진 프로그램으로 여세요"));
    run.answer(cx, "닫기");
    assert!(run.editor(cx).starts_with("#kept\n"));
}

#[gpui_kit::test]
fn queued_search_does_not_call_the_backend_behind_the_unreadable_server_card(
    cx: &mut TestAppContext,
) {
    let run = files(cx);
    run.click(cx, "이름으로 찾기");
    run.type_text(cx, "paper");
    run.backend.break_server(OAK, BrokenWhy::Unreadable);
    run.model.update(cx, |model, cx| model.reload(cx));
    cx.run_until_parked();
    assert!(!run.has(cx, "찾기 닫기"));
    run.later(cx, 500);

    assert!(
        !run.file_calls()
            .iter()
            .any(|call| matches!(call, FileCall::Search(_)))
    );
}

// What the check of the screens found

#[gpui_kit::test]
fn a_list_longer_than_its_card_has_a_scroll_bar(cx: &mut TestAppContext) {
    let demo = DemoBackend::mockup();
    for n in 0..60 {
        demo.put_file("oak", &format!("note-{n}.txt"), "a");
    }
    let run = launch(cx, demo);
    run.click(cx, "파일");
    let painted = run.step(cx, |window, _| common::has_thumb(window, "file-card"));
    assert!(painted, "without scrolling");
}

#[gpui_kit::test]
fn a_new_version_of_the_app_waits_for_a_change_of_files_on_any_page(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.set_state(OAK, RunState::Stopped);
    run.backend.set_jobs(Vec::new());
    cx.run_until_parked();
    let holds = |cx: &mut TestAppContext| cx.read(|cx| run.model.read(cx).holds_update(cx));
    run.backend.hold_file_changes();
    run.click(cx, "휴지통으로 보내기, whitelist.json");
    run.click(cx, "현황");
    assert_eq!(holds(cx), Some("옮기던 파일을 다 옮기면 바꿉니다"));
    run.backend.release_file_changes();
    cx.run_until_parked();
    // The notice offers the way back, and goes by itself.
    assert_eq!(holds(cx), Some("하던 일이 끝나면 바꿉니다"));
    run.later(cx, 10_000);
    assert_eq!(holds(cx), None);
}

// Leaving the page

#[gpui_kit::test]
fn the_page_begins_at_the_server_folder_again_after_another_page(cx: &mut TestAppContext) {
    let run = files(cx);
    run.backend.put_file(OAK, "config/deeper/note.txt", "a");
    for other in ["현황", "홈", "서버 추가", "구동기 설정"] {
        run.later(cx, 2000);
        run.click(cx, "config");
        run.click(cx, "deeper");
        assert_eq!(run.location(cx), "참나무 마을 / config / deeper");
        run.click(cx, "note.txt");
        run.click(cx, "파일 닫기");
        run.click_with(cx, "note.txt", ctrl());

        run.click(cx, other);
        run.backend.hold_file_lists();
        // Not every page has the server's menu.
        if other != "현황" {
            run.click(cx, "참나무 마을, 켜짐");
        }
        run.click(cx, "파일");
        assert_eq!(run.location(cx), "참나무 마을", "after {other}");
        assert_eq!(run.rows(cx), Vec::<String>::new(), "no old list");
        run.backend.release_file_lists();
        cx.run_until_parked();
        assert!(!run.chosen(cx, "config"));
    }
}

#[gpui_kit::test]
fn a_file_and_a_search_are_left_with_the_page(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "config");
    run.click(cx, "paper-global.yml");
    run.click(cx, "현황");
    run.click(cx, "파일");
    assert!(!run.has(cx, "파일 닫기"));
    assert_eq!(run.location(cx), "참나무 마을");

    run.click(cx, "이름으로 찾기");
    run.type_text(cx, "paper");
    run.later(cx, 500);
    run.click(cx, "현황");
    run.click(cx, "파일");
    assert!(!run.has(cx, "찾기 닫기"));
    assert!(run.has(cx, "server.properties"));
}

#[gpui_kit::test]
fn text_that_stayed_is_there_on_coming_back(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "config");
    run.click(cx, "paper-global.yml");
    run.edit(cx, "#kept\n");
    // Past the question, as no way of the app's own does.
    run.model.update(cx, |model, cx| {
        model.set_edited(false);
        model.open(Page::Overview, cx);
    });
    cx.run_until_parked();
    run.click(cx, "파일");
    assert!(run.editor(cx).starts_with("#kept\n"));
    assert_eq!(run.location(cx), "참나무 마을 / config / paper-global.yml");
}

#[gpui_kit::test]
fn a_window_that_is_not_seen_keeps_its_folder(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "config");
    let window = run.open(cx);
    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    cx.run_until_parked();
    run.set_state(cx, RunState::Stopped);
    cx.simulate_window_visibility_change(window, WindowVisibility::Visible);
    cx.run_until_parked();
    assert_eq!(run.location(cx), "참나무 마을 / config");
}

#[gpui_kit::test]
fn a_removal_is_undone_after_the_page_was_left(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "config");
    run.click(cx, "휴지통으로 보내기, paper-global.yml");
    run.click(cx, "현황");
    run.click(cx, "파일");
    assert_eq!(run.location(cx), "참나무 마을");
    run.answer(cx, "되돌리기");
    assert!(run.there("config/paper-global.yml"));
}

#[gpui_kit::test]
fn taken_names_and_folders_break_into_lines(cx: &mut TestAppContext) {
    let run = files(cx);
    let names = [
        "server-utility-plugin-with-a-very-long-shared-beginning-first.jar",
        "server-utility-plugin-with-a-very-long-shared-beginning-second.jar",
    ];
    run.drop_files(cx, &names);
    // Once more: now both are taken.
    run.drop_files(cx, &names);
    let (name, button) = run.step(cx, |window, _| {
        let name = window.find(("files-line", 0usize)).bounds();
        let button = window.find_by_label(&format!("둘 다 두기, {}", names[0]));
        (name, button.bounds())
    });
    assert!(name.size.height > button.size.height, "{name:?}");
    run.answer(cx, "취소");

    let folder = "a-folder-with-a-very-long-name-where-the-first-copy-was-kept";
    let first = format!(r"D:\{folder}-one\eula.txt");
    let second = format!(r"D:\{folder}-two\eula.txt");
    run.drop_paths(cx, &[&first, &second]);
    let (from, one_line) = run.step(cx, |window, _| {
        let from = window.find(("files-from", 0usize)).bounds();
        (from, window.find(("files-line", 0usize)).bounds())
    });
    assert!(from.size.height > one_line.size.height, "{from:?}");
}

/// Whether the list of so many taken names has a bar.
fn taken_has_bar(cx: &mut TestAppContext, count: usize) -> bool {
    let run = files(cx);
    let names: Vec<String> = (0..count).map(|ix| format!("copy-{ix:02}.txt")).collect();
    let dropped: Vec<&str> = names.iter().map(String::as_str).collect();
    run.drop_files(cx, &dropped);
    run.drop_files(cx, &dropped);
    run.step(cx, |window, _| {
        common::thumb_of(window, "taken", mcsm_ui::tokens::color::MUTE).is_some()
    })
}

#[gpui_kit::test]
fn taken_names_that_are_cut_off_have_a_bar(cx: &mut TestAppContext) {
    assert!(taken_has_bar(cx, 14));
}

#[gpui_kit::test]
fn taken_names_that_are_seen_whole_have_no_bar(cx: &mut TestAppContext) {
    assert!(!taken_has_bar(cx, 2));
}

#[gpui_kit::test]
fn the_taken_name_with_the_keyboard_is_in_sight(cx: &mut TestAppContext) {
    let run = files(cx);
    let names: Vec<String> = (0..14).map(|ix| format!("copy-{ix:02}.txt")).collect();
    let dropped: Vec<&str> = names.iter().map(String::as_str).collect();
    run.drop_files(cx, &dropped);
    run.drop_files(cx, &dropped);
    let mut reached = 0;
    for _ in 0..40 {
        run.press(cx, "tab");
        let seen = run.step(cx, |window, _| {
            let list = window.find("taken").bounds();
            names.iter().enumerate().find_map(|(ix, name)| {
                let choice = window.find_by_label(&format!("둘 다 두기, {name}"));
                (choice.focused() == Some(true)).then(|| (ix, list, choice.bounds()))
            })
        });
        let Some((ix, list, choice)) = seen else {
            continue;
        };
        assert!(
            choice.top() >= list.top() && choice.bottom() <= list.bottom(),
            "row {ix}: {choice:?} in {list:?}"
        );
        reached = reached.max(ix);
    }
    assert_eq!(reached, 13);
}

#[gpui_kit::test]
fn the_editor_comes_up_and_so_does_the_folder_behind_it(cx: &mut TestAppContext) {
    let run = files(cx);
    let top = |cx: &mut TestAppContext, id: &'static str| {
        run.step(cx, |window, _| window.find(id).bounds().top())
    };
    let listed = top(cx, "file-card");
    cx.update(|cx| cx.set_reduce_motion(false));
    assert_eq!(top(cx, "file-card"), listed, "what is there does not move");
    // The list of another folder, and the line to type a name in, are there at
    // once and in their place.
    run.click(cx, "config");
    assert_eq!(top(cx, "file-card"), listed);
    run.click(cx, "이름으로 찾기");
    assert_eq!(top(cx, "file-card"), listed);
    run.click(cx, "찾기 닫기");
    run.click(cx, "참나무 마을");

    run.click(cx, "server.properties");
    let first = top(cx, "editor-card");
    run.later(cx, 300);
    assert_eq!(
        first,
        top(cx, "editor-card") + mcsm_ui::tokens::size::ARRIVE
    );
    run.click(cx, "파일 닫기");
    assert_eq!(top(cx, "file-card"), listed + mcsm_ui::tokens::size::ARRIVE);
    run.later(cx, 300);
    assert_eq!(top(cx, "file-card"), listed);
}

#[gpui_kit::test]
fn the_word_of_files_going_in_comes_little_by_little(cx: &mut TestAppContext) {
    let run = files(cx);
    cx.update(|cx| cx.set_reduce_motion(false));
    let paths = ExternalPaths(vec![PathBuf::from(r"D:\받은 것\new.txt")].into());
    let position = run.step(cx, |window, cx| {
        let position = window.find_by_label("파일 목록").bounds().center();
        let entered = FileDropEvent::Entered { position, paths };
        window.dispatch_event(entered.to_platform_input(), cx);
        position
    });
    // Before the folder has answered: the word is there, the buttons stay.
    let (word, buttons) = run.step(cx, |window, cx| {
        let before = window.find_by_label("새 폴더").bounds();
        let submit = FileDropEvent::Submit { position };
        window.dispatch_event(submit.to_platform_input(), cx);
        window.render_frame(cx);
        let word = window.find("importing").bounds().top();
        (word, (before, window.find_by_label("새 폴더").bounds()))
    });
    assert_eq!(buttons.0, buttons.1);
    let stands = run.step(cx, |window, _| window.find_by_label("새 폴더").bounds());
    // Half of its own height below, where it opens from.
    assert!(word >= stands.center().y - px(1.), "{word:?} {stands:?}");
}

#[gpui_kit::test]
fn a_name_that_is_looked_for_first_says_that_it_is(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "이름으로 찾기");
    assert!(!run.has(cx, "찾는 중"), "nothing is looked for yet");
    run.type_text(cx, "paper");
    assert!(run.has(cx, "찾는 중"));
    run.later(cx, 500);
    assert!(!run.has(cx, "찾는 중"));
}

#[gpui_kit::test]
fn the_choice_with_the_keyboard_is_in_sight_in_a_line_taller_than_the_list(
    cx: &mut TestAppContext,
) {
    let run = files(cx);
    let shared = ["a-shared-folder-with-a-really-long-name-that-goes-on-and-on-and-on"; 30];
    let shared = shared.join("\\");
    let path = |first: &str| format!(r"D:\{first}\{shared}\eula.txt");
    run.drop_paths(cx, &[&path("one"), &path("two")]);
    let names = ["one", "two"].map(|first| format!("eula.txt, {first}\\{shared} 폴더"));
    let mut reached = 0;
    for _ in 0..12 {
        run.press(cx, "tab");
        let seen = run.step(cx, |window, _| {
            let list = window.find("taken").bounds();
            let from = window.find(("files-from", 0usize)).bounds();
            assert!(from.size.height > list.size.height, "{from:?}");
            names.iter().enumerate().find_map(|(ix, name)| {
                let choice = window.find_by_label(&format!("둘 다 두기, {name}"));
                (choice.focused() == Some(true)).then(|| (ix, list, choice.bounds()))
            })
        });
        let Some((ix, list, choice)) = seen else {
            continue;
        };
        assert!(
            choice.top() >= list.top() && choice.bottom() <= list.bottom(),
            "row {ix}: {choice:?} in {list:?}"
        );
        reached |= 1 << ix;
    }
    assert_eq!(reached, 3, "both lines were reached");
}

#[gpui_kit::test]
fn a_search_that_was_broken_off_is_asked_again(cx: &mut TestAppContext) {
    let run = files(cx);
    run.click(cx, "이름으로 찾기");
    run.type_text(cx, "paper");
    run.backend.break_server(OAK, BrokenWhy::Unreadable);
    run.model.update(cx, |model, cx| model.reload(cx));
    cx.run_until_parked();
    run.later(cx, 500);
    run.backend.mend_server(OAK);
    run.model.update(cx, |model, cx| model.reload(cx));
    cx.run_until_parked();
    run.later(cx, 500);

    assert!(!run.has(cx, "찾는 중"));
    assert!(
        run.file_calls()
            .iter()
            .any(|call| matches!(call, FileCall::Search(_))),
        "{:?}",
        run.file_calls()
    );
}
