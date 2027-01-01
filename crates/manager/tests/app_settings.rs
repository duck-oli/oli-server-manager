//! The settings of the app itself, and what one of them does: the PC stays awake
//! while a server runs. Against a backend that keeps everything in memory.
//! Nothing here touches the disk, the network or a server.

use std::{
    cell::{Cell, RefCell},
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
    backup::keep::Doomed,
    model::JavaVendor,
    run::RunState,
    schedule::{Clock as _, Local, WindowsClock},
    store::{CloseBehavior, Pace},
};
use mcsm_manager::{
    AppModel, Backend as _, Desktop, Notification, Page, ParentFolder, Part,
    demo::{Call, DemoBackend},
    open_main_window,
};
use serde_json::Value as Json;

mod common;

const OAK: &str = "oak";
const LAB: &str = "lab";
const BUILD: &str = "build";
const PACE: &str = "성능 정보를 읽는 간격";
/// The parts in the list at the left of the page.
const PARTS: [&str; 5] = ["일반", "서버", "백업", "Java와 폴더", "정보"];
const JAVA: &str = "Java와 폴더";

#[derive(Default)]
struct FakeDesktop {
    quits: Cell<usize>,
    /// What it was told about keeping the PC awake, oldest first.
    awake: RefCell<Vec<bool>>,
    /// Whether Windows says no to that.
    refuses_awake: Cell<bool>,
}

impl Desktop for FakeDesktop {
    fn quit(&self, _: &mut App) {
        self.quits.set(self.quits.get() + 1);
    }

    fn notify(&self, _: Notification) {}

    fn set_live(&self, _: usize) {}

    fn keep_awake(&self, on: bool) -> bool {
        self.awake.borrow_mut().push(on);
        !self.refuses_awake.get()
    }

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

