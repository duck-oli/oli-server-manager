//! The page that makes a server or adds a folder, against a backend that only
//! remembers what it was asked. Nothing here touches the disk, the network or a
//! server.

use std::{
    path::PathBuf,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, MouseButton, MouseDownEvent,
    MouseUpEvent, PathPromptOptions, Pixels, PlatformInput, Role, SharedString, TestAppContext,
    VisualTestContext, Window, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    import::{Folder, Found},
    install::{InstallRequest, InstallWarning, Step},
    jobs::JobState,
    model::{ArclightLoader, JavaChoice, JavaVendor, LaunchSpec, ServerConfig, ServerKind},
    provider::{Build, Channel, GameVersion},
    run::{Problem, RunState, StartError},
    store::AppSettings,
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Page, ParentFolder,
    demo::{Call, DemoBackend},
    open_main_window,
    pages::add_server::{Field, plain_line, suggested_memory},
    win::local_time,
};
use mcsm_ui::tokens::{color, size as sizes};

mod common;

const DIALOG_ARMS: Duration = Duration::from_millis(600);
const EULA_TITLE: &str = "Minecraft EULA에 동의하시겠어요?";

struct NoDesktop;

impl Desktop for NoDesktop {
    fn quit(&self, _: &mut App) {}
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

/// Starts the app with a tall window, so that the whole form is on it.
fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    launch_sized(cx, backend, px(1100.), px(1400.))
}

fn launch_sized(
    cx: &mut TestAppContext,
    backend: DemoBackend,
    width: Pixels,
    height: Pixels,
) -> Run {
    let backend = Rc::new(backend);
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), Rc::new(NoDesktop), cx);
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run { backend, model };
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(width, height));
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

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        let key = key.to_string();
        self.step(cx, move |window, cx| window.press(&key, cx));
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| window.try_find_by_label(name).is_some())
    }

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    fn value(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            let found = window.find_by_label(name);
            found.value().unwrap_or_default().to_string()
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
        self.step(cx, |window, _| {
            let mut names = Vec::new();
            collect(&a11y_tree(window), &mut names);
            names
        })
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
    }

    /// The page for adding a server, by the button of the rail.
    fn add_page(&self, cx: &mut TestAppContext) {
        // With no server there is a second button of the same name.
        self.step(cx, |window, cx| window.click("add-server", cx));
    }

    /// Opens a list and takes one of it.
    fn choose(&self, cx: &mut TestAppContext, list: &str, option: &str) {
        self.click(cx, list);
        self.click(cx, option);
    }

    fn type_into(&self, cx: &mut TestAppContext, field: &str, text: &str) {
        self.click(cx, field);
        self.press(cx, "ctrl-a");
        if text.is_empty() {
            self.press(cx, "backspace");
        } else {
            let text = text.to_string();
            self.step(cx, move |window, cx| window.input(&text, cx));
        }
    }

    /// Waits until the dialog's consent button answers.
    fn wait_for_dialog(&self, cx: &mut TestAppContext) {
        cx.executor().advance_clock(DIALOG_ARMS);
        cx.run_until_parked();
    }

    /// [서버 만들기] and the yes of the dialog.
    fn make(&self, cx: &mut TestAppContext) {
        self.click(cx, "서버 만들기");
        self.wait_for_dialog(cx);
        self.click(cx, "동의하고 만들기");
    }

    fn pick_folder(&self, cx: &mut TestAppContext, dir: &str) {
        self.click(cx, "폴더 고르기");
        let dir = PathBuf::from(dir);
        cx.simulate_path_prompt_response(move |options: &PathPromptOptions| {
            assert!(options.directories);
            Some(vec![dir])
        });
        cx.run_until_parked();
    }

    /// Goes to "서버 불러오기" and chooses `dir`.
    fn add_folder(&self, cx: &mut TestAppContext, dir: &str) {
        self.add_page(cx);
        self.click(cx, "서버 불러오기");
        self.pick_folder(cx, dir);
    }

    fn installs(&self) -> Vec<InstallRequest> {
        self.backend.installs()
    }

    /// Looks into `dir` while a dialog of Windows is open over the page.
    fn look_at_from_code(&self, cx: &mut TestAppContext, dir: &str) {
        let dir = PathBuf::from(dir);
        cx.update(|cx| {
            let form = self.model.read(cx).add_form().clone();
            form.update(cx, |form, cx| form.choose_folder(dir, cx));
        });
        cx.run_until_parked();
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

fn version(id: &str, stable: bool) -> GameVersion {
    GameVersion {
        id: id.to_string(),
        stable,
    }
}

fn build(id: &str, channel: Channel) -> Build {
    Build {
        id: id.to_string(),
        channel,
        recommended: false,
    }
}

fn found() -> Found {
    Found {
        kind: Some(ServerKind::Paper),
        loader: None,
        game: Some("1.20.1".to_string()),
        build: Some("196".to_string()),
        java_major: Some(17),
        launch: vec![LaunchSpec::Jar {
            file: "paper-1.20.1-196.jar".to_string(),
        }],
        eula_accepted: false,
    }
}

fn saved_config() -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: "saved".to_string(),
        name: "옛 마을".to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: "1.20.1".to_string(),
        build: "196".to_string(),
        java: JavaChoice::Auto,
        java_major: 17,
        memory_mb: 4096,
        jvm_args: String::new(),
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        color: 0,
        settings_ready: true,
    }
}

const OLD: &str = r"C:\servers\old";

fn with_folder(folder: Folder) -> DemoBackend {
    let demo = DemoBackend::empty_mockup();
    demo.set_folder(OLD, Ok(folder));
    demo
}

#[test]
fn suggested_memory_leaves_room() {
    assert_eq!(suggested_memory(16384, ServerKind::Paper), 4096);
    assert_eq!(suggested_memory(16384, ServerKind::NeoForge), 6144); // mod loaders and Arclight
    assert_eq!(suggested_memory(8192, ServerKind::NeoForge), 4096); // never above half
    assert_eq!(suggested_memory(16384, ServerKind::Arclight), 6144);
    assert_eq!(suggested_memory(16384, ServerKind::Fabric), 6144);
    assert_eq!(suggested_memory(16384, ServerKind::Vanilla), 4096);
    // In steps of 512 MB, and at least 1 GB.
    assert_eq!(suggested_memory(7000, ServerKind::Paper), 3072);
    assert_eq!(suggested_memory(1500, ServerKind::Paper), 1024);
}

#[test]
fn installer_lines_are_plain() {
    assert_eq!(plain_line("\x1b[32mDone\x1b[0m\tnow\r"), "Done now");
    assert_eq!(plain_line("a\x00b\x07c\u{9b}31md"), "abcd");
    assert_eq!(plain_line("\x1b]0;title\x07x"), "x");
    assert_eq!(plain_line("한글 줄"), "한글 줄");
}

#[gpui_kit::test]
fn nine_kinds_with_plain_descriptions(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    let kinds = [
        "Vanilla", "Fabric", "Forge", "NeoForge", "Quilt", "Paper", "Spigot", "Purpur", "Arclight",
    ];
    let mut said = Vec::new();
    for kind in kinds {
        let description = run.description(cx, kind);
        assert!(!description.is_empty(), "{kind}");
        run.click(cx, kind);
        assert!(run.shows(cx, &description), "{kind}: {description}");
        assert!(!said.contains(&description), "{kind}: {description}");
        said.push(description);
    }
    assert!(said.contains(&"플러그인을 씁니다".to_string()));
}

#[gpui_kit::test]
fn arclight_asks_for_loader(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    let loaders = ["Forge 로더", "NeoForge 로더", "Fabric 로더"];
    for loader in loaders {
        assert!(!run.has(cx, loader), "{loader}");
    }
    run.click(cx, "Arclight");
    for loader in loaders {
        assert!(run.has(cx, loader), "{loader}");
    }
    run.type_into(cx, "이름", "섞은 서버");
    run.click(cx, "NeoForge 로더");
    run.make(cx);
    assert_eq!(run.installs()[0].kind, ServerKind::Arclight);
    assert_eq!(run.installs()[0].loader, Some(ArclightLoader::NeoForge));
    run.add_page(cx);
    run.click(cx, "Paper");
    assert!(!run.has(cx, "Forge 로더"));
}

#[gpui_kit::test]
fn test_versions_hidden_until_enabled(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    assert_eq!(run.value(cx, "버전"), "26.4.1");
    run.click(cx, "버전");
    assert!(run.has(cx, "1.21.11"));
    assert!(!run.has(cx, "26.4-rc-2"));
    run.press(cx, "escape");

    run.click(cx, "시험 버전도 보기");
    run.click(cx, "버전");
    assert!(run.has(cx, "26.4-rc-2"));
    assert!(run.has(cx, "1.21.11"));
    run.press(cx, "escape");

    // Test builds say so, both chosen and in the list.
    assert!(run.shows(cx, "빌드 90, 시험판"));
    run.click(cx, "빌드 바꾸기");
    run.click(cx, "빌드");
    assert!(run.has(cx, "89, 시험판"));
    run.press(cx, "escape");
    run.choose(cx, "버전", "1.20.1");
    assert!(!run.shows(cx, "시험판"));
}

#[gpui_kit::test]
fn lists_are_instant(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.hang_network();
    let run = launch(cx, demo);
    run.add_page(cx);
    for kind in ["Purpur", "Vanilla", "Paper"] {
        run.click(cx, kind);
        assert!(!run.value(cx, "버전").is_empty(), "{kind}");
        assert!(run.shows(cx, "빌드 "), "{kind}");
        assert!(!run.shows(cx, "불러오는 중"), "{kind}");
    }
    run.choose(cx, "버전", "1.12.2");
    assert!(run.shows(cx, "빌드 목록을 불러오는 중입니다"));
    assert!(
        run.backend
            .calls()
            .contains(&Call::RefreshBuilds(ServerKind::Paper, "1.12.2".into()))
    );
}

#[gpui_kit::test]
fn builds_are_asked_for_once_each(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.choose(cx, "버전", "1.20.1");
    run.choose(cx, "버전", "26.4.1");
    run.type_into(cx, "이름", "겨울 서버");
    let asked: Vec<Call> = run
        .backend
        .calls()
        .into_iter()
        .filter(|call| matches!(call, Call::RefreshBuilds(..)))
        .collect();
    assert_eq!(
        asked,
        [
            Call::RefreshBuilds(ServerKind::Paper, "26.4.1".into()),
            Call::RefreshBuilds(ServerKind::Paper, "1.20.1".into()),
            Call::RefreshBuilds(ServerKind::Paper, "26.4.1".into()),
        ]
    );
}

#[gpui_kit::test]
fn a_version_without_a_build_keeps_the_button_off(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_builds(ServerKind::Paper, None, "1.16.5", Some(Vec::new()));
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.choose(cx, "버전", "1.16.5");
    assert!(run.shows(cx, "이 버전에는 설치할 수 있는 빌드가 없습니다"));
    assert!(run.disabled(cx, "서버 만들기"));
    assert!(!run.has(cx, "빌드 바꾸기"));
    run.choose(cx, "버전", "1.20.1");
    assert!(!run.disabled(cx, "서버 만들기"));
}

#[gpui_kit::test]
fn refresh_keeps_selection(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    let run = launch_sized(cx, demo, px(940.), px(600.));
    run.add_page(cx);
    run.choose(cx, "버전", "1.20.1");
    run.click(cx, "빌드 바꾸기");
    run.choose(cx, "빌드", "132");
    let scrolled = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| window.find_by_label("버전").bounds().origin)
    };
    // Down to the end of the form.
    run.step(cx, |window, cx| {
        let delta = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-200.)));
        window.scroll("add-form", delta, cx);
    });
    let before = scrolled(cx);

    let versions = vec![
        version("26.5", true),
        version("26.4.1", true),
        version("1.20.1", true),
    ];
    run.backend
        .set_versions(ServerKind::Paper, None, versions, SystemTime::now());
    run.backend.set_builds(
        ServerKind::Paper,
        None,
        "1.20.1",
        Some(vec![
            build("134", Channel::Stable),
            build("133", Channel::Stable),
            build("132", Channel::Stable),
        ]),
    );
    run.backend.catalog_changes();
    cx.run_until_parked();
    assert_eq!(run.value(cx, "버전"), "1.20.1");
    assert_eq!(run.value(cx, "빌드"), "132");
    assert_eq!(scrolled(cx), before);
    assert!(!run.shows(cx, "목록에서 빠져"));

    // The chosen build is gone: the newest is taken, and that is said.
    run.backend.set_builds(
        ServerKind::Paper,
        None,
        "1.20.1",
        Some(vec![build("134", Channel::Stable)]),
    );
    run.backend.catalog_changes();
    cx.run_until_parked();
    assert_eq!(run.value(cx, "빌드"), "134");
    assert!(run.shows(
        cx,
        "고른 빌드 132이(가) 목록에서 빠져 최신 빌드로 바꿨습니다"
    ));
}

#[gpui_kit::test]
fn old_list_shows_time(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    let fetched = SystemTime::now() - Duration::from_secs(25 * 3600);
    let versions = vec![version("26.4.1", true)];
    demo.set_versions(ServerKind::Paper, None, versions, fetched);
    let run = launch(cx, demo);
    run.add_page(cx);
    let at = local_time(fetched);
    let said = format!(
        "{}월 {}일 {:02}:{:02}에 받은 목록입니다",
        at.wMonth, at.wDay, at.wHour, at.wMinute
    );
    assert!(run.shows(cx, &said), "{said}");
    // One of an hour ago says nothing.
    run.click(cx, "Purpur");
    assert!(!run.shows(cx, "받은 목록입니다"));
}

#[gpui_kit::test]
fn folder_can_be_chosen(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_parent(
        r"D:\locked",
        ParentFolder {
            writable: false,
            one_drive: false,
            own: false,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    demo.set_parent(
        r"D:\mc\.installing\a",
        ParentFolder {
            writable: true,
            one_drive: false,
            own: true,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    demo.set_parent(
        r"D:\OneDrive\servers",
        ParentFolder {
            writable: true,
            one_drive: true,
            own: false,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    assert!(run.shows(cx, r"C:\Users\me\MinecraftServers"));

    let pick = |cx: &mut TestAppContext, dir: &str| {
        run.click(cx, "만들 폴더 바꾸기");
        let dir = PathBuf::from(dir);
        cx.simulate_path_prompt_response(move |_| Some(vec![dir]));
        cx.run_until_parked();
    };
    pick(cx, r"D:\locked");
    assert!(run.shows(cx, "이 폴더에는 쓸 수 없습니다"));
    pick(cx, r"D:\mc\.installing\a");
    assert!(run.shows(cx, "매니저가 쓰는 폴더라 서버를 둘 수 없습니다"));
    pick(cx, r"D:\OneDrive\servers");
    assert!(run.shows(cx, "월드가 손상될 수 있어 다른 폴더를 권합니다"));
    assert!(!run.disabled(cx, "서버 만들기"));
    // A dialog that is closed without a folder changes nothing.
    run.click(cx, "만들 폴더 바꾸기");
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    assert!(run.shows(cx, r"D:\OneDrive\servers"));

    run.make(cx);
    assert_eq!(
        run.installs()[0].parent_dir,
        Some(PathBuf::from(r"D:\OneDrive\servers"))
    );
    // It was for this server only.
    assert_eq!(
        run.backend.settings_now().servers_dir,
        PathBuf::from(r"C:\Users\me\MinecraftServers")
    );
    run.backend
        .finish_job(run.backend.jobs_now()[0].id, Vec::new());
    cx.run_until_parked();
    run.add_page(cx);
    run.type_into(cx, "이름", "둘째");
    run.make(cx);
    assert_eq!(
        run.installs()[1].parent_dir,
        Some(PathBuf::from(r"C:\Users\me\MinecraftServers"))
    );
}

#[gpui_kit::test]
fn java_8_uses_adoptium(cx: &mut TestAppContext) {
    const WARNING: &str =
        "Mojang의 Java 8은 2015년 버전이라 보안 수정이 없고 네트워크 사용량을 볼 수 없습니다";
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    assert_eq!(run.value(cx, "Java"), "자동 (Mojang, Java 25)");
    run.choose(cx, "버전", "1.16.5");
    assert_eq!(run.value(cx, "Java"), "자동 (Adoptium, Java 8)");
    assert!(!run.shows(cx, WARNING));
    run.choose(cx, "Java", "Mojang");
    assert!(run.shows(cx, WARNING));
    run.type_into(cx, "이름", "옛 서버");
    run.make(cx);
    assert_eq!(
        run.installs()[0].java,
        JavaChoice::Vendor(JavaVendor::Mojang)
    );
}

#[gpui_kit::test]
fn a_java_of_this_pc_can_be_chosen(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_java_major(Some(17));
    let run = launch(cx, demo);
    run.add_page(cx);
    run.choose(cx, "Java", "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories);
        Some(vec![PathBuf::from(r"C:\jdk17\bin\java.exe")])
    });
    cx.run_until_parked();
    assert!(run.shows(cx, r"C:\jdk17\bin\java.exe"));
    // The version asks for more than this one is.
    assert!(run.shows(cx, "Java 17입니다. 이 버전에는 Java 25가 필요합니다"));
    run.type_into(cx, "이름", "겨울 서버");
    assert!(run.disabled(cx, "서버 만들기"));

    // One that will do.
    run.backend.set_java_major(Some(25));
    run.choose(cx, "Java", "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from(r"C:\jdk25\bin\java.exe")]));
    cx.run_until_parked();
    assert!(!run.shows(cx, "필요합니다"));
    run.make(cx);
    assert_eq!(
        run.installs()[0].java,
        JavaChoice::Custom {
            path: PathBuf::from(r"C:\jdk25\bin\java.exe")
        }
    );
}

/// What keeps the button off is said at the row of the Java.
#[gpui_kit::test]
fn a_java_that_is_too_old_is_said_beside_the_button_it_keeps_off(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_java_major(Some(17));
    let run = launch(cx, demo);
    run.add_page(cx);
    run.choose(cx, "Java", "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from(r"C:\jdk17\bin\java.exe")]));
    cx.run_until_parked();
    run.type_into(cx, "이름", "겨울 서버");

    assert!(run.shows(cx, "Java 17입니다. 이 버전에는 Java 25가 필요합니다"));
    assert!(run.disabled(cx, "서버 만들기"));
}

/// What a folder needs is only inferred: it is said, and it is the user's call.
#[gpui_kit::test]
fn a_folder_is_added_with_a_java_that_seems_too_old_and_is_told_so(cx: &mut TestAppContext) {
    let demo = with_folder(Folder::Server(found()));
    demo.set_java_major(Some(16));
    let run = launch(cx, demo);
    run.add_folder(cx, OLD);
    assert!(!run.disabled(cx, "이 폴더의 서버 추가"));
    run.choose(cx, "Java", "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from(r"C:\jdk16\bin\java.exe")]));
    cx.run_until_parked();

    assert!(run.shows(cx, "Java 16입니다. 이 버전에는 Java 17이 필요합니다"));
    assert!(!run.disabled(cx, "이 폴더의 서버 추가"));
}

#[gpui_kit::test]
fn a_file_that_is_no_java_is_not_taken(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_java_major(None);
    let run = launch(cx, demo);
    run.add_page(cx);
    run.choose(cx, "Java", "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from(r"C:\notepad.exe")]));
    cx.run_until_parked();
    assert!(run.shows(cx, "고른 파일은 쓸 수 있는 Java가 아닙니다."));
    assert_eq!(run.value(cx, "Java"), "자동 (Mojang, Java 25)");
}

#[gpui_kit::test]
fn eula_is_asked_when_making(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    assert!(
        !run.shows(cx, "EULA"),
        "there is no box to agree in the form"
    );
    run.type_into(cx, "이름", "겨울 서버");

    run.click(cx, "서버 만들기");
    assert!(run.shows(cx, EULA_TITLE));
    assert_eq!(cx.opened_url(), None);
    run.click(cx, "EULA 읽어 보기");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://aka.ms/MinecraftEULA")
    );
    run.click(cx, "취소");
    assert!(!run.shows(cx, EULA_TITLE));
    assert!(run.installs().is_empty());
    assert_eq!(run.value(cx, "이름"), "겨울 서버");

    // Enter twice: the focus is on the cancel button.
    run.click(cx, "서버 만들기");
    run.wait_for_dialog(cx);
    run.press(cx, "enter");
    run.press(cx, "enter");
    assert!(run.installs().is_empty());
    // Whatever that left open is closed.
    run.press(cx, "escape");
    assert!(!run.shows(cx, EULA_TITLE));
    assert!(run.installs().is_empty());

    // A click that was on its way when the dialog came does nothing.
    run.click(cx, "서버 만들기");
    run.click(cx, "동의하고 만들기");
    assert!(run.installs().is_empty());
    assert!(run.shows(cx, EULA_TITLE));
    run.wait_for_dialog(cx);
    // Nor does the second of a double click that began on the page.
    run.step(cx, |window, cx| {
        let position = window.find_by_label("동의하고 만들기").bounds().center();
        let down = MouseDownEvent {
            button: MouseButton::Left,
            position,
            click_count: 2,
            ..Default::default()
        };
        let up = MouseUpEvent {
            button: MouseButton::Left,
            position,
            click_count: 2,
            ..Default::default()
        };
        window.dispatch_event(PlatformInput::MouseDown(down), cx);
        window.dispatch_event(PlatformInput::MouseUp(up), cx);
    });
    assert!(run.installs().is_empty());
    run.click(cx, "동의하고 만들기");
    assert_eq!(run.installs().len(), 1);
    assert!(run.installs()[0].eula_accepted);
    assert!(!run.shows(cx, EULA_TITLE));

    // It is asked again for the next server.
    run.add_page(cx);
    run.type_into(cx, "이름", "둘째 서버");
    run.click(cx, "서버 만들기");
    assert!(run.shows(cx, EULA_TITLE));
    run.press(cx, "escape");
    assert_eq!(run.installs().len(), 1);
}

#[gpui_kit::test]
fn a_held_or_early_key_does_not_agree(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.click(cx, "서버 만들기");
    // Tab to the button at once, before anyone could have read the dialog.
    run.press(cx, "tab");
    run.press(cx, "enter");
    run.press(cx, "space");
    assert!(run.installs().is_empty());
    assert!(run.shows(cx, EULA_TITLE));
    // With the time to read it, the button works from the keyboard.
    run.wait_for_dialog(cx);
    run.press(cx, "enter");
    assert_eq!(run.installs().len(), 1);
    assert!(run.installs()[0].eula_accepted);
}

#[gpui_kit::test]
fn a_name_is_asked_for(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.click(cx, "서버 만들기");
    assert!(run.shows(cx, "이름을 적어 주세요"));
    assert!(!run.shows(cx, EULA_TITLE));
    run.type_into(cx, "이름", &"가".repeat(65));
    assert!(run.shows(cx, "이름은 64자까지 적을 수 있습니다"));
    run.click(cx, "서버 만들기");
    assert!(!run.shows(cx, EULA_TITLE));
    run.type_into(cx, "이름", "  겨울 서버  ");
    run.make(cx);
    assert_eq!(run.installs()[0].name, "겨울 서버");
}

#[gpui_kit::test]
fn memory_goes_in_steps_and_warns_over_half(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    assert!(run.shows(cx, "이 PC는 16 GB입니다"));
    assert!(run.shows(cx, "4 GB"));
    let slider = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            window.find_by_label("메모리").numeric_value()
        })
    };
    assert_eq!(slider(cx), Some(4096.));
    run.click(cx, "메모리");
    run.press(cx, "home");
    assert_eq!(slider(cx), Some(1024.));
    run.press(cx, "right");
    assert_eq!(slider(cx), Some(1536.));
    assert!(run.shows(cx, "1.5 GB"));
    assert!(!run.shows(cx, "절반"));
    run.press(cx, "end");
    assert_eq!(slider(cx), Some(14336.));
    assert!(run.shows(cx, "PC 메모리의 절반이 넘습니다"));
    // What the user chose stays when the kind changes.
    run.click(cx, "NeoForge");
    assert_eq!(slider(cx), Some(14336.));
    run.type_into(cx, "이름", "큰 서버");
    run.make(cx);
    assert_eq!(run.installs()[0].memory_mb, 14336);
}

#[gpui_kit::test]
fn memory_follows_the_kind_until_chosen(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.click(cx, "NeoForge");
    assert!(run.shows(cx, "6 GB"));
    run.click(cx, "Paper");
    assert!(run.shows(cx, "4 GB"));
}

#[gpui_kit::test]
fn spigot_warns_about_time(cx: &mut TestAppContext) {
    const WARNING: &str = "처음에는 오래 걸립니다";
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    assert!(!run.shows(cx, WARNING));
    run.click(cx, "Spigot");
    assert!(run.shows(cx, WARNING));
}

#[gpui_kit::test]
fn install_goes_to_downloads(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.add_server("oak", "참나무 마을");
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    assert_eq!(run.installs().len(), 1);

    assert!(
        run.has(cx, "겨울 서버, 만드는 중"),
        "the rail has the new one"
    );
    assert!(run.shows(cx, "다운로드, 받는 중"));
    // Other pages work meanwhile.
    run.click(cx, "참나무 마을, 꺼짐");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Overview);

    let job = run.backend.jobs_now()[0].id;
    run.backend.update_job(job, |job| {
        job.step = Step::Download;
        job.done = 33 * 1024 * 1024;
        job.total = Some(53 * 1024 * 1024);
    });
    run.click(cx, "겨울 서버, 만드는 중");
    assert!(run.shows(cx, "서버 파일 받는 중, 33 / 53 MB"));
    assert!(run.has(cx, "만들기 취소"));
    run.click(cx, "만들기 취소");
    assert!(run.backend.calls().contains(&Call::CancelJob(job)));
    // It leaves the rail, and what became of it stays on the page.
    assert!(!run.has(cx, "겨울 서버, 만드는 중"));
    assert!(run.shows(cx, "작업을 취소했습니다."));
    assert!(run.has(cx, "고쳐서 다시 만들기"));
}

#[gpui_kit::test]
fn a_new_server_takes_the_place_of_its_job(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.add_server("oak", "참나무 마을");
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    let top = |cx: &mut TestAppContext, name: &str| {
        run.step(cx, |window, _| window.find_by_label(name).bounds().origin)
    };
    let before = top(cx, "겨울 서버, 만드는 중");
    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
    assert_eq!(top(cx, "겨울 서버, 꺼짐"), before);
    assert!(!run.has(cx, "겨울 서버, 만드는 중"));
    // Being watched, it opens.
    cx.read(|cx| {
        let model = run.model.read(cx);
        assert_eq!(model.page(), Page::Overview);
        assert_eq!(model.selected().unwrap().name, "겨울 서버");
    });
    // The form is ready for the next one.
    run.add_page(cx);
    assert_eq!(run.value(cx, "이름"), "");
}

#[gpui_kit::test]
fn warnings_are_shown_with_the_result(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    run.backend
        .finish_job(job, vec![InstallWarning::NotVerified]);
    cx.run_until_parked();
    assert!(run.shows(cx, "서버를 다 만들었습니다"));
    assert!(run.shows(
        cx,
        "배포하는 곳이 확인값을 주지 않아 파일을 확인하지 못했습니다."
    ));
    run.click(cx, "서버 보기");
    cx.read(|cx| assert_eq!(run.model.read(cx).page(), Page::Overview));
}

#[gpui_kit::test]
fn installer_output_is_shown_on_demand(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.click(cx, "Spigot");
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    let lines: Vec<String> = (1..=60)
        .map(|n| format!("\x1b[32mline {n}\x1b[0m"))
        .collect();
    run.backend.set_output(job, lines);
    run.backend.update_job(job, |job| job.step = Step::Setup);
    cx.run_until_parked();
    assert!(run.shows(cx, "설치하는 중"));
    assert!(!run.shows(cx, "line 60"));
    run.click(cx, "설치 기록 보기");
    let lines: Vec<String> = run
        .names(cx)
        .into_iter()
        .filter(|name| name.starts_with("line "))
        .collect();
    let last_fifty: Vec<String> = (11..=60).map(|n| format!("line {n}")).collect();
    assert_eq!(lines, last_fifty);
    assert!(!run.shows(cx, "\x1b"));
    run.click(cx, "설치 기록 접기");
    assert!(!run.shows(cx, "line 60"));
}

#[gpui_kit::test]
fn failure_keeps_the_form(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.click(cx, "NeoForge");
    run.choose(cx, "버전", "1.20.1");
    run.click(cx, "빌드 바꾸기");
    run.choose(cx, "빌드", "2.0");
    run.type_into(cx, "이름", "모드 서버");
    run.click(cx, "메모리");
    run.press(cx, "right");
    run.make(cx);
    let first = run.installs()[0].clone();

    let job = run.backend.jobs_now()[0].id;
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();
    assert!(!run.has(cx, "모드 서버, 만드는 중"));
    assert!(run.shows(cx, "인터넷에 연결하지 못했습니다."));
    assert!(run.shows(cx, "인터넷 연결을 확인하고 다시 시도하세요."));

    // Something else is chosen meanwhile.
    run.add_page(cx);
    run.click(cx, "Paper");
    run.type_into(cx, "이름", "다른 것");
    assert!(run.shows(cx, "'모드 서버'를 만들지 못했습니다"));
    run.click(cx, "자세히 보기");
    run.click(cx, "고쳐서 다시 만들기");
    assert_eq!(run.value(cx, "이름"), "모드 서버");
    assert_eq!(run.value(cx, "버전"), "1.20.1");
    assert_eq!(run.value(cx, "빌드"), "2.0");
    run.make(cx);
    let second = run.installs()[1].clone();
    assert_eq!(second, first);
}

#[gpui_kit::test]
fn a_retry_keeps_what_it_was_made_of(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();
    run.click(cx, "다시 시도");
    assert!(run.backend.calls().contains(&Call::RetryJob(job)));
    let again = run.backend.jobs_now().last().unwrap().id;
    assert_ne!(again, job);
    assert!(run.has(cx, "겨울 서버, 만드는 중"));
    // The new try is watched, and fails too.
    run.backend.fail_job(again, Error::Offline);
    cx.run_until_parked();
    run.click(cx, "고쳐서 다시 만들기");
    assert_eq!(run.value(cx, "이름"), "겨울 서버");
}

#[gpui_kit::test]
fn what_was_chosen_stays(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.add_server("oak", "참나무 마을");
    let run = launch(cx, demo);
    run.add_page(cx);
    run.click(cx, "Purpur");
    run.choose(cx, "버전", "1.20.1");
    run.type_into(cx, "이름", "겨울 서버");
    run.click(cx, "참나무 마을, 꺼짐");
    run.add_page(cx);
    assert_eq!(run.value(cx, "이름"), "겨울 서버");

    assert_eq!(run.value(cx, "버전"), "1.20.1");

    // Also with the window closed and opened again. With a server running it
    // goes to the notification area.
    run.backend.set_state(
        "oak",
        RunState::Running {
            since: SystemTime::now(),
        },
    );
    cx.run_until_parked();
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert!(run.window(cx).is_none());
    cx.update(|cx| {
        run.model.update(cx, |model, cx| model.show_window(cx));
    });
    cx.run_until_parked();
    assert_eq!(run.value(cx, "이름"), "겨울 서버");
    assert_eq!(run.value(cx, "버전"), "1.20.1");
}

#[gpui_kit::test]
fn existing_folder_mode(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    assert!(run.has(cx, "새로 만들기"));
    assert!(!run.has(cx, "폴더 고르기"));
    run.click(cx, "서버 불러오기");
    assert!(run.has(cx, "폴더 고르기"));
    // The button says what it does: nothing more is said of the folder.
    assert!(!run.shows(cx, "그대로 씁니다"));
    assert!(!run.has(cx, "서버 만들기"));
}

#[gpui_kit::test]
fn saved_folder_comes_back_in_one_step(cx: &mut TestAppContext) {
    let run = launch(cx, with_folder(Folder::Saved(saved_config())));
    run.add_folder(cx, OLD);
    assert!(run.shows(cx, "옛 마을"));
    assert!(run.shows(cx, "Paper 1.20.1"));
    assert!(!run.shows(cx, "Java 옵션"));
    run.click(cx, "다시 추가");
    assert!(
        run.backend
            .calls()
            .contains(&Call::Relist(PathBuf::from(OLD)))
    );
    cx.read(|cx| {
        let model = run.model.read(cx);
        assert_eq!(model.selected().unwrap().name, "옛 마을");
        assert_eq!(model.page(), Page::Overview);
    });
}

#[gpui_kit::test]
fn saved_options_for_java_are_shown(cx: &mut TestAppContext) {
    let config = ServerConfig {
        jvm_args: "-javaagent:tool.jar".to_string(),
        java: JavaChoice::Custom {
            path: PathBuf::from(r"C:\somewhere\java.exe"),
        },
        ..saved_config()
    };
    let run = launch(cx, with_folder(Folder::Saved(config)));
    run.add_folder(cx, OLD);
    assert!(run.shows(cx, "-javaagent:tool.jar"));
    assert!(run.shows(cx, r"C:\somewhere\java.exe"));
    assert!(run.shows(cx, "믿는 폴더만 추가하세요"));
}

#[gpui_kit::test]
fn found_values_are_filled_in(cx: &mut TestAppContext) {
    const UNSURE: &str = "확인해 주세요";
    const MISSING: &str = "찾지 못했습니다. 직접 고르세요";
    let unknown = Found {
        kind: None,
        game: None,
        launch: vec![
            LaunchSpec::Jar {
                file: "a.jar".to_string(),
            },
            LaunchSpec::Jar {
                file: "b.jar".to_string(),
            },
        ],
        eula_accepted: true,
        ..found()
    };
    let demo = with_folder(Folder::Server(found()));
    demo.set_folder(r"C:\servers\unknown", Ok(Folder::Server(unknown)));
    let run = launch(cx, demo);
    run.add_folder(cx, OLD);
    assert_eq!(run.value(cx, "버전"), "1.20.1");
    assert_eq!(run.value(cx, "실행 파일"), "paper-1.20.1-196.jar");
    assert_eq!(run.value(cx, "이름"), "old");
    assert!(!run.shows(cx, UNSURE) && !run.shows(cx, MISSING));
    assert!(!run.disabled(cx, "이 폴더의 서버 추가"));

    run.pick_folder(cx, r"C:\servers\unknown");
    assert_eq!(run.value(cx, "이름"), "unknown");
    assert!(run.shows(cx, MISSING));
    assert!(run.disabled(cx, "이 폴더의 서버 추가"));
    run.click(cx, "Spigot");
    assert!(run.disabled(cx, "이 폴더의 서버 추가"), "and the version");
    run.choose(cx, "버전", "1.12.2");
    assert!(!run.shows(cx, MISSING));
    assert!(!run.disabled(cx, "이 폴더의 서버 추가"));
    // More than one file could be it: the first is only a guess.
    assert!(run.shows(cx, UNSURE));
    run.choose(cx, "실행 파일", "b.jar");
    assert!(!run.shows(cx, UNSURE));
    run.click(cx, "이 폴더의 서버 추가");
    let added = run.backend.imports();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].dir, PathBuf::from(r"C:\servers\unknown"));
    assert_eq!(added[0].kind, ServerKind::Spigot);
    assert_eq!(added[0].game, "1.12.2");
    assert_eq!(
        added[0].launch,
        LaunchSpec::Jar {
            file: "b.jar".to_string()
        }
    );
}

#[gpui_kit::test]
fn an_old_kind_told_by_its_name_is_marked(cx: &mut TestAppContext) {
    let old = Found {
        game: Some("1.16.5".to_string()),
        ..found()
    };
    let run = launch(cx, with_folder(Folder::Server(old)));
    run.add_folder(cx, OLD);
    assert!(run.shows(cx, "확인해 주세요"));
    // It is chosen all the same.
    assert!(!run.disabled(cx, "이 폴더의 서버 추가"));
    run.click(cx, "Purpur");
    assert!(!run.shows(cx, "확인해 주세요"));
}

#[gpui_kit::test]
fn a_jar_can_be_picked_when_none_was_found(cx: &mut TestAppContext) {
    let none = Found {
        launch: Vec::new(),
        eula_accepted: true,
        ..found()
    };
    let run = launch(cx, with_folder(Folder::Server(none)));
    run.add_folder(cx, OLD);
    assert!(run.shows(cx, "찾지 못했습니다. 직접 고르세요"));
    assert!(run.disabled(cx, "이 폴더의 서버 추가"));
    let pick = |cx: &mut TestAppContext, file: &str| {
        run.click(cx, "jar 파일 고르기");
        let file = PathBuf::from(file);
        cx.simulate_path_prompt_response(move |_| Some(vec![file]));
        cx.run_until_parked();
    };
    pick(cx, r"C:\elsewhere\server.jar");
    assert!(run.shows(cx, "서버 폴더 안의 jar 파일을 골라 주세요"));
    assert!(run.disabled(cx, "이 폴더의 서버 추가"));
    pick(cx, r"C:\servers\old\bin\server.jar");
    assert_eq!(run.value(cx, "실행 파일"), "bin/server.jar");
    run.click(cx, "이 폴더의 서버 추가");
    assert_eq!(
        run.backend.imports()[0].launch,
        LaunchSpec::Jar {
            file: "bin/server.jar".to_string()
        }
    );
}

#[gpui_kit::test]
fn eula_is_not_asked_when_already_accepted(cx: &mut TestAppContext) {
    let accepted = Found {
        eula_accepted: true,
        ..found()
    };
    let demo = with_folder(Folder::Server(accepted));
    demo.set_folder(r"C:\servers\new", Ok(Folder::Server(found())));
    let run = launch(cx, demo);
    run.add_folder(cx, OLD);
    run.click(cx, "이 폴더의 서버 추가");
    assert!(!run.shows(cx, EULA_TITLE));
    assert_eq!(run.backend.imports().len(), 1);
    assert!(!run.backend.imports()[0].eula_accepted);

    run.add_folder(cx, r"C:\servers\new");
    run.click(cx, "이 폴더의 서버 추가");
    assert!(run.shows(cx, EULA_TITLE));
    assert!(!run.has(cx, "동의하고 만들기"));
    run.click(cx, "취소");
    assert_eq!(run.backend.imports().len(), 1);
    run.click(cx, "이 폴더의 서버 추가");
    run.wait_for_dialog(cx);
    run.click(cx, "동의하고 추가");
    assert_eq!(run.backend.imports().len(), 2);
    assert!(run.backend.imports()[1].eula_accepted);
    assert!(run.has(cx, "new, 추가하는 중"));
}

#[gpui_kit::test]
fn folder_errors_are_explained(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_folder(r"C:\empty", Err(Error::NotAServer));
    demo.set_folder(r"C:\", Err(Error::UnsuitableFolder));
    let run = launch(cx, demo);
    run.add_folder(cx, r"C:\empty");
    assert!(run.shows(cx, "이 폴더에서 서버를 찾지 못했습니다."));
    assert!(run.shows(cx, "server.properties나 서버 jar가 있는 폴더를 고르세요"));
    run.pick_folder(cx, r"C:\");
    assert!(run.shows(cx, "이 폴더는 서버로 추가할 수 없습니다."));
    assert!(run.shows(cx, "서버 파일만 들어 있는 폴더를 고르세요"));
    assert!(!run.shows(cx, "찾지 못했습니다."));
}

#[gpui_kit::test]
fn only_the_last_chosen_folder_counts(cx: &mut TestAppContext) {
    let demo = with_folder(Folder::Server(found()));
    demo.set_folder(r"C:\slow", Ok(Folder::Saved(saved_config())));
    let gate = demo.hold_folder(r"C:\slow");
    let run = launch(cx, demo);
    run.add_folder(cx, r"C:\slow");
    assert!(run.shows(cx, "폴더를 살펴보는 중입니다"));
    run.pick_folder(cx, OLD);
    assert_eq!(run.value(cx, "이름"), "old");
    gate.send_replace(false);
    cx.run_until_parked();
    assert_eq!(run.value(cx, "이름"), "old");
    assert!(!run.has(cx, "다시 추가"));
}

#[gpui_kit::test]
fn a_failed_add_can_be_changed_and_tried_again(cx: &mut TestAppContext) {
    let run = launch(cx, with_folder(Folder::Server(found())));
    run.add_folder(cx, OLD);
    run.type_into(cx, "이름", "옮겨 온 서버");
    run.click(cx, "이 폴더의 서버 추가");
    run.wait_for_dialog(cx);
    run.click(cx, "동의하고 추가");
    let job = run.backend.jobs_now()[0].id;
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();
    assert!(run.shows(cx, "서버를 추가하지 못했습니다"));
    run.click(cx, "고쳐서 다시 추가하기");
    assert_eq!(run.value(cx, "이름"), "옮겨 온 서버");
    assert_eq!(run.value(cx, "실행 파일"), "paper-1.20.1-196.jar");
}

#[gpui_kit::test]
fn settings_vendor_is_what_auto_takes(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_settings(AppSettings {
        java_vendor: JavaVendor::Adoptium,
        ..demo.settings_now()
    });
    let run = launch(cx, demo);
    run.add_page(cx);
    assert_eq!(run.value(cx, "Java"), "자동 (Adoptium, Java 25)");
}

#[gpui_kit::test]
fn the_keyboard_reaches_all_of_a_small_window(cx: &mut TestAppContext) {
    let run = launch_sized(cx, DemoBackend::empty_mockup(), px(940.), px(600.));
    run.add_page(cx);
    let visible = |cx: &mut TestAppContext, name: &str| {
        run.step(cx, |window, _| {
            let found = window.find_by_label(name);
            let card = window.find("add-form").bounds();
            let at = found.bounds();
            at.top() >= card.top() && at.bottom() <= card.bottom()
        })
    };
    // From the name on, Tab goes through what is below it.
    run.click(cx, "이름");
    let mut focused = false;
    for _ in 0..12 {
        run.press(cx, "tab");
        focused = run.step(cx, |window, _| {
            window
                .try_find_by_label("Java")
                .is_some_and(|java| java.focused() == Some(true))
        });
        if focused {
            break;
        }
    }
    assert!(focused, "Tab reaches Java");
    assert!(visible(cx, "Java"), "the focused row is in view");
}

#[gpui_kit::test]
fn nothing_names_a_type_or_speaks_english(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_folder(r"C:\empty", Err(Error::NotAServer));
    let run = launch(cx, demo);
    run.add_folder(cx, r"C:\empty");
    for name in run.names(cx) {
        assert!(!name.contains("Error"), "{name}");
        assert!(!name.contains("NotAServer"), "{name}");
    }
}

/// Whether all of `name` is inside `frame`, or inside the window.
fn inside(run: &Run, cx: &mut TestAppContext, name: &str, frame: Option<&'static str>) -> bool {
    run.step(cx, |window, _| {
        let at = window.find_by_label(name).bounds();
        let frame = match frame {
            Some(id) => window.find(id).bounds(),
            None => gpui_kit::Bounds::new(Default::default(), window.viewport_size()),
        };
        at.top() >= frame.top() && at.bottom() <= frame.bottom()
    })
}

/// Two clicks before anything is drawn again.
fn press_twice(run: &Run, cx: &mut TestAppContext, name: &str) {
    run.step(cx, |window, cx| {
        let position = window.find_by_label(name).bounds().center();
        for _ in 0..2 {
            let down = MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            };
            let up = MouseUpEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            };
            window.dispatch_event(PlatformInput::MouseDown(down), cx);
            window.dispatch_event(PlatformInput::MouseUp(up), cx);
        }
    });
}

#[gpui_kit::test]
fn an_import_is_of_the_folder_that_was_looked_into(cx: &mut TestAppContext) {
    let run = launch(cx, with_folder(Folder::Server(found())));
    run.add_folder(cx, OLD);
    let looked_into = run.backend.seen_of(OLD);
    // What is at the path now is told apart by the core, not by the page.
    run.backend.set_folder(OLD, Ok(Folder::Server(found())));
    run.click(cx, "이 폴더의 서버 추가");
    run.wait_for_dialog(cx);
    run.click(cx, "동의하고 추가");
    assert_eq!(run.backend.imports()[0].seen, looked_into);
}

#[gpui_kit::test]
fn a_start_refused_for_the_eula_asks_and_only_then_agrees(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.add_server("oak", "참나무 마을");
    let refused = || StartError::Problems(vec![Problem::EulaNotAccepted]);
    demo.fail_next_start(refused());
    let run = launch(cx, demo);
    let start = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            run.model
                .update(cx, |model, cx| model.start("oak", false, cx))
        });
        cx.run_until_parked();
    };
    let agreed = |run: &Run| {
        let calls = run.backend.calls();
        calls
            .iter()
            .filter(|call| matches!(call, Call::StartAgreeing(..)))
            .count()
    };

    start(cx);
    assert!(run.shows(cx, EULA_TITLE));
    run.click(cx, "취소");
    assert_eq!(agreed(&run), 0);
    assert!(!run.has(cx, "참나무 마을, 켜짐"), "nothing is started");

    run.backend.fail_next_start(refused());
    start(cx);
    run.click(cx, "동의하고 켜기");
    assert_eq!(agreed(&run), 0, "a press that came with the dialog");
    run.wait_for_dialog(cx);
    run.click(cx, "동의하고 켜기");
    assert!(
        run.backend
            .calls()
            .contains(&Call::StartAgreeing("oak".into(), false))
    );
    assert_eq!(agreed(&run), 1);
}