    /// Answers the question for a path that is open.
    fn pick(&self, cx: &mut TestAppContext, path: &str) {
        let path = PathBuf::from(path);
        cx.simulate_path_prompt_response(move |_: &PathPromptOptions| Some(vec![path.clone()]));
        cx.run_until_parked();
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

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| !window.find_all_by_label(name).is_empty())
    }

    /// Chooses a part in the list at the left of the app's settings. A mark
    /// adds to its name.
    fn part(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .find_all_by_role(Role::Tab)
                .into_iter()
                .find(|tab| tab.label().is_some_and(|label| label.starts_with(name)))
                .unwrap_or_else(|| panic!("no part is called {name}"));
            let at = found.bounds().center();
            click_at(window, at, cx);
        });
    }

    /// The names in the list at the left, and of those the chosen ones.
    fn parts(&self, cx: &mut TestAppContext) -> (Vec<String>, Vec<String>) {
        self.step(cx, |window, _| {
            let tabs = window.find_all_by_role(Role::Tab);
            let name = |label: Option<&str>| label.unwrap_or_default().to_string();
            let all = tabs.iter().map(|tab| name(tab.label())).collect();
            let chosen = tabs
                .iter()
                .filter(|tab| tab.selected() == Some(true))
                .map(|tab| name(tab.label()))
                .collect();
            (all, chosen)
        })
    }

    fn focused(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window
                .try_find_by_label(name)
                .is_some_and(|found| found.focused() == Some(true))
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

    fn calls(&self) -> Vec<Call> {
        self.backend.calls()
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

fn has_thumb(run: &Run, cx: &mut TestAppContext, id: &'static str) -> bool {
    run.step(cx, |window, _| common::has_thumb(window, id))
}

fn resize(run: &Run, cx: &mut TestAppContext, width: f32, height: f32) {
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn app_settings_are_saved(cx: &mut TestAppContext) {
    let backend = Rc::new(DemoBackend::settings_mockup());
    let run = launch_with(cx, backend.clone());
    run.click(cx, "구동기 설정");
    assert!(run.checked(cx, "백그라운드에서 계속 실행"));
    run.click(cx, "서버도 함께 끄기");
    assert_eq!(run.backend.settings_now().close, CloseBehavior::StopServers);
    run.part(cx, JAVA);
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
    again.part(cx, JAVA);
    assert!(again.checked(cx, "Adoptium"));
    assert!(again.shows(cx, r"D:\servers"));
}

#[gpui_kit::test]
fn servers_dir_change_affects_new_only(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    run.part(cx, JAVA);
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
fn how_often_the_readings_come_is_chosen_in_the_app_settings(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    assert_eq!(run.backend.settings_now().look_pace, Pace::Second);
    assert!(run.checked(cx, "1초"));
    // The title and the choices say it all.
    assert!(!run.shows(cx, "짧게 하면"));
    for name in ["백그라운드에서 계속 실행", "서버도 함께 끄기"] {
        assert_eq!(run.description(cx, name), "", "{name}");
    }
    // Below the card about closing, in the same part.
    let (heading, pace) = run.step(cx, |window, _| {
        let headings = window.find_all_by_role(Role::Heading);
        let heading = headings
            .iter()
            .find(|one| one.label() == Some("창을 닫을 때"))
            .map(|one| one.bounds().top());
        let groups = window.find_all_by_role(Role::RadioGroup);
        let pace = groups
            .iter()
            .find(|one| one.label() == Some(PACE))
            .map(|one| one.bounds().top());
        (heading, pace)
    });
    assert!(heading.is_some() && pace.is_some() && heading < pace);
    // Of the choices of Java only the one with a rule of its own says more.
    run.part(cx, JAVA);
    assert_eq!(run.description(cx, "Adoptium"), "");
    assert_eq!(
        run.description(cx, "Mojang"),
        "1.16.5 이하 서버는 Adoptium을 씁니다"
    );
    run.part(cx, "일반");

    for (name, pace) in [
        ("0.5초", Pace::HalfSecond),
        ("2초", Pace::TwoSeconds),
        ("5초", Pace::FiveSeconds),
        ("1초", Pace::Second),
    ] {
        run.click(cx, name);
        for other in ["0.5초", "1초", "2초", "5초"] {
            assert_eq!(run.checked(cx, other), other == name, "{other}");
        }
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
    run.click(cx, "0.5초");

    assert!(
        run.shows(cx, "설정을 저장하지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
    run.answer(cx, "닫기");
    assert!(run.checked(cx, "1초"));
    assert!(!run.checked(cx, "0.5초"));
    assert_eq!(run.backend.settings_now().look_pace, Pace::Second);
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
    run.part(cx, JAVA);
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
    run.part(cx, "정보");
    assert!(run.shows(cx, concat!("버전 ", env!("CARGO_PKG_VERSION"))));
    run.click(cx, "기록 폴더 열기");
    assert!(run.calls().contains(&Call::OpenLogs));
}

#[gpui_kit::test]
fn the_licenses_open(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    run.part(cx, "정보");
    run.click(cx, "라이선스 보기");
    assert!(run.calls().contains(&Call::OpenNotices));
    assert!(!run.shows(cx, "열지 못했습니다"));

    run.backend.fail_next_open(mcsm_manager::OpenError::Failed);
    run.click(cx, "라이선스 보기");
    assert!(run.shows(cx, "라이선스 파일을 열지 못했습니다."));
}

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
    run.part(cx, JAVA);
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
    run.part(cx, JAVA);
    run.click(cx, "Adoptium");
    run.backend.release_saves();
    cx.run_until_parked();

    run.answer(cx, "닫기");
    assert!(run.checked(cx, "Adoptium"));
    run.part(cx, "일반");
    assert!(run.checked(cx, "백그라운드에서 계속 실행"));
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
    run.part(cx, JAVA);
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
fn app_settings_longer_than_the_page_have_a_scroll_bar(cx: &mut TestAppContext) {
    let run = launch(cx, stopped_demo());
    // Lower than the app lets its window be: the longest part fits in that.
    resize(&run, cx, 940., 440.);
    run.click(cx, "구동기 설정");
    run.part(cx, JAVA);
    assert!(has_thumb(&run, cx, "app-settings-page"));
    resize(&run, cx, 1100., 1600.);
    assert!(!has_thumb(&run, cx, "app-settings-page"));
}

#[gpui_kit::test]
fn the_choices_of_app_settings_have_names(cx: &mut TestAppContext) {
    let run = settings(cx);
    run.click(cx, "구동기 설정");
    let of = |cx: &mut TestAppContext, role: Role| {
        run.step(cx, |window, _| {
            window
                .find_all_by_role(role)
                .iter()
                .map(|group| group.label().unwrap_or_default().to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(of(cx, Role::TabList), ["분류"]);
    assert_eq!(of(cx, Role::RadioGroup), ["창을 닫을 때", PACE]);
    run.part(cx, JAVA);
    assert_eq!(of(cx, Role::RadioGroup), ["Java"]);
}

// The switches and the limit of the backups.

const REVIVE: &str = "비정상 종료되면 다시 켜기";
const LOOK: &str = "켤 때 접속 주소 확인";
const KEEP_AWAKE: &str = "서버가 켜져 있으면 절전 막기";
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

/// The same with a part of them chosen.
fn app_settings_at(cx: &mut TestAppContext, backend: Rc<DemoBackend>, part: &str) -> Run {
    let run = app_settings(cx, backend);
    run.part(cx, part);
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
    assert!(run.shows(cx, WITH_WINDOWS_NOTE), "{:?}", run.names(cx));
    assert!(!run.checked(cx, WITH_WINDOWS));
    run.click(cx, WITH_WINDOWS);
    assert!(run.checked(cx, WITH_WINDOWS));
    assert_eq!(count_of(&run, &Call::StartWithWindows(true)), 1);

    run.part(cx, "서버");
    assert!(!run.checked(cx, REVIVE));
    run.click(cx, REVIVE);
    assert!(run.checked(cx, REVIVE));
    assert!(run.backend.settings_now().restart_after_crash);

    // Opened anew, both are as they were left.
    let again = app_settings(cx, backend);
    assert!(again.checked(cx, WITH_WINDOWS));
    again.click(cx, WITH_WINDOWS);
    again.part(cx, "서버");
    assert!(again.checked(cx, REVIVE));
    again.click(cx, REVIVE);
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

    run.part(cx, "서버");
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
    let demo = Rc::new(DemoBackend::settings_mockup());
    let run = app_settings_at(cx, demo, "서버");
    tab_to(&run, cx, REVIVE);
    run.press(cx, "space");
    assert!(run.backend.settings_now().restart_after_crash);
    run.press(cx, "enter");
    assert!(!run.backend.settings_now().restart_after_crash);

    run.part(cx, "일반");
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
    let run = app_settings_at(cx, backend, "백업");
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

/// A backup of a server that a limit deletes, made at three in the morning.
fn doomed(server: &str, day: u8) -> Doomed {
    let local = Local {
        year: 2025,
        month: 1,
        day,
        hour: 3,
        minute: 0,
        second: 0,
        weekday: 0,
    };
    Doomed {
        server: server.to_string(),
        id: format!("{server}-{day}"),
        at: WindowsClock.system(&local).expect("a time there is"),
    }
}

const SEE_DOOMED: &str = "지울 백업 보기";
const CHANGED: &str = "그사이 지울 백업이 바뀌었습니다.";

#[gpui_kit::test]
fn what_the_total_deletes_is_seen_by_server_and_date(cx: &mut TestAppContext) {
    let backend = Rc::new(DemoBackend::settings_mockup());
    backend.set_total_backup_doomed(vec![doomed("lab", 3), doomed("oak", 6), doomed("oak", 5)]);
    let run = app_settings_at(cx, backend, "백업");
    run.click(cx, LIMIT);
    assert!(run.shows(cx, &goes(3)));
    let early = "2025년 1월 5일 03:00";
    assert!(!run.has(cx, early), "only when it is asked for");

    run.click(cx, SEE_DOOMED);
    let tops = run.step(cx, |window, _| {
        let names = [
            "참나무 마을",
            early,
            "2025년 1월 6일 03:00",
            "모드 실험실",
            "2025년 1월 3일 03:00",
        ];
        names.map(|name| {
            let of_dialog = window
                .find_all_by_label(name)
                .into_iter()
                .find(|found| format!("{:?}", found.path()).contains("dialog-"));
            let found = of_dialog.unwrap_or_else(|| panic!("the window has no {name}"));
            f32::from(found.bounds().top())
        })
    });
    // By server, as they stand at the left, and the oldest of each first.
    assert!(tops.windows(2).all(|two| two[0] < two[1]), "{tops:?}");

    run.click(cx, SEE_DOOMED);
    assert!(!run.has(cx, early));
}

#[gpui_kit::test]
fn a_total_that_would_delete_other_backups_by_now_is_asked_again(cx: &mut TestAppContext) {
    let backend = Rc::new(DemoBackend::settings_mockup());
    backend.set_total_backup_doomed(vec![doomed("oak", 5)]);
    let run = app_settings_at(cx, backend, "백업");
    run.click(cx, LIMIT);
    run.click(cx, SEE_DOOMED);
    assert!(!run.shows(cx, CHANGED));

    // Another goes with it by the time the answer comes.
    run.backend
        .set_total_backup_doomed(vec![doomed("oak", 5), doomed("oak", 6)]);
    read_question(cx);
    run.answer(cx, SHRINK);
    assert_eq!(limit_of(&run), None, "not what was agreed to");
    assert!(run.shows(cx, CHANGED), "{:?}", run.names(cx));
    assert!(run.shows(cx, &goes(2)));
    assert!(run.has(cx, "2025년 1월 6일 03:00"), "the list stays open");
    // The same again: kept.
    read_question(cx);
    run.answer(cx, SHRINK);
    assert_eq!(limit_of(&run), Some(100));
    assert!(!run.shows(cx, "지워집니다"));

    // Where nothing goes any more, it is kept without asking.
    run.backend.set_total_backup_doomed(vec![doomed("oak", 6)]);
    type_limit(&run, cx, "50");
    run.backend.set_total_backup_doomed(Vec::new());
    read_question(cx);
    run.answer(cx, SHRINK);
    assert_eq!(limit_of(&run), Some(50));
    assert!(!run.shows(cx, "지워집니다"));
}

#[gpui_kit::test]
fn only_a_whole_number_of_gigabytes_is_taken_as_the_limit(cx: &mut TestAppContext) {
    let run = app_settings_at(cx, limited(100), "백업");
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
    let run = app_settings_at(cx, backend, "백업");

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
    let run = app_settings_at(cx, backend, "백업");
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
    // What was entered is kept, and asked about once the user is back at it.
    run.click(cx, "구동기 설정");
    assert!(!run.shows(cx, "지워집니다"), "{:?}", run.names(cx));
    run.part(cx, "백업");
    assert_eq!(run.value(cx, LIMIT_GB), "10");
    run.backend.release_total_backup_deletes();
    cx.run_until_parked();
    assert!(run.shows(cx, &goes(3)), "{:?}", run.names(cx));
    run.answer(cx, "취소");
    assert_eq!(run.value(cx, LIMIT_GB), "100");
    assert_eq!(limit_of(&run), Some(100));
}

#[gpui_kit::test]
fn a_limit_is_not_lost_by_choosing_another_section(cx: &mut TestAppContext) {
    let backend = limited(100);
    backend.hold_total_backup_deletes();
    backend.set_total_backup_doomed(vec![doomed("oak", 5)]);
    let run = app_settings_at(cx, backend, "백업");
    let away_and_back = |cx: &mut TestAppContext| {
        run.part(cx, "일반");
        run.backend.release_total_backup_deletes();
        cx.run_until_parked();
        assert!(!run.shows(cx, "지워집니다"), "{:?}", run.names(cx));
        assert_eq!(limit_of(&run), Some(100));
        run.part(cx, "백업");
        assert_eq!(run.value(cx, LIMIT_GB), "10");
        run.backend.release_total_backup_deletes();
        cx.run_until_parked();
    };
    type_limit(&run, cx, "10");
    away_and_back(cx);
    assert!(run.shows(cx, &goes(1)), "{:?}", run.names(cx));
    assert!(!run.shows(cx, CHANGED));

    // Also after a yes, where something else would go by now.
    run.backend
        .set_total_backup_doomed(vec![doomed("oak", 5), doomed("oak", 6)]);
    read_question(cx);
    run.answer(cx, SHRINK);
    away_and_back(cx);
    assert!(run.shows(cx, CHANGED), "{:?}", run.names(cx));
    assert!(run.shows(cx, &goes(2)));
    read_question(cx);
    run.answer(cx, SHRINK);
    run.backend.release_total_backup_deletes();
    cx.run_until_parked();
    assert_eq!(limit_of(&run), Some(10));
}

#[gpui_kit::test]
fn a_limit_that_cannot_be_saved_goes_back(cx: &mut TestAppContext) {
    let run = app_settings_at(cx, limited(100), "백업");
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
    let run = app_settings_at(cx, backend, "백업");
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
    let run = app_settings_at(cx, backend, "백업");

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

// The list at the left

/// The name of the button of the rail while there is a newer version.
const DOT: &str = "구동기 설정, 새 버전 있음";

#[gpui_kit::test]
fn the_list_names_the_parts_and_general_is_open(cx: &mut TestAppContext) {
    let run = app_settings(cx, Rc::new(DemoBackend::settings_mockup()));
    let (all, chosen) = run.parts(cx);
    assert_eq!(all, PARTS);
    assert_eq!(chosen, ["일반"]);
}

#[gpui_kit::test]
fn each_part_has_what_the_design_puts_there(cx: &mut TestAppContext) {
    let run = app_settings(cx, Rc::new(DemoBackend::settings_mockup()));
    let version = concat!("버전 ", env!("CARGO_PKG_VERSION"));
    let holds: [(&str, &[&str]); 5] = [
        ("일반", &["창을 닫을 때", WITH_WINDOWS, PACE]),
        ("서버", &[KEEP_AWAKE, REVIVE, LOOK]),
        ("백업", &[LIMIT]),
        (
            JAVA,
            &[
                "Java",
                "만들 폴더 바꾸기",
                "Java 폴더 바꾸기",
                "캐시 폴더 바꾸기",
                "보관한 코어 비우기",
            ],
        ),
        ("정보", &[version, "기록 폴더 열기", "라이선스 보기"]),
    ];
    for (part, _) in holds {
        run.part(cx, part);
        assert_eq!(run.parts(cx).1, [part]);
        for (of, names) in holds {
            for name in names {
                assert_eq!(run.has(cx, name), of == part, "{name} in {part}");
            }
        }
    }
}

#[gpui_kit::test]
fn the_parts_are_chosen_with_the_keyboard(cx: &mut TestAppContext) {
    let run = app_settings(cx, Rc::new(DemoBackend::settings_mockup()));
    tab_to(&run, cx, "일반");
    run.press(cx, "down");
    assert_eq!(run.parts(cx).1, ["서버"]);
    assert!(run.has(cx, KEEP_AWAKE));
    run.press(cx, "up");
    assert_eq!(run.parts(cx).1, ["일반"]);
}

#[gpui_kit::test]
fn coming_back_begins_at_general_again(cx: &mut TestAppContext) {
    let demo = Rc::new(DemoBackend::settings_mockup());
    let run = app_settings_at(cx, demo, "백업");
    open_again(&run, cx);
    assert_eq!(run.parts(cx).1, ["일반"]);
}

#[gpui_kit::test]
fn the_button_with_a_dot_leads_to_the_part_about_the_new_version(cx: &mut TestAppContext) {
    let run = launch_with(cx, Rc::new(DemoBackend::update_mockup()));
    run.click(cx, DOT);
    let (all, chosen) = run.parts(cx);
    assert_eq!(chosen, [all[4].clone()]);
    assert!(all[4].starts_with("정보"), "{all:?}");
    // The dot is in the list too, and said.
    assert!(all[4].contains("새 소식"), "{all:?}");
    assert_eq!(all[..4], PARTS[..4]);

    // Left for another part and come back to by the button: there again.
    run.part(cx, "일반");
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Overview, cx));
    });
    cx.run_until_parked();
    run.click(cx, DOT);
    assert!(run.parts(cx).1[0].starts_with("정보"));
}

/// Windows builds the window some time after it was asked for, and `--demo` asks
/// for its part in between.
#[gpui_kit::test]
fn a_part_asked_for_before_the_window_is_there_is_shown_in_it(cx: &mut TestAppContext) {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(DemoBackend::settings_mockup());
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
        model.update(cx, |model, cx| {
            model.open(Page::AppSettings, cx);
            model.show_part(Part::Java, cx);
        });
        model
    });
    cx.run_until_parked();
    cx.update(|cx| open_main_window(&model, cx));
    cx.run_until_parked();
    let run = Run {
        backend,
        desktop,
        model,
    };
    assert_eq!(run.parts(cx).1, [JAVA]);

    // A server runs, so the app stays. Its next window begins at the first part.
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert!(run.window(cx).is_none());
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert_eq!(run.parts(cx).1, ["일반"]);
}

#[gpui_kit::test]
fn a_version_that_comes_meanwhile_moves_nothing(cx: &mut TestAppContext) {
    let demo = Rc::new(DemoBackend::settings_mockup());
    let run = app_settings_at(cx, demo, "서버");
    run.backend.set_update(Some("9.9.9"));
    cx.executor().advance_clock(Duration::from_secs(24 * 3600));
    cx.run_until_parked();
    let (all, chosen) = run.parts(cx);
    assert!(all[4].contains("새 소식"), "{all:?}");
    assert_eq!(chosen, ["서버"]);
    // Pressing the button of the page that is shown is no coming back.
    run.click(cx, DOT);
    assert_eq!(run.parts(cx).1, ["서버"]);
}

#[gpui_kit::test]
fn the_switch_of_staying_awake_is_written_at_once_and_goes_back(cx: &mut TestAppContext) {
    let demo = stopped_demo();
    demo.set_state(LAB, running());
    let run = app_settings_at(cx, Rc::new(demo), "서버");
    assert!(run.checked(cx, KEEP_AWAKE));
    assert_eq!(told(&run), [true]);

    run.click(cx, KEEP_AWAKE);
    assert!(!run.checked(cx, KEEP_AWAKE));
    assert!(!run.backend.settings_now().keep_awake);
    assert_eq!(told(&run), [true, false]);

    run.backend.fail_next_settings_save(refused());
    run.click(cx, KEEP_AWAKE);
    assert!(run.shows(cx, NOT_SAVED), "{:?}", run.names(cx));
    run.answer(cx, "닫기");
    assert!(!run.checked(cx, KEEP_AWAKE));
    assert!(!run.backend.settings_now().keep_awake);
}

#[gpui_kit::test]
fn what_is_typed_as_the_limit_is_taken_when_the_part_is_left(cx: &mut TestAppContext) {
    let run = app_settings_at(cx, limited(100), "백업");
    run.fill(cx, LIMIT_GB, "200");
    run.part(cx, "일반");
    assert_eq!(limit_of(&run), Some(200));
}

// The PC stays awake while a server runs

/// Every server of the mockup turned off.
fn all_off() -> Rc<DemoBackend> {
    let demo = DemoBackend::settings_mockup();
    for id in [OAK, LAB, BUILD] {
        demo.set_state(id, RunState::Stopped);
    }
    Rc::new(demo)
}

/// What Windows was told so far.
fn told(run: &Run) -> Vec<bool> {
    run.desktop.awake.borrow().clone()
}

fn switch_awake(run: &Run, cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        run.model.update(cx, |model, cx| {
            model.change_settings(move |settings| settings.keep_awake = on, cx);
        });
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_pc_stays_awake_while_a_server_runs(cx: &mut TestAppContext) {
    let run = launch_in(cx, all_off());
    assert!(told(&run).is_empty(), "{:?}", told(&run));
    let since = SystemTime::now();

    run.set_state(cx, OAK, RunState::Starting { since });
    assert_eq!(told(&run), [true], "from the start on");
    run.set_state(cx, OAK, running());
    run.set_state(cx, LAB, running());
    run.set_state(
        cx,
        OAK,
        RunState::Stopping {
            since,
            overdue: false,
        },
    );
    run.set_state(cx, OAK, RunState::Stopped);
    assert_eq!(told(&run), [true], "the other one still runs");
    run.set_state(cx, LAB, RunState::Stopped);
    assert_eq!(told(&run), [true, false]);

    // One that runs outside the app counts too.
    run.set_state(cx, LAB, RunState::Left { since });
    assert_eq!(told(&run), [true, false, true]);

    // Switched off, it is free to sleep at once, whatever starts.
    switch_awake(&run, cx, false);
    run.set_state(cx, OAK, running());
    assert_eq!(told(&run), [true, false, true, false]);
    switch_awake(&run, cx, true);
    assert_eq!(told(&run), [true, false, true, false, true]);

    run.set_state(cx, OAK, RunState::Stopped);
    run.set_state(cx, LAB, RunState::Stopped);
    assert_eq!(told(&run), [true, false, true, false, true, false]);
}

#[gpui_kit::test]
fn what_windows_refuses_is_asked_again_while_it_is_needed(cx: &mut TestAppContext) {
    let run = launch_in(cx, all_off());
    let since = SystemTime::now();
    let wait = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
    };
    run.desktop.refuses_awake.set(true);
    run.set_state(cx, OAK, RunState::Starting { since });
    assert_eq!(told(&run), [true]);
    run.set_state(cx, OAK, running());
    assert_eq!(told(&run), [true, true], "at the next change");
    wait(cx);
    wait(cx);
    assert_eq!(told(&run), [true; 4], "and each minute");

    run.desktop.refuses_awake.set(false);
    wait(cx);
    assert_eq!(told(&run), [true; 5]);
    wait(cx);
    run.set_state(cx, LAB, running());
    assert_eq!(told(&run), [true; 5], "taken, it is not asked again");

    // What is needed no more is not asked for.
    run.set_state(cx, OAK, RunState::Stopped);
    run.set_state(cx, LAB, RunState::Stopped);
    run.desktop.refuses_awake.set(true);
    run.set_state(cx, OAK, running());
    run.set_state(cx, OAK, RunState::Stopped);
    let before = told(&run);
    wait(cx);
    assert_eq!(told(&run), before);
}

#[gpui_kit::test]
fn a_switch_that_was_left_off_is_heeded_from_the_start(cx: &mut TestAppContext) {
    let backend = all_off();
    let mut settings = backend.settings_now();
    settings.keep_awake = false;
    backend.set_settings(settings);
    backend.set_state(OAK, running());
    let run = launch_in(cx, backend);
    assert!(told(&run).is_empty(), "{:?}", told(&run));

    switch_awake(&run, cx, true);
    assert_eq!(told(&run), [true]);
    // A write that fails puts the switch back, and Windows is told so.
    run.backend.fail_next_settings_save(refused());
    switch_awake(&run, cx, false);
    assert_eq!(told(&run), [true, false, true]);
}

#[gpui_kit::test]
fn a_long_path_is_one_line_and_whole_under_the_mouse(cx: &mut TestAppContext) {
    let long = format!(r"D:\{}끝 폴더", "아주 긴 폴더 이름\\".repeat(12));
    let backend = DemoBackend::settings_mockup();
    let mut settings = backend.settings_now();
    settings.servers_dir = PathBuf::from(long);
    backend.set_settings(settings);
    let run = launch(cx, backend);
    run.click(cx, "구동기 설정");
    run.part(cx, JAVA);
    run.step(cx, |window, cx| {
        let line = window.find("servers-dir").bounds();
        assert!(line.size.height < px(30.), "{line:?}");
        window.hover("servers-dir", cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    run.step(cx, |window, _| assert!(window.try_find("tip").is_some()));
}

#[gpui_kit::test]
fn another_part_of_the_app_settings_comes_up_into_its_place(cx: &mut TestAppContext) {
    let run = app_settings(cx, Rc::new(stopped_demo()));
    let top = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            window.find("app-settings-page").bounds().top()
        })
    };
    let still = top(cx);
    cx.update(|cx| cx.set_reduce_motion(false));
    assert_eq!(top(cx), still, "what is there does not move");
    for part in ["백업", "정보", "일반"] {
        run.part(cx, part);
        assert_eq!(top(cx), still + mcsm_ui::tokens::size::ARRIVE, "{part}");
        cx.executor().advance_clock(mcsm_ui::tokens::motion::MOVE);
        assert_eq!(top(cx), still, "{part}");
    }
    // Without the animations of Windows it is in its place at once.
    cx.update(|cx| cx.set_reduce_motion(true));
    run.part(cx, "서버");
    assert_eq!(top(cx), still);
}