#[gpui_kit::test]
fn the_eula_is_not_asked_while_something_else_is_in_the_way(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.add_server("oak", "참나무 마을");
    demo.fail_next_start(StartError::Problems(vec![
        Problem::EulaNotAccepted,
        Problem::PortBusy { port: 25565 },
    ]));
    let run = launch(cx, demo);
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.start("oak", false, cx))
    });
    cx.run_until_parked();
    assert!(!run.has(cx, "동의하고 켜기"));
    assert!(run.shows(cx, "25565"));
    assert!(run.shows(cx, "켜기를 누르면 뜨는 창에서 동의하세요."));
}

/// Said of every folder that is added.
const TRUST: &str = "서버를 켜면 이 폴더의 파일이 실행됩니다. 믿는 폴더만 추가하세요.";

#[gpui_kit::test]
fn what_an_added_folder_can_do_is_said_before(cx: &mut TestAppContext) {
    const OLD_BUILD: &str =
        "오래된 빌드라면 Log4j 보안 구멍이 있을 수 있습니다. 이 버전의 최신 빌드를 쓰세요.";
    let old = Some("1.16.5".to_string());
    let folders = [
        (Folder::Server(found()), false),
        (
            Folder::Server(Found {
                game: old.clone(),
                ..found()
            }),
            true,
        ),
        // The app closes the hole itself.
        (
            Folder::Server(Found {
                kind: Some(ServerKind::Vanilla),
                game: old.clone(),
                ..found()
            }),
            false,
        ),
        (
            Folder::Server(Found {
                kind: None,
                game: old,
                ..found()
            }),
            false,
        ),
        (Folder::Saved(saved_config()), false),
        (
            Folder::Saved(ServerConfig {
                game: "1.16.5".to_string(),
                ..saved_config()
            }),
            true,
        ),
    ];
    let run = launch_sized(cx, with_folder(folders[0].0.clone()), px(940.), px(600.));
    for (folder, warned) in folders {
        run.backend.set_folder(OLD, Ok(folder.clone()));
        run.add_folder(cx, OLD);
        assert!(inside(&run, cx, TRUST, None), "{folder:?}");
        assert_eq!(run.has(cx, OLD_BUILD), warned, "{folder:?}");
        if warned {
            assert!(inside(&run, cx, OLD_BUILD, None), "{folder:?}");
        }
    }
}

#[gpui_kit::test]
fn a_saved_folder_shows_all_that_will_be_run(cx: &mut TestAppContext) {
    let config = ServerConfig {
        jvm_args: (1..40)
            .map(|n| format!("-Dnumber{n}=1"))
            .collect::<Vec<_>>()
            .join(" "),
        launch: LaunchSpec::ArgFiles {
            files: vec![
                "libraries/win_args.txt".to_string(),
                "user_jvm_args.txt".to_string(),
            ],
        },
        ..saved_config()
    };
    let options = config.jvm_args.clone();
    let demo = with_folder(Folder::Saved(config));
    let run = launch_sized(cx, demo, px(940.), px(600.));
    run.add_folder(cx, OLD);
    assert!(run.shows(cx, "libraries/win_args.txt, user_jvm_args.txt"));
    // What will be run is seen without scrolling, even in the smallest window.
    for name in [
        "libraries/win_args.txt, user_jvm_args.txt",
        options.as_str(),
    ] {
        assert!(
            inside(&run, cx, name, Some("add-form")),
            "{name} is in view"
        );
    }
    // The word about trust is where the button is, not somewhere in the form.
    assert!(inside(&run, cx, TRUST, None));
    assert!(inside(&run, cx, "다시 추가", None));
    let below = run.step(cx, |window, _| {
        window.find_by_label(TRUST).bounds().top() >= window.find("add-form").bounds().bottom()
    });
    assert!(below, "it cannot be scrolled away");
}

#[gpui_kit::test]
fn a_saved_folder_that_changed_is_looked_at_anew(cx: &mut TestAppContext) {
    let run = launch(cx, with_folder(Folder::Saved(saved_config())));
    run.add_folder(cx, OLD);
    let other = ServerConfig {
        name: "바뀐 마을".to_string(),
        jvm_args: "-javaagent:other.jar".to_string(),
        ..saved_config()
    };
    run.backend.set_folder(OLD, Ok(Folder::Saved(other)));
    run.click(cx, "다시 추가");
    assert!(!run.has(cx, "바뀐 마을, 꺼짐"), "nothing is listed");
    assert!(run.shows(cx, "그 사이에 폴더가 바뀌어 다시 살펴봤습니다"));
    assert!(run.shows(cx, "-javaagent:other.jar"), "what is there now");
    run.click(cx, "다시 추가");
    assert!(run.has(cx, "바뀐 마을, 꺼짐"));
}

#[gpui_kit::test]
fn an_old_relist_does_not_take_the_user_away(cx: &mut TestAppContext) {
    let demo = with_folder(Folder::Saved(saved_config()));
    demo.set_folder(r"C:\servers\new", Ok(Folder::Server(found())));
    let gate = demo.hold_relist();
    let run = launch(cx, demo);
    run.add_folder(cx, OLD);
    run.click(cx, "다시 추가");
    run.pick_folder(cx, r"C:\servers\new");
    gate.send_replace(false);
    cx.run_until_parked();
    assert!(run.has(cx, "옛 마을, 꺼짐"), "it is listed all the same");
    cx.read(|cx| assert_eq!(run.model.read(cx).page(), Page::AddServer));
    assert_eq!(run.value(cx, "이름"), "new");
}

#[gpui_kit::test]
fn what_is_shown_is_what_is_asked_for(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    assert!(run.shows(cx, "빌드 90, 시험판"));
    run.click(cx, "서버 만들기");
    // What changes behind the dialog does not change what was asked about.
    run.backend.set_builds(
        ServerKind::Paper,
        None,
        "26.4.1",
        Some(vec![build("91", Channel::Stable)]),
    );
    run.backend.catalog_changes();
    cx.update(|cx| {
        let form = run.model.read(cx).add_form().clone();
        form.update(cx, |form, cx| form.set_name("그 뒤의 이름", cx));
    });
    run.wait_for_dialog(cx);
    run.click(cx, "동의하고 만들기");
    let asked = run.installs()[0].clone();
    assert_eq!(asked.build.as_deref(), Some("90"));
    assert_eq!(
        asked.parent_dir,
        Some(PathBuf::from(r"C:\Users\me\MinecraftServers"))
    );
    assert_eq!(asked.name, "겨울 서버");

    // And what is tried again is what was asked for.
    let job = run.backend.jobs_now()[0].id;
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();
    run.click(cx, "고쳐서 다시 만들기");
    assert_eq!(run.value(cx, "이름"), "겨울 서버");
}

#[gpui_kit::test]
fn a_build_the_screen_does_not_name_is_not_asked_for(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.hang_network();
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "옛 서버");
    run.choose(cx, "버전", "1.12.2");
    assert!(run.shows(cx, "빌드 목록을 불러오는 중입니다"));
    run.make(cx);
    assert_eq!(run.installs()[0].build, None);
}

#[gpui_kit::test]
fn a_chosen_version_stays_through_a_new_list(cx: &mut TestAppContext) {
    const GONE: &str = "새로 받은 목록에 없는 버전입니다";
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    let lists = |cx: &mut TestAppContext, versions: &[&str]| {
        let versions = versions.iter().map(|v| version(v, true)).collect();
        run.backend
            .set_versions(ServerKind::Paper, None, versions, SystemTime::now());
        run.backend.catalog_changes();
        cx.run_until_parked();
    };
    // One that was not chosen follows the list.
    lists(cx, &["26.5", "26.4.1"]);
    assert_eq!(run.value(cx, "버전"), "26.4.1", "it was shown");

    run.choose(cx, "버전", "26.5");
    lists(cx, &["26.4.1"]);
    assert_eq!(run.value(cx, "버전"), "26.5");
    assert!(run.shows(cx, GONE));
    // Another kind has a list of its own.
    run.click(cx, "Vanilla");
    assert_eq!(run.value(cx, "버전"), "26.4.1");
    assert!(!run.shows(cx, GONE));
}

#[gpui_kit::test]
fn java_of_a_folder_is_that_of_the_file_it_was_found_with(cx: &mut TestAppContext) {
    let two = Found {
        launch: vec![
            LaunchSpec::Jar {
                file: "a.jar".to_string(),
            },
            LaunchSpec::Jar {
                file: "b.jar".to_string(),
            },
        ],
        ..found()
    };
    let run = launch(cx, with_folder(Folder::Server(two)));
    run.add_folder(cx, OLD);
    assert_eq!(run.value(cx, "Java"), "자동 (Mojang, Java 17)");
    run.choose(cx, "실행 파일", "b.jar");
    assert_eq!(run.value(cx, "Java"), "자동");
    run.choose(cx, "실행 파일", "a.jar");
    assert_eq!(run.value(cx, "Java"), "자동 (Mojang, Java 17)");
    run.choose(cx, "버전", "1.12.2");
    assert_eq!(run.value(cx, "Java"), "자동");
}

#[gpui_kit::test]
fn a_late_java_answer_does_not_take_a_newer_choice(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_java_major(Some(17));
    let gate = demo.hold_probe();
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.choose(cx, "Java", "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from(r"C:\jdk\java.exe")]));
    cx.run_until_parked();
    assert!(run.shows(cx, "Java를 확인하는 중입니다"));
    assert!(run.disabled(cx, "서버 만들기"), "which Java is not settled");
    run.choose(cx, "Java", "Adoptium");
    assert!(!run.disabled(cx, "서버 만들기"));
    gate.send_replace(false);
    cx.run_until_parked();
    assert_eq!(run.value(cx, "Java"), "Adoptium");
    assert!(!run.shows(cx, r"C:\jdk\java.exe"));
}

#[gpui_kit::test]
fn an_answer_for_one_folder_is_not_given_to_another(cx: &mut TestAppContext) {
    let demo = with_folder(Folder::Server(found()));
    demo.set_folder(r"C:\servers\new", Ok(Folder::Server(found())));
    let gate = demo.hold_probe();
    let run = launch(cx, demo);
    run.add_folder(cx, OLD);
    run.choose(cx, "Java", "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from(r"C:\jdk\java.exe")]));
    cx.run_until_parked();
    run.pick_folder(cx, r"C:\servers\new");
    gate.send_replace(false);
    cx.run_until_parked();
    assert!(!run.shows(cx, r"C:\jdk\java.exe"));
    assert!(!run.disabled(cx, "이 폴더의 서버 추가"));

    // Nor a file that was picked for the folder before.
    run.click(cx, "jar 파일 고르기");
    run.look_at_from_code(cx, OLD);
    cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from(r"C:\servers\new\x.jar")]));
    cx.run_until_parked();
    assert_eq!(run.value(cx, "실행 파일"), "paper-1.20.1-196.jar");
    assert!(!run.shows(cx, "서버 폴더 안의 jar 파일을 골라 주세요"));
}

#[gpui_kit::test]
fn one_press_makes_one_job(cx: &mut TestAppContext) {
    let accepted = Found {
        eula_accepted: true,
        ..found()
    };
    let run = launch(cx, with_folder(Folder::Server(accepted)));
    run.add_folder(cx, OLD);
    press_twice(&run, cx, "이 폴더의 서버 추가");
    assert_eq!(run.backend.imports().len(), 1);

    run.add_page(cx);
    run.click(cx, "새로 만들기");
    run.type_into(cx, "이름", "겨울 서버");
    run.click(cx, "서버 만들기");
    run.wait_for_dialog(cx);
    press_twice(&run, cx, "동의하고 만들기");
    assert_eq!(run.installs().len(), 1);

    // Trying again, too.
    let job = run.backend.jobs_now().last().unwrap().id;
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();
    press_twice(&run, cx, "다시 시도");
    let calls = run.backend.calls();
    let retries = calls.iter().filter(|call| **call == Call::RetryJob(job));
    assert_eq!(retries.count(), 1);
}

#[gpui_kit::test]
fn a_server_and_the_job_that_made_it_are_not_both_in_the_rail(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    // The list is read for some other reason before the job says it is done.
    run.backend.add_server("made", "겨울 서버");
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    run.backend.hold_list();
    run.backend.update_job(job, |job| {
        job.state = JobState::Done;
        job.server_id = Some("made".to_string());
    });
    cx.run_until_parked();
    assert!(run.has(cx, "겨울 서버, 꺼짐"));
    assert!(!run.has(cx, "겨울 서버, 만드는 중"));
    run.backend.release_list();
}

#[gpui_kit::test]
fn the_record_is_only_read_while_it_is_shown(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    run.backend.set_output(job, vec!["first line".to_string()]);
    cx.run_until_parked();
    assert_eq!(run.backend.output_reads(), 0);
    run.click(cx, "설치 기록 보기");
    assert!(run.shows(cx, "first line"));
    run.click(cx, "설치 기록 접기");
    let read = run.backend.output_reads();
    run.backend.set_output(job, vec!["second line".to_string()]);
    cx.run_until_parked();
    assert_eq!(run.backend.output_reads(), read);
}

#[gpui_kit::test]
fn warnings_are_shown_with_a_failure_and_a_cancel_too(cx: &mut TestAppContext) {
    const NOT_VERIFIED: &str = "배포하는 곳이 확인값을 주지 않아 파일을 확인하지 못했습니다.";
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    let failed = JobState::Failed(std::sync::Arc::new(Error::Offline));
    for state in [failed, JobState::Cancelled] {
        run.backend.update_job(job, |job| {
            job.warnings = vec![InstallWarning::NotVerified];
            job.state = state;
        });
        cx.run_until_parked();
        assert!(run.shows(cx, NOT_VERIFIED));
        // And in the list of downloads.
        run.click(cx, "다운로드");
        let both = run.names(cx);
        let both = both.iter().filter(|name| name.contains(NOT_VERIFIED));
        assert_eq!(both.count(), 2);
        run.press(cx, "escape");
    }
}

#[gpui_kit::test]
fn the_keyboard_scrolls_what_is_only_read(cx: &mut TestAppContext) {
    let config = ServerConfig {
        jvm_args: (1..200)
            .map(|n| format!("-Dnumber{n}=1"))
            .collect::<Vec<_>>()
            .join(" "),
        java: JavaChoice::Custom {
            path: PathBuf::from(r"C:\somewhere\java.exe"),
        },
        ..saved_config()
    };
    let run = launch_sized(cx, with_folder(Folder::Saved(config)), px(940.), px(600.));
    run.add_folder(cx, OLD);
    // The name stands after all that is run, so it starts out of sight.
    let name = saved_config().name;
    assert!(!inside(&run, cx, &name, Some("add-form")));
    // Tab to the region itself, then to its end.
    let reach = |cx: &mut TestAppContext, name: &str| {
        for _ in 0..30 {
            let there = run.step(cx, |window, _| {
                window
                    .try_find_by_label(name)
                    .is_some_and(|found| found.focused() == Some(true))
            });
            if there {
                return;
            }
            run.press(cx, "tab");
        }
        panic!("the keyboard does not reach {name}");
    };
    // From above it, so that nothing in it has the focus yet.
    run.click(cx, "서버 불러오기");
    reach(cx, "저장된 설정");
    run.press(cx, "end");
    assert!(inside(&run, cx, &name, Some("add-form")));
    run.press(cx, "home");
    assert!(inside(&run, cx, "폴더 고르기", Some("add-form")));

    // The record of an installer, too.
    run.click(cx, "새로 만들기");
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    let lines = (1..=50).map(|n| format!("line {n}")).collect();
    run.backend.set_output(job, lines);
    cx.run_until_parked();
    run.click(cx, "설치 기록 보기");
    assert!(!inside(&run, cx, "line 1", Some("job-lines")), "at its end");
    reach(cx, "설치 기록");
    run.press(cx, "home");
    assert!(inside(&run, cx, "line 1", Some("job-lines")));
    run.press(cx, "pagedown");
    assert!(!inside(&run, cx, "line 1", Some("job-lines")));
}

#[gpui_kit::test]
fn an_old_answer_about_a_folder_does_not_count(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    let is = |writable| ParentFolder {
        writable,
        one_drive: false,
        own: false,
        rights: mcsm_core::rights::Need::Nothing,
    };
    demo.set_parent(r"D:\a", is(false));
    let run = launch(cx, demo);
    run.add_page(cx);
    let pick = |cx: &mut TestAppContext, dir: &str| {
        run.click(cx, "만들 폴더 바꾸기");
        let dir = PathBuf::from(dir);
        cx.simulate_path_prompt_response(move |_| Some(vec![dir]));
        cx.run_until_parked();
    };
    let gate = run.backend.hold_parents();
    pick(cx, r"D:\a");
    // It can be written to by the time it is chosen again.
    run.backend.set_parent(r"D:\a", is(true));
    run.backend.stop_holding_parents();
    pick(cx, r"D:\b");
    pick(cx, r"D:\a");
    gate.send_replace(false);
    cx.run_until_parked();
    assert!(!run.shows(cx, "이 폴더에는 쓸 수 없습니다"));
}

#[gpui_kit::test]
fn what_could_not_be_had_can_be_asked_for_again(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.fail_builds(true);
    let run = launch(cx, demo);
    run.add_page(cx);
    run.choose(cx, "버전", "1.12.2");
    assert!(run.shows(cx, "빌드 목록을 받지 못했습니다"));
    run.backend.fail_builds(false);
    let asked = |run: &Run| {
        let calls = run.backend.calls();
        let asked = Call::RefreshBuilds(ServerKind::Paper, "1.12.2".into());
        calls.iter().filter(|call| **call == asked).count()
    };
    assert_eq!(asked(&run), 1);
    run.click(cx, "빌드 목록 다시 받기");
    assert_eq!(asked(&run), 2);
    assert!(!run.shows(cx, "빌드 목록을 받지 못했습니다"));
    assert_eq!(run.value(cx, "버전"), "1.12.2");

    // A dialog of Windows that did not open says so.
    cx.update(|cx| {
        let form = run.model.read(cx).add_form().clone();
        form.update(cx, |form, cx| {
            let ticket = form.ticket(Field::Folder);
            form.picker_failed(ticket, cx)
        });
    });
    cx.run_until_parked();
    assert!(run.shows(cx, "고르는 창을 열지 못했습니다. 다시 눌러 보세요."));
}

#[gpui_kit::test]
fn what_a_cleared_job_was_made_of_is_forgotten(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();
    let can_restore = |cx: &mut TestAppContext, job: u64| {
        cx.read(|cx| {
            let model = run.model.read(cx);
            model.add_form().read(cx).can_restore(job)
        })
    };
    run.click(cx, "다시 시도");
    let again = run.backend.jobs_now().last().unwrap().id;
    assert!(!can_restore(cx, job), "the new try has it now");
    assert!(can_restore(cx, again));
    run.backend.fail_job(again, Error::Offline);
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.clear_finished_jobs(cx))
    });
    cx.run_until_parked();
    assert!(!can_restore(cx, again));
}

/// A click on what is drawn now, with nothing drawn anew before it.
fn click_drawn(window: &mut Window, cx: &mut App, name: &str) {
    let position = window.find_by_label(name).bounds().center();
    let down = MouseDownEvent {
        button: MouseButton::Left,
        position,
        click_count: 1,
        ..Default::default()
    };
    let up = MouseUpEvent {
        button: MouseButton::Left,
        position,
        click_count: 1,
        ..Default::default()
    };
    window.dispatch_event(PlatformInput::MouseDown(down), cx);
    window.dispatch_event(PlatformInput::MouseUp(up), cx);
}

#[gpui_kit::test]
fn the_build_row_and_request_use_the_same_catalog_reading(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_builds(
        ServerKind::Paper,
        None,
        "26.4.1",
        Some(vec![build("90", Channel::Stable)]),
    );
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.step(cx, |_, cx| {
        let form = run.model.read(cx).add_form().read(cx);
        let builds = form.builds().unwrap();
        run.backend.set_builds(
            ServerKind::Paper,
            None,
            "26.4.1",
            Some(vec![build("91", Channel::Stable)]),
        );

        let parent = PathBuf::from(r"D:\shown");
        let view = form.new_server_view(Some(builds), Some(parent.clone()));
        assert_eq!(
            view.build.as_ref().map(|build| build.id.as_str()),
            Some("90")
        );
        assert_eq!(view.parent.as_ref(), Some(&parent));
        let (request, _) = view.request.expect("a request for the drawn form");
        assert_eq!(request.build.as_deref(), Some("90"));
        assert_eq!(request.parent_dir, Some(parent));
    });
}

#[gpui_kit::test]
fn the_request_has_the_build_and_folder_that_were_drawn(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    let lists = |demo: &DemoBackend, ids: &[&str]| {
        let builds = ids.iter().map(|id| build(id, Channel::Stable)).collect();
        demo.set_builds(ServerKind::Paper, None, "26.4.1", Some(builds));
        demo.catalog_changes();
    };
    lists(&demo, &["90"]);
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    let drawn = run.backend.settings_now().servers_dir;

    // A newer list and another folder, which the screen has not shown yet.
    run.step(cx, |window, cx| {
        lists(&run.backend, &["91", "90"]);
        run.model.update(cx, |model, cx| {
            model.change_settings(|s| s.servers_dir = PathBuf::from(r"D:\later"), cx);
        });
        click_drawn(window, cx, "서버 만들기");
    });
    run.wait_for_dialog(cx);
    run.click(cx, "동의하고 만들기");
    assert_eq!(run.installs()[0].build.as_deref(), Some("90"));
    assert_eq!(run.installs()[0].parent_dir, Some(drawn.clone()));

    // What comes back after it failed is what was asked for.
    let job = run.backend.jobs_now()[0].id;
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();
    run.click(cx, "고쳐서 다시 만들기");
    assert!(run.shows(cx, "빌드 90"));
    assert!(run.shows(cx, &drawn.display().to_string()));
    assert!(!run.shows(cx, r"D:\later"));
    run.make(cx);
    assert_eq!(run.installs()[1].build.as_deref(), Some("90"));
    assert_eq!(run.installs()[1].parent_dir, Some(drawn));
}

#[gpui_kit::test]
fn a_reset_form_takes_no_late_java(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_java_major(Some(17));
    let gate = demo.hold_probe();
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    // Still the same choices, and a Java is being asked its version.
    run.add_page(cx);
    run.choose(cx, "Java", "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from(r"C:\jdk\java.exe")]));
    cx.run_until_parked();
    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
    run.add_page(cx);
    assert_eq!(run.value(cx, "이름"), "", "the form is a new one");
    assert!(!run.shows(cx, "Java를 확인하는 중입니다"));
    gate.send_replace(false);
    cx.run_until_parked();
    assert!(!run.shows(cx, r"C:\jdk\java.exe"));
}

#[gpui_kit::test]
fn an_error_stays_with_the_form_it_came_from(cx: &mut TestAppContext) {
    const NO_JAVA: &str = "고른 파일은 쓸 수 있는 Java가 아닙니다.";
    let demo = with_folder(Folder::Server(found()));
    demo.set_java_major(None);
    let gate = demo.hold_probe();
    let run = launch(cx, demo);
    run.add_page(cx);
    run.choose(cx, "Java", "이 PC의 Java 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from(r"C:\jdk\notes.txt")]));
    cx.run_until_parked();
    run.click(cx, "서버 불러오기");
    run.pick_folder(cx, OLD);
    gate.send_replace(false);
    cx.run_until_parked();
    assert!(!run.shows(cx, NO_JAVA), "it was not asked for this folder");
    run.click(cx, "새로 만들기");
    assert!(run.shows(cx, NO_JAVA));
    // And looking at the other one does not take it away.
    run.click(cx, "서버 불러오기");
    run.click(cx, "새로 만들기");
    assert!(run.shows(cx, NO_JAVA));
}

#[gpui_kit::test]
fn there_is_one_dialog_of_consent_and_one_request_from_it(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    press_twice(&run, cx, "서버 만들기");
    run.wait_for_dialog(cx);
    run.click(cx, "동의하고 만들기");
    assert_eq!(run.installs().len(), 1);
    assert!(!run.shows(cx, EULA_TITLE), "no second dialog under it");

    // Its button takes the request with it, also once the first job is over.
    run.add_page(cx);
    run.type_into(cx, "이름", "둘째 서버");
    run.click(cx, "서버 만들기");
    run.wait_for_dialog(cx);
    run.step(cx, |window, cx| {
        click_drawn(window, cx, "동의하고 만들기");
        let form = run.model.read(cx).add_form().clone();
        let job = run.backend.jobs_now().last().unwrap().id;
        form.update(cx, |form, _| form.ended(job));
        click_drawn(window, cx, "동의하고 만들기");
    });
    assert_eq!(run.installs().len(), 2);
}

#[gpui_kit::test]
fn a_folder_is_asked_about_in_one_dialog(cx: &mut TestAppContext) {
    let run = launch(cx, with_folder(Folder::Server(found())));
    run.add_folder(cx, OLD);
    press_twice(&run, cx, "이 폴더의 서버 추가");
    run.wait_for_dialog(cx);
    run.click(cx, "동의하고 추가");
    assert_eq!(run.backend.imports().len(), 1);
    assert!(!run.shows(cx, EULA_TITLE));
}

#[gpui_kit::test]
fn the_question_of_a_refused_start_waits_for_the_other_consent(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup().with_server("a", "참새");
    demo.fail_next_start(StartError::Problems(vec![Problem::EulaNotAccepted]));
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.click(cx, "서버 만들기");
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.start("a", false, cx))
    });
    cx.run_until_parked();
    assert!(!run.has(cx, "동의하고 켜기"));
    assert!(run.has(cx, "동의하고 만들기"));
    run.press(cx, "escape");
    assert!(run.has(cx, "동의하고 켜기"), "then it is asked");
}

#[gpui_kit::test]
fn an_old_failure_to_read_builds_leaves_the_shown_one(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_builds(ServerKind::Paper, None, "1.21.11", None);
    let run = launch(cx, demo);
    run.add_page(cx);
    run.backend.fail_builds(true);
    let gate = run.backend.hold_builds();
    run.choose(cx, "버전", "1.12.2");
    run.backend.stop_holding_builds();
    run.choose(cx, "버전", "1.21.11");
    assert!(run.shows(cx, "빌드 목록을 받지 못했습니다"));
    gate.send_replace(false);
    cx.run_until_parked();
    assert!(run.shows(cx, "빌드 목록을 받지 못했습니다"));
    assert!(run.has(cx, "빌드 목록 다시 받기"));
}

#[gpui_kit::test]
fn a_job_gone_before_it_was_seen_leaves_nothing(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.backend.end_next_job_unseen();
    run.make(cx);
    assert_eq!(run.installs().len(), 1);
    assert!(run.backend.jobs_now().is_empty());
    let job = run.backend.last_job();
    cx.read(|cx| {
        let form = run.model.read(cx).add_form().read(cx);
        assert!(!form.can_restore(job));
    });
    // And the same can be asked for again.
    run.add_page(cx);
    run.make(cx);
    assert_eq!(run.installs().len(), 2);
}

// What the check of the screens found

fn thumb(run: &Run, cx: &mut TestAppContext, id: &'static str) -> bool {
    run.step(cx, |window, _| common::has_thumb(window, id))
}

fn bounds(run: &Run, cx: &mut TestAppContext, id: &'static str) -> Bounds<Pixels> {
    run.step(cx, |window, _| window.find(id).bounds())
}

#[gpui_kit::test]
fn what_a_saved_folder_runs_is_in_rows_like_the_others(cx: &mut TestAppContext) {
    let long = (1..30)
        .map(|n| format!("-Dnumber{n}=1"))
        .collect::<Vec<_>>()
        .join(" ");
    let config = ServerConfig {
        jvm_args: long,
        java: JavaChoice::Custom {
            path: PathBuf::from(r"C:\somewhere\java.exe"),
        },
        ..saved_config()
    };
    let run = launch(cx, with_folder(Folder::Saved(config)));
    run.add_folder(cx, OLD);
    let card = bounds(&run, cx, "add-form");
    let (left, right) = (
        card.left() + sizes::FORM_PAD_X,
        card.right() - sizes::FORM_PAD_X,
    );
    let name = bounds(&run, cx, "saved-name");
    let launch_ = bounds(&run, cx, "saved-launch");
    let options = bounds(&run, cx, "saved-options");
    let path = bounds(&run, cx, "saved-path");

    // Every value stands below its name, from the edge of its column, and none
    // reaches out of the card.
    let shown = [("launch", launch_), ("options", options), ("path", path)];
    for (what, at) in shown {
        assert_eq!(at.left(), left, "{what}: {at:?}");
        assert!(at.right() <= right, "{what}: {at:?}");
    }
    assert_eq!(name.left(), left);
    // What is run takes both columns: a long one wraps over the whole width.
    let half = (right - left) / 2.;
    assert!(options.size.width > half, "{options:?}");
    assert!(options.size.height > px(30.), "{options:?}");
    // At the top, one below the other.
    assert!(path.top() > launch_.bottom());
    assert!(options.top() > path.bottom());
    assert!(options.bottom() < name.top());
    assert!(!run.shows(cx, "실행 설정"));
}

#[gpui_kit::test]
fn a_form_longer_than_its_card_has_a_scroll_bar(cx: &mut TestAppContext) {
    let demo = with_folder(Folder::Server(found()));
    let run = launch_sized(cx, demo, px(940.), px(600.));
    run.add_folder(cx, OLD);
    assert!(thumb(&run, cx, "add-form"), "without scrolling");

    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1100.), px(1400.)));
    cx.run_until_parked();
    assert!(!thumb(&run, cx, "add-form"), "it all fits");
}

#[gpui_kit::test]
fn a_saved_folder_longer_than_its_card_has_a_scroll_bar(cx: &mut TestAppContext) {
    let long = ServerConfig {
        jvm_args: "-Dnumber=1 ".repeat(60),
        ..saved_config()
    };
    let demo = with_folder(Folder::Saved(long));
    let run = launch_sized(cx, demo, px(940.), px(600.));
    run.add_folder(cx, OLD);
    assert!(thumb(&run, cx, "add-form"));
}

#[gpui_kit::test]
fn the_record_of_an_installer_has_a_scroll_bar(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    let lines = (1..=50).map(|n| format!("line {n}")).collect();
    run.backend.set_output(job, lines);
    cx.run_until_parked();
    run.click(cx, "설치 기록 보기");
    assert!(thumb(&run, cx, "job-lines"));
}

#[gpui_kit::test]
fn the_choice_above_the_form_has_the_ground_of_a_card(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    let painted = run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let frame = window.find("mode").bounds();
        let card = gpui_kit::Background::from(color::CARD);
        window.painted_quads().iter().any(|quad| {
            quad.background == card && quad.bounds.map(|part| px(part.0 / scale)) == frame
        })
    });
    assert!(painted, "it would not be seen on the ground of the page");
}

#[gpui_kit::test]
fn an_orange_word_says_which_row_it_is_about(cx: &mut TestAppContext) {
    let unsure = Found {
        game: Some("1.16.5".to_string()),
        launch: vec![
            LaunchSpec::Jar {
                file: "a.jar".to_string(),
            },
            LaunchSpec::Jar {
                file: "b.jar".to_string(),
            },
        ],
        ..found()
    };
    let unknown = Found {
        kind: None,
        game: None,
        launch: Vec::new(),
        ..found()
    };
    let arclight = Found {
        kind: Some(ServerKind::Arclight),
        loader: None,
        ..found()
    };
    let demo = with_folder(Folder::Server(unsure));
    demo.set_folder(r"C:\servers\unknown", Ok(Folder::Server(unknown)));
    demo.set_folder(r"C:\servers\arc", Ok(Folder::Server(arclight)));
    let run = launch(cx, demo);
    run.add_folder(cx, OLD);
    let said = |cx: &mut TestAppContext, id: &'static str| {
        run.step(cx, |window, _| {
            window
                .try_find(id)
                .and_then(|found| found.label().map(str::to_string))
        })
    };
    assert_eq!(
        said(cx, "kind-mark").as_deref(),
        Some("종류를 확인해 주세요")
    );
    assert_eq!(
        said(cx, "launch-mark").as_deref(),
        Some("실행 파일을 확인해 주세요")
    );

    run.pick_folder(cx, r"C:\servers\unknown");
    for (id, words) in [
        ("kind-mark", "종류를 찾지 못했습니다. 직접 고르세요"),
        ("game-mark", "버전을 찾지 못했습니다. 직접 고르세요"),
        ("launch-mark", "실행 파일을 찾지 못했습니다. 직접 고르세요"),
    ] {
        assert_eq!(said(cx, id).as_deref(), Some(words), "{id}");
    }

    run.pick_folder(cx, r"C:\servers\arc");
    assert_eq!(
        said(cx, "loader-mark").as_deref(),
        Some("모드 로더를 찾지 못했습니다. 직접 고르세요")
    );
}

#[gpui_kit::test]
fn each_choice_of_one_among_several_has_a_name(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    let groups = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            window
                .find_all_by_role(Role::RadioGroup)
                .iter()
                .map(|group| group.label().unwrap_or_default().to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(groups(cx), ["추가 방법", "종류"]);
    run.click(cx, "Arclight");
    assert_eq!(groups(cx), ["추가 방법", "종류", "모드 로더"]);
}

#[gpui_kit::test]
fn a_job_taller_than_its_page_has_a_scroll_bar(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    let lines = (1..=50).map(|n| format!("line {n}")).collect();
    run.backend.set_output(job, lines);
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();
    run.click(cx, "설치 기록 보기");
    assert!(!thumb(&run, cx, "job-view"), "it all fits");
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(940.), px(420.)));
    cx.run_until_parked();
    assert!(thumb(&run, cx, "job-view"));
}

#[gpui_kit::test]
fn the_row_of_the_loader_opens_and_closes_and_the_form_works_meanwhile(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    let at = |cx: &mut TestAppContext, name: &'static str| {
        run.step(cx, |window, _| window.find_by_label(name).bounds())
    };
    run.add_page(cx);
    run.click(cx, "Paper");
    let closed = at(cx, "버전").top();
    run.click(cx, "Arclight");
    let open = at(cx, "버전").top();
    let loader = at(cx, "NeoForge 로더");
    assert!(open > closed);
    run.click(cx, "Paper");

    cx.update(|cx| cx.set_reduce_motion(false));
    let wait = |cx: &mut TestAppContext, ms| {
        cx.executor().advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
    };
    run.click(cx, "Arclight");
    wait(cx, 40);
    let between = at(cx, "버전").top();
    assert!(between > closed && between < open, "{between:?}");
    // On its way it can be chosen from, as far as it is seen.
    wait(cx, 60);
    run.click(cx, "NeoForge 로더");
    let form = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let form = run.model.read(cx).add_form().read(cx);
            (form.kind(), form.loader())
        })
    };
    let neo = Some(ArclightLoader::NeoForge);
    assert_eq!(form(cx), (Some(ServerKind::Arclight), neo));
    wait(cx, 200);
    assert_eq!(at(cx, "버전").top(), open, "as without animations");
    assert_eq!(at(cx, "NeoForge 로더"), loader);

    run.click(cx, "Paper");
    wait(cx, 40);
    assert!(run.has(cx, "NeoForge 로더"), "it is seen going");
    wait(cx, 120);
    assert!(!run.has(cx, "NeoForge 로더"));
    assert_eq!(at(cx, "버전").top(), closed);
}

/// The way of adding a server that is shown as chosen.
fn way(run: &Run, cx: &mut TestAppContext) -> &'static str {
    let ways = ["새로 만들기", "모드팩", "서버 불러오기"];
    run.step(cx, |window, _| {
        ways.into_iter()
            .find(|name| window.find_by_label(name).checked() == Some(true))
            .expect("one of them is chosen")
    })
}

#[gpui_kit::test]
fn the_page_begins_at_a_new_server_when_it_is_opened_from_another(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    for tab in ["모드팩", "서버 불러오기"] {
        run.click(cx, tab);
        assert_eq!(way(&run, cx), tab);
        run.click(cx, "홈");
        run.add_page(cx);
        assert_eq!(way(&run, cx), "새로 만들기", "after {tab}");
    }
    assert_eq!(run.value(cx, "이름"), "겨울 서버", "what was typed stays");
    // Pressing the button again on the page itself takes nothing away.
    run.click(cx, "서버 불러오기");
    run.add_page(cx);
    assert_eq!(way(&run, cx), "서버 불러오기");
}

/// The tabs of 서버 추가 and the step after a modpack is chosen put what they
/// have in the same places: the row of ways, the card below it, and between two
/// cards the room there is between cards everywhere.
#[gpui_kit::test]
fn the_tabs_and_their_steps_are_of_one_size(cx: &mut TestAppContext) {
    let run = launch_sized(cx, DemoBackend::pack_mockup(), px(940.), px(600.));
    run.add_page(cx);
    let ways = bounds(&run, cx, "mode");
    let new = bounds(&run, cx, "add-form");

    run.click(cx, "서버 불러오기");
    assert_eq!(bounds(&run, cx, "mode"), ways, "the folder tab");
    let folder = bounds(&run, cx, "add-form");
    assert_eq!(folder.origin, new.origin, "the card of the folder tab");
    assert_eq!(folder.size.width, new.size.width);

    run.click(cx, "모드팩");
    assert_eq!(bounds(&run, cx, "mode"), ways, "the modpack tab");
    let filters = bounds(&run, cx, "pack-filters");
    assert_eq!(filters.origin, new.origin, "the card of the modpack tab");

    run.click(cx, "Cobblemon 고르기");
    let head = bounds(&run, cx, "pack-head");
    assert_eq!(head.origin, new.origin, "the card of the chosen modpack");
    assert_eq!(head.size.width, new.size.width);
    let form = bounds(&run, cx, "pack-form");
    assert_eq!(form.left(), new.left());
    assert_eq!(form.size.width, new.size.width);
    assert_eq!(form.top() - head.bottom(), sizes::CARD_GAP);
}

/// The job that was watched may be cleared from the downloads: the form is in
/// front then, and the button of the rail takes nothing from it.
#[gpui_kit::test]
fn the_form_in_front_keeps_its_tab_once_the_watched_job_is_cleared(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();
    run.step(cx, |window, cx| window.click("downloads", cx));
    run.click(cx, "끝난 항목 지우기");
    assert!(run.backend.jobs_now().is_empty());
    // A press elsewhere closes the list of downloads.
    run.step(cx, |window, cx| window.click("downloads", cx));

    run.click(cx, "서버 불러오기");
    assert_eq!(way(&run, cx), "서버 불러오기", "the form is in front");
    run.add_page(cx);
    assert_eq!(way(&run, cx), "서버 불러오기");
}

/// Whether the button of this name is the blue one.
fn blue(run: &Run, cx: &mut TestAppContext, name: &str) -> bool {
    run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let frame = window.find_by_label(name).bounds();
        let accent = gpui_kit::Background::from(color::ACCENT);
        window.painted_quads().iter().any(|quad| {
            quad.background == accent && quad.bounds.map(|part| px(part.0 / scale)) == frame
        })
    })
}

/// A new server that could not be made for `error`.
fn failed_for(cx: &mut TestAppContext, error: Error) -> Run {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    run.backend.fail_job(job, error);
    cx.run_until_parked();
    run
}

#[gpui_kit::test]
fn the_blue_button_of_a_failure_that_can_pass_tries_again(cx: &mut TestAppContext) {
    let run = failed_for(cx, Error::Offline);
    assert!(blue(&run, cx, "다시 시도"));
    assert!(!blue(&run, cx, "고쳐서 다시 만들기"));
}

#[gpui_kit::test]
fn the_blue_button_of_a_failure_that_needs_a_change_changes(cx: &mut TestAppContext) {
    let run = failed_for(cx, Error::UnknownVersion("1.0".to_string()));
    assert!(!blue(&run, cx, "다시 시도"));
    assert!(blue(&run, cx, "고쳐서 다시 만들기"));
}

#[gpui_kit::test]
fn the_way_to_another_folder_stands_beside_what_is_wrong_with_it(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_parent(
        r"C:\Users\me\MinecraftServers",
        ParentFolder {
            writable: false,
            one_drive: false,
            own: false,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    // Small enough that the row of the folder is out of sight.
    let run = launch_sized(cx, demo, px(940.), px(600.));
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    assert!(run.shows(cx, "이 폴더에는 쓸 수 없습니다"));
    run.click(cx, "폴더 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from(r"D:\mc")]));
    cx.run_until_parked();
    assert!(!run.shows(cx, "이 폴더에는 쓸 수 없습니다"));
    assert!(!run.has(cx, "폴더 고르기"), "nothing is wrong any more");
    run.make(cx);
    assert_eq!(run.installs()[0].parent_dir, Some(PathBuf::from(r"D:\mc")));
}

/// The page has its margins at the right and below and nothing else is left
/// free, at every size of the window.
#[gpui_kit::test]
fn the_card_fills_the_window(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    let window = run.open(cx);
    for (width, height) in [(940., 600.), (1100., 720.), (1600., 900.), (2560., 1400.)] {
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let ways = bounds(&run, cx, "mode");
        let card = bounds(&run, cx, "add-form");
        let create = run.step(cx, |window, _| window.find("create").bounds());
        let edge = px(width) - sizes::PAGE_PAD_X;
        assert_eq!(card.left(), ways.left(), "{width}");
        assert_eq!(card.right(), edge, "{width}");
        assert_eq!(create.right(), edge, "{width}");
        let foot = px(height) - sizes::PAGE_PAD_BOTTOM;
        assert_eq!(create.bottom(), foot, "{height}");
        assert_eq!(
            create.top() - card.bottom(),
            sizes::FORM_BAR_ABOVE,
            "{height}"
        );

        // Two columns of one width, and each field fills its column.
        let inside = card.size.width - sizes::FORM_PAD_X * 2.;
        let column = (inside - sizes::FORM_ROW_GAP) / 2.;
        let labels = ["버전", "이름"].map(|name| {
            run.step(cx, move |window, _| {
                window
                    .find(SharedString::from(format!("label-{name}")))
                    .bounds()
            })
        });
        let fields = ["버전", "이름"]
            .map(|name| run.step(cx, move |window, _| window.find_by_label(name).bounds()));
        for (label, field) in labels.iter().zip(&fields) {
            assert!(
                field.top() > label.bottom(),
                "the name stands above its field"
            );
            assert!(
                field.right() <= card.right() - sizes::FORM_PAD_X,
                "{field:?}"
            );
        }
        assert_eq!(labels[0].left(), card.left() + sizes::FORM_PAD_X);
        assert_eq!(
            labels[1].left() - labels[0].left(),
            column + sizes::FORM_ROW_GAP
        );
        // The select keeps the whole of its column.
        let off = fields[0].size.width - column;
        assert!(off.abs() < px(1.), "{width}: {:?} {column:?}", fields[0]);
    }
}

/// Tab goes by rows: the kinds, then the left and the right of each line.
#[gpui_kit::test]
fn the_keyboard_goes_through_the_form_row_by_row(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    let order = [
        "버전",
        "이름",
        "빌드 바꾸기",
        "메모리",
        "Java",
        "만들 폴더 바꾸기",
    ];
    run.click(cx, "Paper");
    let mut reached = Vec::new();
    for _ in 0..12 {
        run.press(cx, "tab");
        let at = run.step(cx, |window, _| {
            order.into_iter().find(|name| {
                window
                    .try_find_by_label(name)
                    .is_some_and(|found| found.focused() == Some(true))
            })
        });
        reached.extend(at);
    }
    assert_eq!(reached, order);
}

/// All of the form stands from the start, and the lines take the height there is
/// to spare evenly, up to a limit.
#[gpui_kit::test]
fn the_lines_of_the_form_spread_evenly_up_to_a_limit(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.click(cx, "Paper");
    let window = run.open(cx);
    let pitches = [(940., 600.), (2560., 1400.)].map(|(width, height)| {
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let tops = ["버전", "빌드", "Java"].map(|name| {
            run.step(cx, move |window, _| {
                assert!(window.try_find_by_label("더 보기").is_none());
                window
                    .find(SharedString::from(format!("label-{name}")))
                    .bounds()
                    .top()
            })
        });
        let (first, second) = (tops[1] - tops[0], tops[2] - tops[1]);
        assert!(
            (first - second).abs() < px(1.),
            "{width}: {first:?} {second:?}"
        );
        first
    });
    let spread = pitches[1] - pitches[0];
    assert!((spread - sizes::FORM_SPREAD).abs() < px(1.), "{pitches:?}");
}

/// The build and the folder of a new server are each a text with the way to
/// another one right behind it, and the folder is the third of the right column.
#[gpui_kit::test]
fn the_columns_of_a_new_server_are_full_and_the_ways_stand_behind_their_text(
    cx: &mut TestAppContext,
) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.click(cx, "Paper");
    let window = run.open(cx);
    let long = format!(r"D:\{}servers", r"a-rather-long-name\".repeat(12));
    for folder in [None, Some(long)] {
        if let Some(dir) = &folder {
            run.click(cx, "만들 폴더 바꾸기");
            let dir = PathBuf::from(dir);
            cx.simulate_path_prompt_response(move |_| Some(vec![dir]));
            cx.run_until_parked();
        }
        for (width, height) in [(940., 600.), (1600., 900.)] {
            VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
            cx.run_until_parked();
            let label = |cx: &mut TestAppContext, name: &'static str| {
                run.step(cx, move |window, _| {
                    window
                        .find(SharedString::from(format!("label-{name}")))
                        .bounds()
                })
            };
            let button = |cx: &mut TestAppContext, name: &'static str| {
                run.step(cx, move |window, _| window.find_by_label(name).bounds())
            };
            let (java, parent) = (label(cx, "Java"), label(cx, "만들 폴더"));
            assert_eq!(parent.left(), label(cx, "이름").left(), "{width}");
            assert_eq!(parent.top(), java.top(), "{width}");
            assert_eq!(label(cx, "빌드").top(), label(cx, "메모리").top());

            let (text, path) = (bounds(&run, cx, "build"), bounds(&run, cx, "parent"));
            let build = button(cx, "빌드 바꾸기");
            let other = button(cx, "만들 폴더 바꾸기");
            assert_eq!(build.left() - text.right(), sizes::FORM_GAP, "{width}");
            assert_eq!(other.left() - path.right(), sizes::FORM_GAP, "{width}");
            assert_eq!(build.size, other.size, "{width}");
            let edge = bounds(&run, cx, "add-form").right() - sizes::FORM_PAD_X;
            assert!(other.right() <= edge, "{width}: {other:?}");
        }
    }
}

/// Java stands at the right of a folder, and the way to another jar right
/// behind the file that is run.
#[gpui_kit::test]
fn the_columns_of_a_folder_are_even(cx: &mut TestAppContext) {
    let run = launch(cx, with_folder(Folder::Server(found())));
    run.add_folder(cx, OLD);
    let label = |cx: &mut TestAppContext, name: &'static str| {
        run.step(cx, move |window, _| {
            window
                .find(SharedString::from(format!("label-{name}")))
                .bounds()
        })
    };
    let (java, memory) = (label(cx, "Java"), label(cx, "메모리"));
    assert_eq!(java.left(), label(cx, "이름").left());
    assert!(java.top() > memory.bottom());
    let (launch_, jar) = run.step(cx, |window, _| {
        (
            window.find_by_label("실행 파일").bounds(),
            window.find_by_label("jar 파일 고르기").bounds(),
        )
    });
    assert_eq!(jar.left() - launch_.right(), sizes::FORM_GAP);
    assert_eq!(jar.center().y, launch_.center().y);
}

/// Both files that are run are seen in the smallest window without scrolling,
/// however long the options that follow them.
#[gpui_kit::test]
fn the_java_file_of_a_saved_folder_is_seen_without_scrolling(cx: &mut TestAppContext) {
    const JAVA: &str = r"C:\somewhere\java.exe";
    let config = ServerConfig {
        jvm_args: (1..40)
            .map(|n| format!("-Dnumber{n}=1"))
            .collect::<Vec<_>>()
            .join(" "),
        java: JavaChoice::Custom {
            path: PathBuf::from(JAVA),
        },
        ..saved_config()
    };
    let demo = with_folder(Folder::Saved(config));
    let run = launch_sized(cx, demo, px(940.), px(600.));
    run.add_folder(cx, OLD);
    for name in ["server.jar", JAVA] {
        assert!(
            inside(&run, cx, name, Some("add-form")),
            "{name} is in view"
        );
    }
}

/// Where the line of the Java can be out of sight, that of Mojang being old is
/// said below the card too.
#[gpui_kit::test]
fn an_old_java_of_mojang_is_said_below_a_card_that_scrolls(cx: &mut TestAppContext) {
    const WARNING: &str =
        "Mojang의 Java 8은 2015년 버전이라 보안 수정이 없고 네트워크 사용량을 볼 수 없습니다";
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.choose(cx, "버전", "1.16.5");
    run.choose(cx, "Java", "Mojang");
    let said = |cx: &mut TestAppContext| {
        let names = run.names(cx);
        names.iter().filter(|name| name.contains(WARNING)).count()
    };
    assert_eq!(said(cx), 1, "in its row, which is in sight");
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(940.), px(600.)));
    cx.run_until_parked();
    assert_eq!(said(cx), 2);
}

fn has_id(run: &Run, cx: &mut TestAppContext, id: &'static str) -> bool {
    run.step(cx, |window, _| window.try_find(id).is_some())
}

/// How high the record is seen, as far as nothing cuts its ground.
fn record_height(run: &Run, cx: &mut TestAppContext) -> Pixels {
    run.step(cx, |window, _| {
        let Some(record) = window.try_find("job-lines") else {
            return px(0.);
        };
        let scale = window.scale_factor();
        // Whatever its colour: it fades as it comes. It is painted in pieces.
        let seen = window
            .painted_quads()
            .iter()
            .filter(|quad| quad.bounds.map(|part| px(part.0 / scale)) == record.bounds())
            .map(|quad| {
                let cut = quad.content_mask.bounds.map(|part| px(part.0 / scale));
                record.bounds().intersect(&cut)
            })
            .filter(|at| at.size.height > px(0.))
            .reduce(|one, other| one.union(&other));
        seen.map_or(px(0.), |at| at.size.height)
    })
}

#[gpui_kit::test]
fn the_record_of_an_installer_opens_and_does_not_jump(cx: &mut TestAppContext) {
    let run = launch_sized(cx, DemoBackend::empty_mockup(), px(940.), px(600.));
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    let lines = (1..=50).map(|n| format!("line {n}")).collect();
    run.backend.set_output(job, lines);
    cx.run_until_parked();
    assert_eq!(record_height(&run, cx), px(0.));
    run.click(cx, "설치 기록 보기");
    let open = record_height(&run, cx);
    assert!(open > px(100.), "{open:?}");
    run.click(cx, "설치 기록 접기");

    cx.update(|cx| cx.set_reduce_motion(false));
    let passes = |cx: &mut TestAppContext, ms| {
        cx.executor().advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
        run.step(cx, |window, _| window.refresh());
    };
    passes(cx, 300);
    run.click(cx, "설치 기록 보기");
    passes(cx, 40);
    let between = record_height(&run, cx);
    assert!(between > px(0.) && between < open, "{between:?}");
    passes(cx, 300);
    assert_eq!(record_height(&run, cx), open);

    run.click(cx, "설치 기록 접기");
    passes(cx, 40);
    assert!(has_id(&run, cx, "job-lines"), "it is seen going");
    passes(cx, 200);
    assert!(!has_id(&run, cx, "job-lines"));
}

/// With the smallest window, warnings, a fault and a full record the buttons of
/// a job are all in sight, where they were without the record.
#[gpui_kit::test]
fn the_buttons_of_a_job_stand_at_its_foot_outside_what_scrolls(cx: &mut TestAppContext) {
    let run = launch_sized(cx, DemoBackend::empty_mockup(), px(940.), px(600.));
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    let lines = (1..=50).map(|n| format!("line {n}")).collect();
    run.backend.set_output(job, lines);
    cx.run_until_parked();
    let stay = |cx: &mut TestAppContext, names: &[&str]| {
        let at = |cx: &mut TestAppContext| {
            run.step(cx, |window, _| {
                let at = names.iter().map(|name| window.find_by_label(name).bounds());
                at.collect::<Vec<_>>()
            })
        };
        let closed = at(cx);
        run.click(cx, "설치 기록 보기");
        assert_eq!(at(cx), closed, "{names:?}");
        let (card, scrolled) = (bounds(&run, cx, "job-card"), bounds(&run, cx, "job-view"));
        assert!(card.bottom() <= px(600.), "{card:?}");
        for button in closed {
            assert!(button.top() >= scrolled.bottom(), "{button:?} {scrolled:?}");
            assert!(button.bottom() <= card.bottom(), "{button:?} {card:?}");
        }
        run.click(cx, "설치 기록 접기");
    };
    stay(cx, &["만들기 취소"]);
    run.backend.update_job(job, |job| {
        job.warnings = vec![
            InstallWarning::JavaFromOtherVendor(JavaVendor::Adoptium),
            InstallWarning::NotVerified,
        ];
    });
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();
    stay(cx, &["다시 시도", "고쳐서 다시 만들기"]);
}

#[gpui_kit::test]
fn a_job_of_unknown_length_has_a_moving_bar(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let mut job = run.backend.jobs_now()[0].clone();
    job.total = None;
    run.backend.set_jobs(vec![job.clone()]);
    cx.run_until_parked();
    assert!(run.has(cx, "겨울 서버 진행"));
    assert!(has_id(&run, cx, "moving-piece"));

    job.total = Some(4);
    run.backend.set_jobs(vec![job]);
    cx.run_until_parked();
    assert!(!has_id(&run, cx, "moving-piece"));
}

/// In the smallest window, with no warning, the first way into the Java and
/// into the folder is seen whole without scrolling.
#[gpui_kit::test]
fn the_java_and_the_folder_are_in_sight_in_the_smallest_window(cx: &mut TestAppContext) {
    let run = launch_sized(cx, DemoBackend::empty_mockup(), px(940.), px(600.));
    run.add_page(cx);
    run.click(cx, "Paper");
    for name in ["Java", "만들 폴더 바꾸기"] {
        assert!(
            inside(&run, cx, name, Some("add-form")),
            "{name} is in view"
        );
    }
}
