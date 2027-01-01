//! Rights for a folder the user chose, where only an administrator may write:
//! every press that the core answers so ends in the one prompt of Windows and
//! goes on, and nothing that runs by itself brings one up. The demo answers in
//! place of Windows: nothing here touches a disk or brings up a prompt.

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, PathPromptOptions, TestAppContext,
    VisualTestContext, Window, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    backup::{BackupJob, Cause, Stage, Work},
    core_change::CanChange,
    import::{Folder, Found},
    install::Step,
    jobs::{JobState, JobView},
    model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind},
    packs::{Inside, Pack, Read},
    places::Kind,
    plans::{Plans, When},
    rights::{Need, Never, Use},
    run::{Problem, RunState, StartError},
    store::CloseBehavior,
};
use mcsm_manager::{
    AppModel, Backend as _, CoreSeen, Desktop, Notification, Page, ParentFolder, Part,
    demo::{Call, DemoBackend, RightsAnswer},
    open_main_window,
};
use mcsm_ui::tokens::motion;

const OAK: &str = "oak";
const LAB: &str = "lab";
const NAME: &str = "참나무 마을";
/// What a button that waits for Windows is read with.
const WAITS: &str = "관리자 권한 확인 중";
const DECLINED: &str = "관리자 권한을 허용하지 않아 이 폴더를 쓸 수 없습니다.";
const DECLINED_FIX: &str = "다시 시도하거나 다른 폴더를 고르세요.";
const NOT_TAKEN: &str = "이 폴더의 권한을 바꾸지 못했습니다.";
const WINDOWS_FOLDER: &str = "Windows가 쓰는 폴더입니다.";
const ALLOW: &str = "권한 허용";
const NEEDS_RIGHTS: &str = "관리자 권한이 필요합니다.";

#[derive(Default)]
struct FakeDesktop {
    told: RefCell<Vec<Notification>>,
    /// How often the app was ended.
    quits: Cell<u32>,
    /// A close of the window only makes it small.
    has_no_tray: Cell<bool>,
}

impl Desktop for FakeDesktop {
    fn quit(&self, _: &mut App) {
        self.quits.set(self.quits.get() + 1);
    }
    fn notify(&self, notice: Notification) {
        self.told.borrow_mut().push(notice);
    }
    fn set_live(&self, _: usize) {}
    fn has_tray(&self) -> bool {
        !self.has_no_tray.get()
    }
    fn minimize(&self, _: &mut Window) {}
}

struct Run {
    backend: Rc<DemoBackend>,
    desktop: Rc<FakeDesktop>,
    model: Entity<AppModel>,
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
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1100.), px(1600.)));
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

    fn click(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .try_find_by_label(name)
                .unwrap_or_else(|| panic!("nothing is called {name}"));
            let id = found.path().last().unwrap().clone();
            window.click(id, cx);
        });
    }

    /// Presses the button of this name of the dialog in front, once that has
    /// been there long enough to have been seen.
    fn answer(&self, cx: &mut TestAppContext, label: &str) {
        cx.executor().advance_clock(motion::ARM);
        cx.run_until_parked();
        self.step(cx, |window, cx| {
            let found = window
                .find_all_by_label(label)
                .into_iter()
                .find(|found| format!("{:?}", found.path()).contains("dialog-"))
                .unwrap_or_else(|| panic!("no answer is called {label}"));
            let id = found.path().last().unwrap().clone();
            window.click(id, cx);
        });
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

    fn names(&self, cx: &mut TestAppContext) -> Vec<String> {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            let tree = window.debug_a11y_tree_json().unwrap();
            let mut names = Vec::new();
            collect(&serde_json::from_str(&tree).unwrap(), &mut names);
            names
        })
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
    }

    fn type_into(&self, cx: &mut TestAppContext, field: &str, text: &str) {
        self.click(cx, field);
        self.step(cx, |window, cx| window.press("ctrl-a", cx));
        let text = text.to_string();
        self.step(cx, move |window, cx| window.input(&text, cx));
    }

    fn show_page(&self, cx: &mut TestAppContext, page: Page) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.open(page, cx)));
        cx.run_until_parked();
    }

    /// The part of the app's settings that has the folders.
    fn show_folders(&self, cx: &mut TestAppContext) {
        self.show_page(cx, Page::AppSettings);
        cx.update(|cx| {
            let model = &self.model;
            model.update(cx, |model, cx| model.show_part(Part::Java, cx));
        });
        cx.run_until_parked();
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.model.read(cx).page())
    }

    fn servers_dir(&self) -> PathBuf {
        self.backend.settings_now().servers_dir
    }

    fn count(&self, matching: impl Fn(&Call) -> bool) -> usize {
        let calls = self.backend.calls();
        calls.iter().filter(|call| matching(call)).count()
    }

    fn installs(&self) -> usize {
        self.backend.installs().len()
    }

    /// The page for adding a server, by the button of the rail.
    fn add_page(&self, cx: &mut TestAppContext) {
        self.step(cx, |window, cx| window.click("add-server", cx));
    }

    /// [서버 만들기] of a new server of this name, and the yes of the dialog.
    fn make(&self, cx: &mut TestAppContext) {
        self.click(cx, "서버 만들기");
        self.answer(cx, "동의하고 만들기");
    }

    fn pick_file(&self, cx: &mut TestAppContext, button: &str, file: &str) {
        self.click(cx, button);
        let file = PathBuf::from(file);
        cx.simulate_path_prompt_response(move |options: &PathPromptOptions| {
            assert!(options.files);
            Some(vec![file])
        });
        cx.run_until_parked();
    }

    fn pick(&self, cx: &mut TestAppContext, button: &str, dir: &str) {
        self.click(cx, button);
        let dir = PathBuf::from(dir);
        cx.simulate_path_prompt_response(move |options: &PathPromptOptions| {
            assert!(options.directories);
            Some(vec![dir])
        });
        cx.run_until_parked();
    }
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

/// The page for a new server, with a name typed and the folder of the servers
/// taking rights.
fn new_server(cx: &mut TestAppContext) -> Run {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.backend.need_rights(run.servers_dir(), Use::Servers);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run
}

// A new server

#[gpui_kit::test]
fn a_new_server_is_made_once_the_rights_are_given(cx: &mut TestAppContext) {
    let run = new_server(cx);
    run.make(cx);
    assert_eq!(run.backend.prompts(), [(run.servers_dir(), Use::Servers)]);
    assert_eq!(run.installs(), 1);
    assert!(run.has(cx, "겨울 서버, 만드는 중"), "it is watched");
    // No job was made before, so none failed for lack of rights.
    assert_eq!(run.backend.jobs_now().len(), 1);
}

#[gpui_kit::test]
fn no_job_is_listed_and_nothing_is_asked_twice_while_windows_asks(cx: &mut TestAppContext) {
    let run = new_server(cx);
    run.backend.hold_rights();
    run.make(cx);
    assert_eq!(run.backend.prompts().len(), 1);
    assert!(run.backend.jobs_now().is_empty());
    assert_eq!(run.installs(), 0);
    // The button that was pressed turns and takes no other press.
    assert!(run.has(cx, WAITS));
    assert!(run.disabled(cx, "서버 만들기"));
    // The rest can be used, and the page can be left and come back to.
    run.show_page(cx, Page::AppSettings);
    assert_eq!(run.page(cx), Page::AppSettings);
    run.add_page(cx);
    assert!(run.has(cx, WAITS));
    assert_eq!(run.value(cx, "이름"), "겨울 서버");

    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.installs(), 1);
    assert!(!run.has(cx, WAITS));
}

#[gpui_kit::test]
fn the_answer_that_comes_after_the_page_was_left_makes_one_server(cx: &mut TestAppContext) {
    let run = new_server(cx);
    run.backend.hold_rights();
    run.make(cx);
    run.show_page(cx, Page::AppSettings);
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.installs(), 0);
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(run.installs(), 1);
    // The user is not taken away from where they are.
    assert_eq!(run.page(cx), Page::AppSettings);
}

#[gpui_kit::test]
fn saying_no_keeps_what_was_written_and_says_so(cx: &mut TestAppContext) {
    let run = new_server(cx);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.make(cx);
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.installs(), 0);
    assert!(run.backend.jobs_now().is_empty());
    assert_eq!(run.value(cx, "이름"), "겨울 서버");
    assert!(run.shows(cx, DECLINED));
    assert!(run.shows(cx, DECLINED_FIX));
    assert!(
        run.has(cx, "폴더 고르기"),
        "beside what is said of the folder"
    );
    assert!(!run.disabled(cx, "서버 만들기"));
    // Trying once more asks once more, and what was said of the last try goes.
    run.backend.answer_rights(RightsAnswer::Given);
    run.make(cx);
    assert_eq!(run.backend.prompts().len(), 2);
    assert_eq!(run.installs(), 1);
}

#[gpui_kit::test]
fn a_folder_that_takes_rights_still_is_not_asked_about_again(cx: &mut TestAppContext) {
    let run = new_server(cx);
    run.backend.answer_rights(RightsAnswer::StillNeeded);
    run.make(cx);
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.installs(), 0);
    assert!(run.shows(cx, NOT_TAKEN));
    assert!(run.shows(cx, "다른 폴더를 고르세요."));
}

#[gpui_kit::test]
fn a_folder_that_could_not_be_given_says_so(cx: &mut TestAppContext) {
    let run = new_server(cx);
    run.backend.answer_rights(RightsAnswer::NotTaken);
    run.make(cx);
    assert_eq!(run.installs(), 0);
    assert!(run.shows(cx, NOT_TAKEN));
}

#[gpui_kit::test]
fn a_folder_that_is_never_given_says_why_and_no_prompt_comes_up(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.backend.never_give(run.servers_dir(), Never::System);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    assert!(run.backend.prompts().is_empty());
    assert_eq!(run.installs(), 0);
    assert!(run.shows(cx, WINDOWS_FOLDER));
}

#[gpui_kit::test]
fn a_chosen_folder_that_takes_rights_is_not_marked_before_the_press(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    let parent = |rights| ParentFolder {
        writable: false,
        one_drive: false,
        own: false,
        rights,
    };
    demo.set_parent(r"D:\rights", parent(Need::Rights));
    demo.set_parent(r"D:\never", parent(Need::Never(Never::System)));
    let run = launch(cx, demo);
    run.add_page(cx);
    run.pick(cx, "만들 폴더 바꾸기", r"D:\rights");
    assert!(!run.shows(cx, "이 폴더에는 쓸 수 없습니다"));
    run.pick(cx, "만들 폴더 바꾸기", r"D:\never");
    assert!(run.shows(cx, WINDOWS_FOLDER));
    assert!(run.backend.prompts().is_empty());
}

// The other ways to a server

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

/// The page that brings in the folder `OLD`, which is what `folder` says and
/// takes rights.
fn brought_in(cx: &mut TestAppContext, folder: Folder) -> Run {
    let demo = DemoBackend::empty_mockup();
    demo.set_folder(OLD, Ok(folder));
    demo.need_rights(OLD, Use::Import);
    let run = launch(cx, demo);
    run.add_page(cx);
    run.click(cx, "서버 불러오기");
    run.pick(cx, "폴더 고르기", OLD);
    run
}

#[gpui_kit::test]
fn a_folder_is_brought_in_once_the_rights_are_given(cx: &mut TestAppContext) {
    let found = Found {
        kind: Some(ServerKind::Paper),
        loader: None,
        game: Some("1.20.1".to_string()),
        build: Some("196".to_string()),
        java_major: Some(17),
        launch: vec![LaunchSpec::Jar {
            file: "paper-1.20.1-196.jar".to_string(),
        }],
        eula_accepted: true,
    };
    let run = brought_in(cx, Folder::Server(found));
    run.click(cx, "이 폴더의 서버 추가");
    assert_eq!(run.backend.prompts(), [(PathBuf::from(OLD), Use::Import)]);
    assert_eq!(run.backend.imports().len(), 1);
    assert_eq!(run.backend.jobs_now().len(), 1);
}

#[gpui_kit::test]
fn a_folder_is_listed_again_once_the_rights_are_given(cx: &mut TestAppContext) {
    let run = brought_in(cx, Folder::Saved(saved_config()));
    run.click(cx, "다시 추가");
    assert_eq!(run.backend.prompts(), [(PathBuf::from(OLD), Use::Import)]);
    assert_eq!(run.count(|call| matches!(call, Call::Relist(_))), 2);
    let listed = cx.read(|cx| {
        let model = run.model.read(cx);
        model.servers().iter().any(|item| item.name == "옛 마을")
    });
    assert!(listed);
}

#[gpui_kit::test]
fn a_folder_that_is_not_allowed_is_not_listed_and_says_so(cx: &mut TestAppContext) {
    let run = brought_in(cx, Folder::Saved(saved_config()));
    run.backend.answer_rights(RightsAnswer::Declined);
    run.click(cx, "다시 추가");
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.count(|call| matches!(call, Call::Relist(_))), 1);
    assert!(run.shows(cx, DECLINED));
    assert!(!run.disabled(cx, "다시 추가"));
}

#[gpui_kit::test]
fn a_server_is_copied_once_the_rights_are_given(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::copy_mockup());
    run.backend.need_rights(run.servers_dir(), Use::Servers);
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run.click(cx, "서버 복사");
    run.answer(cx, "복사");
    run.answer(cx, "동의하고 복사");
    assert_eq!(run.backend.prompts(), [(run.servers_dir(), Use::Servers)]);
    assert_eq!(run.count(|call| matches!(call, Call::Copy(_))), 1);
}

#[gpui_kit::test]
fn a_copy_that_is_not_allowed_says_so(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::copy_mockup());
    run.backend.need_rights(run.servers_dir(), Use::Servers);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run.click(cx, "서버 복사");
    run.answer(cx, "복사");
    run.answer(cx, "동의하고 복사");
    assert_eq!(run.count(|call| matches!(call, Call::Copy(_))), 0);
    assert!(run.shows(cx, DECLINED));
}

/// The demo, where a file picked as a modpack is read as one.
fn pack_of_a_file() -> DemoBackend {
    let demo = DemoBackend::pack_mockup();
    demo.set_pack_read(Ok(Read::Pack(Pack {
        name: "Sky Village".to_string(),
        version: Some("1.0".to_string()),
        kind: ServerKind::Fabric,
        game: "1.21.1".to_string(),
        build: None,
        downloads: Vec::new(),
        inside: vec![Inside {
            at: "mods/one.jar".to_string(),
            entry: 0,
            size: 10,
        }],
        mods: 1,
        bytes: 10,
        left_out: Vec::new(),
        curseforge: false,
        players: None,
        seen: None,
    })));
    demo
}

#[gpui_kit::test]
fn a_server_of_a_pack_is_made_once_the_rights_are_given(cx: &mut TestAppContext) {
    let run = launch(cx, pack_of_a_file());
    run.backend.need_rights(run.servers_dir(), Use::Servers);
    run.add_page(cx);
    run.click(cx, "모드팩");
    run.pick_file(cx, "파일로 만들기", r"D:\packs\sky.mrpack");
    run.make(cx);
    assert_eq!(run.backend.prompts(), [(run.servers_dir(), Use::Servers)]);
    assert_eq!(run.backend.pack_requests().len(), 1);
}

#[gpui_kit::test]
fn a_server_of_a_pack_that_is_not_allowed_stays_in_the_form(cx: &mut TestAppContext) {
    let run = launch(cx, pack_of_a_file());
    run.backend.need_rights(run.servers_dir(), Use::Servers);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.add_page(cx);
    run.click(cx, "모드팩");
    run.pick_file(cx, "파일로 만들기", r"D:\packs\sky.mrpack");
    run.make(cx);
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.backend.pack_requests().len(), 0);
    assert!(run.shows(cx, DECLINED));
    assert!(run.has(cx, "서버 만들기"), "what was chosen stays");
}

// Folders of the app

#[gpui_kit::test]
fn the_folder_for_new_servers_is_taken_once_the_rights_are_given(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    let parent = |writable, rights| ParentFolder {
        writable,
        one_drive: false,
        own: false,
        rights,
    };
    demo.set_parent(r"D:\rights", parent(false, Need::Rights));
    demo.set_parent(r"D:\never", parent(false, Need::Never(Never::System)));
    demo.need_rights(r"D:\rights", Use::Servers);
    let run = launch(cx, demo);
    run.show_folders(cx);
    let before = run.servers_dir();

    run.backend.answer_rights(RightsAnswer::Declined);
    run.pick(cx, "만들 폴더 바꾸기", r"D:\rights");
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.servers_dir(), before);
    assert!(run.shows(cx, DECLINED));

    run.backend.answer_rights(RightsAnswer::Given);
    run.pick(cx, "만들 폴더 바꾸기", r"D:\rights");
    assert_eq!(run.servers_dir(), Path::new(r"D:\rights"));
    assert!(!run.shows(cx, DECLINED));

    run.pick(cx, "만들 폴더 바꾸기", r"D:\never");
    assert_eq!(run.backend.prompts().len(), 2);
    assert!(run.shows(cx, WINDOWS_FOLDER));
    assert_eq!(run.servers_dir(), Path::new(r"D:\rights"));
}

fn moves(run: &Run) -> usize {
    run.count(|call| matches!(call, Call::MovePlace(Kind::Java, _)))
}

#[gpui_kit::test]
fn java_is_moved_once_the_rights_are_given(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new().with_server(OAK, NAME));
    run.backend.need_rights(r"D:\java", Use::Java);
    run.backend.hold_rights();
    run.show_folders(cx);
    run.pick(cx, "Java 폴더 바꾸기", r"D:\java");
    assert_eq!(
        run.backend.prompts(),
        [(PathBuf::from(r"D:\java"), Use::Java)]
    );
    assert!(run.has(cx, WAITS));
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(moves(&run), 2);
    assert!(run.count(|call| matches!(call, Call::ArmRestart)) == 1);
}

#[gpui_kit::test]
fn java_that_is_not_allowed_stays_where_it_is(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new().with_server(OAK, NAME));
    run.backend.need_rights(r"D:\java", Use::Java);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.show_folders(cx);
    run.pick(cx, "Java 폴더 바꾸기", r"D:\java");
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(moves(&run), 1);
    assert_eq!(run.count(|call| matches!(call, Call::ArmRestart)), 0);
    assert!(run.shows(cx, DECLINED));
    assert!(!run.disabled(cx, "Java 폴더 바꾸기"));
}

// Backups

fn with_backups() -> DemoBackend {
    let backend = DemoBackend::empty_mockup().with_server(OAK, NAME);
    let mut plans = Plans::default();
    plans.set_auto_backup(Some(When::Every { minutes: 180 }));
    plans.backup.dir = Some(r"D:\old".into());
    backend.set_plans(OAK, plans);
    backend
}

fn backup_page(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    let run = launch(cx, backend);
    run.click(cx, "백업");
    run
}

fn plan_writes(run: &Run) -> usize {
    run.count(|call| matches!(call, Call::SetBackupPlan(..)))
}

#[gpui_kit::test]
fn a_folder_of_the_backups_is_taken_once_the_rights_are_given(cx: &mut TestAppContext) {
    let run = backup_page(cx, with_backups());
    run.backend.need_rights(r"D:\new", Use::Backups);
    run.click(cx, "백업 설정");
    run.backend.hold_rights();
    run.pick(cx, "백업 폴더 바꾸기", r"D:\new");
    assert_eq!(
        run.backend.prompts(),
        [(PathBuf::from(r"D:\new"), Use::Backups)]
    );
    assert!(run.has(cx, WAITS));
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(plan_writes(&run), 2);
    assert!(run.shows(cx, r"D:\new"));
}

#[gpui_kit::test]
fn a_folder_of_the_backups_that_is_not_allowed_stays(cx: &mut TestAppContext) {
    let run = backup_page(cx, with_backups());
    run.backend.need_rights(r"D:\new", Use::Backups);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.click(cx, "백업 설정");
    run.pick(cx, "백업 폴더 바꾸기", r"D:\new");
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(plan_writes(&run), 1);
    assert!(run.shows(cx, DECLINED));
}

fn manual_backups(run: &Run) -> usize {
    run.count(|call| matches!(call, Call::BackUp(..)))
}

#[gpui_kit::test]
fn a_first_backup_by_hand_asks_for_the_rights_before_it_is_made(cx: &mut TestAppContext) {
    let run = backup_page(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.hold_rights();
    run.click(cx, "지금 백업");
    run.answer(cx, "백업하기");
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(manual_backups(&run), 0, "no backup is begun before");
    assert!(run.has(cx, WAITS));
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(manual_backups(&run), 1);
    assert!(!run.has(cx, WAITS));
}

#[gpui_kit::test]
fn a_backup_by_hand_that_is_not_allowed_says_so(cx: &mut TestAppContext) {
    let run = backup_page(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.click(cx, "지금 백업");
    run.answer(cx, "백업하기");
    assert_eq!(manual_backups(&run), 0);
    assert!(run.shows(cx, DECLINED));
    assert!(run.shows(cx, "'참나무 마을'을 백업하지 못했습니다"));
}

fn failed_backup(id: u64, folder: &str) -> BackupJob {
    BackupJob {
        id,
        server_id: OAK.to_string(),
        work: Work::Auto,
        stage: Stage::Waiting,
        done: 0,
        total: None,
        state: JobState::Failed(Arc::new(Error::NeedsRights {
            folder: folder.into(),
            what: Use::Backups,
        })),
    }
}

/// The app after an automatic backup failed for lack of rights.
fn after_a_failed_backup(cx: &mut TestAppContext) -> Run {
    let run = launch(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.set_backup_cause(7, cause_of_seven());
    run.backend
        .set_backup_jobs(vec![failed_backup(7, r"D:\backups")]);
    cx.run_until_parked();
    run
}

/// Why the backup was to be made that failed as the job 7.
fn cause_of_seven() -> Cause {
    Cause::Every { minutes: 180 }
}

/// The automatic backups that were asked for.
fn backed_up_again(run: &Run) -> Vec<Cause> {
    let calls = run.backend.calls().into_iter();
    calls
        .filter_map(|call| match call {
            Call::BackUpAuto(_, cause) => Some(cause),
            _ => None,
        })
        .collect()
}

#[gpui_kit::test]
fn an_automatic_backup_brings_no_prompt_but_a_notice_with_the_way(cx: &mut TestAppContext) {
    let run = after_a_failed_backup(cx);
    assert!(run.backend.prompts().is_empty());
    assert!(run.shows(cx, "'참나무 마을'을 백업하지 못했습니다"));
    // Nobody has said no to Windows: nothing was asked.
    assert!(run.shows(cx, NEEDS_RIGHTS), "{:?}", run.names(cx));
    assert!(!run.shows(cx, DECLINED));
    // Nothing that draws or reads anew asks either.
    run.show_page(cx, Page::Backup);
    run.show_page(cx, Page::Schedule);
    assert!(run.backend.prompts().is_empty());

    run.answer(cx, ALLOW);
    assert_eq!(
        run.backend.prompts(),
        [(PathBuf::from(r"D:\backups"), Use::Backups)]
    );
    assert_eq!(
        backed_up_again(&run),
        [cause_of_seven()],
        "that backup, once"
    );
}

#[gpui_kit::test]
fn a_backup_that_is_still_not_allowed_is_not_made(cx: &mut TestAppContext) {
    let run = after_a_failed_backup(cx);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.answer(cx, ALLOW);
    assert!(backed_up_again(&run).is_empty());
    assert!(run.shows(cx, DECLINED));
}

#[gpui_kit::test]
fn the_balloon_of_a_failed_backup_leads_to_the_app_and_the_window_has_the_way(
    cx: &mut TestAppContext,
) {
    let run = launch(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    // A server that is on keeps the app when its window is closed.
    run.backend.set_state(
        OAK,
        RunState::Running {
            since: std::time::SystemTime::now(),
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

    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.set_backup_cause(7, cause_of_seven());
    run.backend
        .set_backup_jobs(vec![failed_backup(7, r"D:\backups")]);
    cx.run_until_parked();
    assert!(
        run.desktop
            .told
            .borrow()
            .contains(&Notification::BackupFailed)
    );
    assert!(run.backend.prompts().is_empty());

    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert!(run.has(cx, ALLOW));
    run.answer(cx, ALLOW);
    assert_eq!(backed_up_again(&run), [cause_of_seven()]);
}

#[gpui_kit::test]
fn the_window_closed_while_windows_asks_leaves_one_work(cx: &mut TestAppContext) {
    let run = backup_page(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    run.backend.set_state(
        OAK,
        RunState::Running {
            since: std::time::SystemTime::now(),
        },
    );
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.hold_rights();
    run.click(cx, "지금 백업");
    run.answer(cx, "백업하기");
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(manual_backups(&run), 1);
}

#[gpui_kit::test]
fn a_server_removed_while_windows_asks_leaves_one_answer(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup()
        .with_server(OAK, NAME)
        .with_server(LAB, "모드 실험실");
    let run = backup_page(cx, demo);
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.hold_rights();
    run.click(cx, "지금 백업");
    run.answer(cx, "백업하기");
    drop(run.backend.forget(OAK));
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(run.backend.prompts().len(), 1);
    // Nothing is backed up, and what the user sees is the list without the
    // server, with nothing said and nothing waiting.
    assert_eq!(manual_backups(&run), 0);
    assert!(!run.shows(cx, NAME), "{:?}", run.names(cx));
    assert!(run.shows(cx, "모드 실험실"));
    assert!(!run.shows(cx, "백업하지 못했습니다"));
    assert!(!run.has(cx, WAITS));
}

// Worlds, cores, contents and packs

#[gpui_kit::test]
fn a_world_is_changed_once_the_rights_are_given(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::content_mockup());
    run.click(cx, "콘텐츠");
    run.click(cx, "월드");
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.hold_rights();
    run.click(cx, "하늘섬 월드로 바꾸기");
    run.answer(cx, "끄고 바꾸기");
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.count(|call| matches!(call, Call::UseWorld(..))), 0);
    assert!(run.has(cx, WAITS));
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(run.count(|call| matches!(call, Call::UseWorld(..))), 1);
}

#[gpui_kit::test]
fn a_core_is_changed_once_the_rights_are_given(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::core_mockup());
    // Nothing is asked of a server that is off.
    run.backend.set_state(OAK, RunState::Stopped);
    run.backend.set_core_answers(|_| CanChange::Yes {
        concerns: Vec::new(),
        may_exceed: false,
        seen: CoreSeen::stand_in(0),
    });
    cx.run_until_parked();
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.click(cx, "서버의 코어 바꾸기");
    run.answer(cx, "바꾸기");
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.count(|call| matches!(call, Call::ChangeCore(..))), 2);
}

#[gpui_kit::test]
fn contents_are_changed_once_the_rights_are_given(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::content_mockup());
    run.click(cx, "콘텐츠");
    run.backend.need_rights(r"D:\backups", Use::Backups);
    let changes = |run: &Run| run.count(|call| matches!(call, Call::ChangeContent(..)));
    run.click(cx, "Chunky 켜기");
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(changes(&run), 1, "the work is done once, after the prompt");
}

#[gpui_kit::test]
fn a_pack_is_updated_once_the_rights_are_given(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::pack_mockup());
    cx.update(|cx| run.model.update(cx, |model, cx| model.select("cobble", cx)));
    cx.run_until_parked();
    run.click(cx, "콘텐츠");
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.click(cx, "Cobblemon 업데이트");
    // The question of the update is asked for first, and takes the rights.
    assert_eq!(run.backend.prompts().len(), 1);
    assert!(!run.shows(cx, DECLINED));
    run.answer(cx, "끄고 업데이트");
    assert_eq!(run.count(|call| matches!(call, Call::UpdatePack(..))), 1);
}

#[gpui_kit::test]
fn a_pack_update_that_is_not_allowed_says_so(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::pack_mockup());
    cx.update(|cx| run.model.update(cx, |model, cx| model.select("cobble", cx)));
    cx.run_until_parked();
    run.click(cx, "콘텐츠");
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.click(cx, "Cobblemon 업데이트");
    assert_eq!(run.backend.prompts().len(), 1);
    assert!(run.shows(cx, DECLINED));
}

// Starts and jobs

fn needs_backups() -> Error {
    Error::NeedsRights {
        folder: r"D:\backups".into(),
        what: Use::Backups,
    }
}

#[gpui_kit::test]
fn a_start_refused_for_rights_goes_on_once_they_are_given(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    run.backend
        .fail_next_start(StartError::Other(needs_backups()));
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.start(OAK, false, cx))
    });
    cx.run_until_parked();
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.count(|call| matches!(call, Call::Start(..))), 2);
    assert!(!run.shows(cx, "켜지 않았습니다"));
}

#[gpui_kit::test]
fn the_start_button_turns_while_windows_is_asked(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    run.backend
        .fail_next_start(StartError::Other(needs_backups()));
    run.backend.hold_rights();
    run.click(cx, "켜기");
    assert_eq!(run.backend.prompts().len(), 1);
    assert!(run.has(cx, WAITS));
    assert!(run.disabled(cx, "켜기"));
    // The line of the server on the home page has a button of its own.
    run.show_page(cx, Page::Home);
    let line = format!("{NAME} 켜기");
    assert!(run.has(cx, WAITS));
    assert!(run.disabled(cx, &line));
    run.backend.release_rights();
    cx.run_until_parked();
    assert!(!run.has(cx, WAITS));
}

#[gpui_kit::test]
fn a_retry_of_a_job_that_failed_for_rights_asks_and_the_failed_one_goes(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    run.backend.need_rights(r"D:\servers", Use::Servers);
    run.backend.fail_job(
        job,
        Error::NeedsRights {
            folder: r"D:\servers".into(),
            what: Use::Servers,
        },
    );
    cx.run_until_parked();
    assert!(
        run.backend.prompts().is_empty(),
        "a job asks nothing by itself"
    );
    run.backend.hold_rights();
    run.click(cx, ALLOW);
    assert_eq!(run.backend.prompts().len(), 1);
    assert!(run.has(cx, WAITS));
    assert!(run.disabled(cx, ALLOW));
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(run.count(|call| matches!(call, Call::RetryJob(_))), 1);
    let listed = cx.read(|cx| {
        let model = run.model.read(cx);
        model.downloads().map(|job| job.id).collect::<Vec<_>>()
    });
    assert!(
        !listed.contains(&job),
        "the one that failed for that is gone"
    );
}

#[gpui_kit::test]
fn a_retry_among_the_downloads_turns_while_windows_is_asked(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    run.backend.need_rights(r"D:\servers", Use::Servers);
    run.backend.fail_job(
        job,
        Error::NeedsRights {
            folder: r"D:\servers".into(),
            what: Use::Servers,
        },
    );
    run.show_page(cx, Page::Home);
    run.backend.hold_rights();
    run.click(cx, "다운로드");
    let retry = "겨울 서버 권한 허용";
    run.click(cx, retry);
    assert_eq!(run.backend.prompts().len(), 1);
    assert!(run.has(cx, WAITS));
    assert!(run.disabled(cx, retry));
}

/// The new version does not come while the prompt of Windows is open: that holds
/// the program of the app, and the answer would find no one.
#[gpui_kit::test]
fn a_new_version_waits_while_windows_asks_for_rights(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new().with_server(OAK, NAME));
    let holds = |cx: &mut TestAppContext| cx.update(|cx| run.model.read(cx).holds_update(cx));
    assert_eq!(holds(cx), None);
    run.backend.need_rights(r"D:\java", Use::Java);
    run.backend.hold_rights();
    cx.update(|cx| {
        run.model.update(cx, |model, cx| {
            model.move_place(Kind::Java, PathBuf::from(r"D:\java"), cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(holds(cx), Some("하던 일이 끝나면 바꿉니다"));
}

// A press that was overtaken

fn parent(writable: bool, rights: Need) -> ParentFolder {
    ParentFolder {
        writable,
        one_drive: false,
        own: false,
        rights,
    }
}

/// Chooses where the new server of the form is made.
fn choose_parent(run: &Run, cx: &mut TestAppContext, dir: &str) {
    let dir = PathBuf::from(dir);
    cx.update(|cx| {
        let form = run.model.read(cx).add_form().clone();
        form.update(cx, |form, cx| form.set_parent(dir, None, cx));
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_picked_folder_that_was_overtaken_brings_no_prompt(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_parent(r"D:\rights", parent(false, Need::Rights));
    demo.need_rights(r"D:\rights", Use::Servers);
    let run = launch(cx, demo);
    run.show_folders(cx);
    let slow = run.backend.hold_folder_checks();
    run.pick(cx, "만들 폴더 바꾸기", r"D:\rights");
    run.backend.stop_holding_folder_checks();
    run.pick(cx, "만들 폴더 바꾸기", r"D:\other");

    slow.send_replace(false);
    cx.run_until_parked();

    assert!(run.backend.prompts().is_empty());
    assert_eq!(run.servers_dir(), Path::new(r"D:\other"));
    assert!(!run.shows(cx, DECLINED));
}

#[gpui_kit::test]
fn a_draft_that_was_overtaken_brings_no_prompt(cx: &mut TestAppContext) {
    let run = new_server(cx);
    let slow = run.backend.hold_folder_checks();
    run.make(cx);
    // Another folder is chosen before the first one is answered for.
    choose_parent(&run, cx, r"D:\elsewhere");

    slow.send_replace(false);
    cx.run_until_parked();

    assert!(run.backend.prompts().is_empty());
    assert_eq!(run.installs(), 0);
    assert!(!run.shows(cx, DECLINED));
}

#[gpui_kit::test]
fn what_is_said_of_an_old_folder_is_not_written_onto_a_new_draft(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.backend.never_give(run.servers_dir(), Never::System);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    let slow = run.backend.hold_folder_checks();
    run.make(cx);
    choose_parent(&run, cx, r"D:\elsewhere");

    slow.send_replace(false);
    cx.run_until_parked();

    assert!(!run.shows(cx, WINDOWS_FOLDER), "{:?}", run.names(cx));
}

// One prompt, and one work of one press

/// Two servers, whose backup folder takes rights.
fn two_to_back_up(cx: &mut TestAppContext) -> Run {
    let demo = DemoBackend::empty_mockup()
        .with_server(OAK, NAME)
        .with_server(LAB, "모드 실험실");
    let run = launch(cx, demo);
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run
}

fn back_up(run: &Run, cx: &mut TestAppContext, id: &str) {
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.back_up(id, String::new(), cx))
    });
    cx.run_until_parked();
}

fn backups_of(run: &Run, id: &str) -> usize {
    run.count(|call| matches!(call, Call::BackUp(of, _) if of == id))
}

#[gpui_kit::test]
fn a_need_that_comes_back_after_anothers_prompt_ends_quietly(cx: &mut TestAppContext) {
    let run = two_to_back_up(cx);
    let slow = run.backend.hold_folder_checks();
    back_up(&run, cx, OAK);
    run.backend.stop_holding_folder_checks();
    back_up(&run, cx, LAB);
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(backups_of(&run, LAB), 1);

    slow.send_replace(false);
    cx.run_until_parked();

    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(backups_of(&run, OAK), 0);
    assert!(!run.shows(cx, DECLINED));
}

#[gpui_kit::test]
fn a_press_made_while_another_prompt_is_up_ends_quietly(cx: &mut TestAppContext) {
    let run = two_to_back_up(cx);
    run.backend.hold_rights();
    back_up(&run, cx, OAK);
    // The demo gives the folder as soon as it is asked; this one takes rights.
    run.backend.need_rights(r"D:\backups", Use::Backups);
    let slow = run.backend.hold_folder_checks();
    back_up(&run, cx, LAB);
    run.backend.release_rights();
    cx.run_until_parked();

    slow.send_replace(false);
    cx.run_until_parked();

    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(backups_of(&run, LAB), 0);
    assert!(!run.shows(cx, DECLINED));
}

#[gpui_kit::test]
fn a_pack_looked_at_while_windows_asks_for_another_is_not_told_as_declined(
    cx: &mut TestAppContext,
) {
    let run = launch(cx, DemoBackend::pack_mockup());
    cx.update(|cx| run.model.update(cx, |model, cx| model.select("cobble", cx)));
    cx.run_until_parked();
    run.click(cx, "콘텐츠");
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.hold_rights();
    back_up(&run, cx, OAK);
    run.backend.need_rights(r"D:\backups", Use::Backups);

    run.click(cx, "Cobblemon 업데이트");

    assert_eq!(run.backend.prompts().len(), 1);
    assert!(!run.shows(cx, DECLINED), "{:?}", run.names(cx));
    // Its question goes, and the button can be pressed again.
    assert!(!run.has(cx, "끄고 업데이트"));
    assert!(run.has(cx, "Cobblemon 업데이트"));
}

#[gpui_kit::test]
fn two_presses_of_a_copy_before_it_is_one_make_one(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::copy_mockup());
    let slow = run.backend.hold_folder_checks();
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    for _ in 0..2 {
        run.click(cx, "서버 복사");
        run.answer(cx, "복사");
        run.answer(cx, "동의하고 복사");
    }
    slow.send_replace(false);
    cx.run_until_parked();
    assert_eq!(run.count(|call| matches!(call, Call::Copy(_))), 1);
}

// Closing the window

fn close_window(run: &Run, cx: &mut TestAppContext) {
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
}

/// Ends the job that was begun last.
fn finish_the_job(run: &Run, cx: &mut TestAppContext) {
    let job = run.backend.jobs_now().last().unwrap().id;
    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_window_closed_during_the_look_keeps_the_app_until_the_work_is_done(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    let slow = run.backend.hold_folder_checks();
    run.make(cx);

    close_window(&run, cx);
    assert_eq!(run.desktop.quits.get(), 0);

    slow.send_replace(false);
    cx.run_until_parked();
    assert_eq!(run.installs(), 1);
    // The job it became is waited for as any download.
    assert_eq!(run.desktop.quits.get(), 0);
    finish_the_job(&run, cx);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_window_closed_while_windows_asks_keeps_the_app_until_the_work_is_done(
    cx: &mut TestAppContext,
) {
    let run = new_server(cx);
    run.backend.hold_rights();
    run.make(cx);

    close_window(&run, cx);
    assert_eq!(run.desktop.quits.get(), 0);

    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(run.installs(), 1);
    assert_eq!(run.desktop.quits.get(), 0);
    finish_the_job(&run, cx);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn an_app_whose_window_was_closed_ends_once_windows_was_said_no(cx: &mut TestAppContext) {
    let run = new_server(cx);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.backend.hold_rights();
    run.make(cx);
    close_window(&run, cx);
    assert_eq!(run.desktop.quits.get(), 0);

    run.backend.release_rights();
    cx.run_until_parked();

    assert_eq!(run.installs(), 0);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_window_that_was_opened_again_keeps_the_app(cx: &mut TestAppContext) {
    let run = new_server(cx);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.backend.hold_rights();
    run.make(cx);
    close_window(&run, cx);
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();

    run.backend.release_rights();
    cx.run_until_parked();

    assert_eq!(run.desktop.quits.get(), 0);
}

#[gpui_kit::test]
fn ending_the_app_by_its_word_does_not_wait_for_windows(cx: &mut TestAppContext) {
    let run = new_server(cx);
    run.backend.hold_rights();
    run.make(cx);
    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
}

/// The question of an update of a modpack, whose file is still looked at. No server is
/// on unless `is_on`.
fn looking_at_a_pack(cx: &mut TestAppContext, is_on: bool) -> Run {
    let run = launch(cx, DemoBackend::pack_mockup());
    run.backend.set_jobs(Vec::new());
    cx.run_until_parked();
    if !is_on {
        let ids: Vec<String> = cx.read(|cx| run.model.read(cx).live());
        for id in ids {
            run.backend.set_state(&id, RunState::Stopped);
        }
        cx.run_until_parked();
    }
    cx.update(|cx| run.model.update(cx, |model, cx| model.select("cobble", cx)));
    cx.run_until_parked();
    run.click(cx, "콘텐츠");
    run.backend.hold_pack_asks();
    run
}

fn look(run: &Run, cx: &mut TestAppContext) {
    run.click(cx, "Cobblemon 업데이트");
    assert_eq!(run.backend.pack_asks(), (1, 0));
}

/// One that the end of the app waits for.
fn download() -> JobView {
    JobView {
        id: 77,
        title: "겨울 서버".to_string(),
        step: Step::Download,
        done: 1,
        total: Some(2),
        state: JobState::Active,
        server_id: None,
        warnings: Vec::new(),
    }
}

/// Nobody has agreed to anything yet, and the look can take long.
#[gpui_kit::test]
fn the_end_of_the_app_does_not_wait_for_a_pack_that_is_only_looked_at(cx: &mut TestAppContext) {
    let run = looking_at_a_pack(cx, false);
    look(&run, cx);

    close_window(&run, cx);

    assert_eq!(run.desktop.quits.get(), 1);
    assert_eq!(run.backend.pack_asks(), (1, 1));
}

#[gpui_kit::test]
fn the_servers_are_stopped_at_once_while_a_pack_is_only_looked_at(cx: &mut TestAppContext) {
    let run = looking_at_a_pack(cx, true);
    run.model.update(cx, |model, cx| {
        model.change_settings(|settings| settings.close = CloseBehavior::StopServers, cx);
    });
    cx.run_until_parked();
    look(&run, cx);

    close_window(&run, cx);

    assert_eq!(
        run.count(|call| matches!(call, Call::Stop(id) if id == "cobble")),
        1
    );
    assert_eq!(run.backend.pack_asks(), (1, 1));
}

/// It ends once the download is through, and not later for the look.
#[gpui_kit::test]
fn an_app_that_ends_after_a_download_does_not_wait_for_a_look_at_a_pack(cx: &mut TestAppContext) {
    let run = looking_at_a_pack(cx, false);
    run.backend.set_jobs(vec![download()]);
    cx.run_until_parked();
    look(&run, cx);

    close_window(&run, cx);

    assert_eq!(run.backend.pack_asks(), (1, 1));
    assert_eq!(run.desktop.quits.get(), 0);
    run.backend.finish_job(77, Vec::new());
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn another_press_is_waited_for_beside_the_look_at_a_pack(cx: &mut TestAppContext) {
    let run = looking_at_a_pack(cx, false);
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.hold_rights();
    back_up(&run, cx, OAK);
    assert_eq!(run.backend.prompts().len(), 1);
    look(&run, cx);

    close_window(&run, cx);

    assert_eq!(run.backend.pack_asks(), (1, 1));
    assert_eq!(run.desktop.quits.get(), 0);
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(backups_of(&run, OAK), 1);
}

#[gpui_kit::test]
fn a_window_that_only_goes_to_the_tray_gives_up_no_look_at_a_pack(cx: &mut TestAppContext) {
    let run = looking_at_a_pack(cx, true);
    look(&run, cx);

    close_window(&run, cx);

    assert_eq!(run.backend.pack_asks(), (1, 0));
    assert_eq!(run.desktop.quits.get(), 0);
}

/// The question of an update for whose look Windows is asked about the backup folder.
fn looking_by_rights(cx: &mut TestAppContext) -> Run {
    let run = looking_at_a_pack(cx, false);
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.hold_rights();
    run.click(cx, "Cobblemon 업데이트");
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.backend.pack_asks(), (0, 0));
    run
}

#[gpui_kit::test]
fn the_end_of_the_app_does_not_wait_for_the_second_look_at_a_pack(cx: &mut TestAppContext) {
    let run = looking_by_rights(cx);
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(run.backend.pack_asks(), (1, 0), "it is looked at once more");

    close_window(&run, cx);

    assert_eq!(run.desktop.quits.get(), 1);
    assert_eq!(run.backend.pack_asks(), (1, 1));
}

#[gpui_kit::test]
fn a_pack_whose_look_was_given_up_is_not_looked_at_once_windows_has_answered(
    cx: &mut TestAppContext,
) {
    for closes in [true, false] {
        let run = looking_by_rights(cx);
        match closes {
            true => close_window(&run, cx),
            false => run.click(cx, "취소"),
        }
        assert_eq!(run.desktop.quits.get(), u32::from(closes));

        run.backend.release_rights();
        cx.run_until_parked();
        assert_eq!(run.backend.pack_asks(), (0, 0), "{closes}");
        assert_eq!(run.desktop.quits.get(), u32::from(closes));
    }
}

/// The question would have no answer any more once the window is back.
#[gpui_kit::test]
fn a_window_that_is_only_made_small_has_no_question_without_a_look(cx: &mut TestAppContext) {
    const QUESTION: &str = "업데이트할까요?";
    for is_told in [false, true] {
        let run = looking_at_a_pack(cx, false);
        run.desktop.has_no_tray.set(true);
        run.backend.set_jobs(vec![download()]);
        cx.run_until_parked();
        look(&run, cx);
        if is_told {
            run.backend.release_pack_asks();
            cx.run_until_parked();
        }
        assert!(run.shows(cx, QUESTION), "{:?}", run.names(cx));

        close_window(&run, cx);

        // One that was answered can still be agreed to.
        assert_eq!(run.shows(cx, QUESTION), is_told, "{:?}", run.names(cx));
        assert_eq!(run.desktop.quits.get(), 0);
    }
}

/// A change can wait long for what tidies behind a backup, and has done nothing yet.
#[gpui_kit::test]
fn a_close_that_ends_the_app_ends_the_waits_until_the_user_is_back(cx: &mut TestAppContext) {
    for is_on in [false, true] {
        let run = looking_at_a_pack(cx, is_on);
        run.backend.need_rights(r"D:\backups", Use::Backups);
        run.backend.hold_rights();
        back_up(&run, cx, OAK);
        assert!(!run.backend.ends_waits());

        close_window(&run, cx);
        // Servers that go on keep the app, and with it whatever waits.
        assert_eq!(run.backend.ends_waits(), !is_on);
        assert_eq!(run.desktop.quits.get(), 0);

        cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
        cx.run_until_parked();
        assert!(!run.backend.ends_waits());

        run.backend.release_rights();
        cx.run_until_parked();
        assert_eq!(run.desktop.quits.get(), 0);
        assert!(!run.backend.ends_waits());
    }
}

// A restart and a start

fn running() -> RunState {
    RunState::Running {
        since: std::time::SystemTime::now(),
    }
}

/// A server that is on, whose restart takes rights, and Windows stays up.
fn restart_held(cx: &mut TestAppContext) -> Run {
    let run = launch(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    run.backend.set_state(OAK, running());
    cx.run_until_parked();
    run.backend.need_rights(r"D:\backups", Use::Backups);
    run.backend.hold_rights();
    run.click(cx, "다시 시작");
    assert_eq!(run.backend.prompts().len(), 1);
    run
}

fn restarts(run: &Run) -> usize {
    run.count(|call| matches!(call, Call::Restart(_)))
}

#[gpui_kit::test]
fn restart_turns_while_windows_is_asked(cx: &mut TestAppContext) {
    let run = restart_held(cx);
    assert!(run.has(cx, WAITS));
    assert!(run.disabled(cx, "다시 시작"));
    // The server runs on, and can still be told to stop.
    assert!(!run.disabled(cx, "끄기"));
    run.backend.release_rights();
    cx.run_until_parked();
    assert_eq!(restarts(&run), 2);
    assert!(!run.has(cx, WAITS));
}

// The core sees to it that no other run is stopped: what it is told is the
// run that was pressed for.
#[gpui_kit::test]
fn a_restart_asks_again_for_the_run_it_was_pressed_for(cx: &mut TestAppContext) {
    let run = restart_held(cx);
    let pressed = run.backend.restart_runs()[0];
    assert!(pressed.is_some());
    run.backend.set_state(OAK, RunState::Stopped);
    run.backend.set_state(OAK, running());
    cx.run_until_parked();

    run.backend.release_rights();
    cx.run_until_parked();

    assert_eq!(run.backend.restart_runs(), [pressed, pressed]);
}

#[gpui_kit::test]
fn a_restart_starts_a_server_that_went_off_while_windows_asked(cx: &mut TestAppContext) {
    let run = restart_held(cx);
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();

    run.backend.release_rights();
    cx.run_until_parked();

    assert_eq!(restarts(&run), 2);
}

#[gpui_kit::test]
fn a_restart_stays_off_once_stop_was_pressed(cx: &mut TestAppContext) {
    let run = restart_held(cx);
    cx.update(|cx| run.model.update(cx, |model, cx| model.stop(OAK, cx)));
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();

    run.backend.release_rights();
    cx.run_until_parked();

    assert_eq!(restarts(&run), 1);
    assert!(!run.has(cx, WAITS));
}

#[gpui_kit::test]
fn a_start_stays_off_once_stop_was_pressed(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    run.backend
        .fail_next_start(StartError::Other(needs_backups()));
    run.backend.hold_rights();
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.start(OAK, false, cx))
    });
    cx.run_until_parked();
    cx.update(|cx| run.model.update(cx, |model, cx| model.stop(OAK, cx)));
    cx.run_until_parked();

    run.backend.release_rights();
    cx.run_until_parked();

    assert_eq!(run.count(|call| matches!(call, Call::Start(..))), 1);
}

#[gpui_kit::test]
fn quitting_does_not_wait_for_the_prompt_of_a_restart(cx: &mut TestAppContext) {
    let run = restart_held(cx);
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();

    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    cx.run_until_parked();

    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_start_is_not_tried_again_for_a_server_that_was_started_meanwhile(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    run.backend
        .fail_next_start(StartError::Other(needs_backups()));
    run.backend.hold_rights();
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.start(OAK, false, cx))
    });
    cx.run_until_parked();
    run.backend.set_state(OAK, running());
    cx.run_until_parked();

    run.backend.release_rights();
    cx.run_until_parked();

    assert_eq!(run.count(|call| matches!(call, Call::Start(..))), 1);
    assert!(!run.shows(cx, "켜지 않았습니다"));
}

#[gpui_kit::test]
fn the_yes_to_the_eula_is_written_once(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    run.backend
        .fail_next_start(StartError::Problems(vec![Problem::EulaNotAccepted]));
    run.backend
        .fail_next_start(StartError::Other(needs_backups()));
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.start(OAK, false, cx))
    });
    cx.run_until_parked();
    run.answer(cx, "동의하고 켜기");

    assert_eq!(run.backend.prompts().len(), 1);
    let agreed = run.count(|call| matches!(call, Call::StartAgreeing(..)));
    assert_eq!(agreed, 1);
    assert_eq!(run.count(|call| matches!(call, Call::Start(..))), 2);
}

// The notice of a failed automatic backup

#[gpui_kit::test]
fn the_notice_comes_back_until_the_backup_is_made(cx: &mut TestAppContext) {
    let run = after_a_failed_backup(cx);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.answer(cx, ALLOW);
    assert!(run.shows(cx, DECLINED));
    assert!(backed_up_again(&run).is_empty());

    run.backend.answer_rights(RightsAnswer::Given);
    run.answer(cx, ALLOW);

    assert_eq!(backed_up_again(&run), [cause_of_seven()]);
    assert!(!run.has(cx, ALLOW));
}

#[gpui_kit::test]
fn the_notice_comes_back_when_windows_asks_for_something_else(cx: &mut TestAppContext) {
    let run = after_a_failed_backup(cx);
    run.backend.hold_rights();
    back_up(&run, cx, OAK);
    assert_eq!(run.backend.prompts().len(), 1);
    run.backend.need_rights(r"D:\backups", Use::Backups);

    run.answer(cx, ALLOW);

    assert_eq!(run.backend.prompts().len(), 1);
    assert!(run.has(cx, ALLOW));
}

// The settings of the backups

#[gpui_kit::test]
fn a_setting_changed_while_a_folder_is_asked_about_is_kept_when_that_is_declined(
    cx: &mut TestAppContext,
) {
    let run = backup_page(cx, with_backups());
    run.backend.need_rights(r"D:\new", Use::Backups);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.backend.hold_rights();
    run.click(cx, "백업 설정");
    run.pick(cx, "백업 폴더 바꾸기", r"D:\new");
    let before = run.backend.plans_now(OAK).backup.on_stop;
    run.click(cx, "서버를 끌 때 백업");

    run.backend.release_rights();
    cx.run_until_parked();

    let plan = run.backend.plans_now(OAK).backup;
    assert_eq!(plan.on_stop, !before);
    assert_eq!(plan.dir, Some(r"D:\old".into()));
    assert!(run.shows(cx, DECLINED));
}

// The folder of what becomes a job

#[gpui_kit::test]
fn a_copy_goes_to_the_folder_that_was_asked_about(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::copy_mockup());
    let asked = run.servers_dir();
    let slow = run.backend.hold_folder_checks();
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run.click(cx, "서버 복사");
    run.answer(cx, "복사");
    run.answer(cx, "동의하고 복사");
    change_servers_dir(&run, cx, r"D:\other");

    slow.send_replace(false);
    cx.run_until_parked();

    assert_eq!(run.backend.copies()[0].parent_dir, Some(asked));
}

#[gpui_kit::test]
fn a_server_of_a_pack_goes_to_the_folder_that_was_asked_about(cx: &mut TestAppContext) {
    let run = launch(cx, pack_of_a_file());
    let asked = run.servers_dir();
    run.add_page(cx);
    run.click(cx, "모드팩");
    run.pick_file(cx, "파일로 만들기", r"D:\packs\sky.mrpack");
    let slow = run.backend.hold_folder_checks();
    run.make(cx);
    change_servers_dir(&run, cx, r"D:\other");

    slow.send_replace(false);
    cx.run_until_parked();

    assert_eq!(run.backend.pack_requests()[0].parent_dir, Some(asked));
    // The form is done with all the same once its server is there.
    finish_the_job(&run, cx);
    run.add_page(cx);
    run.click(cx, "모드팩");
    assert!(run.has(cx, "파일로 만들기"), "{:?}", run.names(cx));
}

fn change_servers_dir(run: &Run, cx: &mut TestAppContext, dir: &str) {
    let dir = PathBuf::from(dir);
    cx.update(|cx| {
        run.model.update(cx, |model, cx| {
            model.change_settings(|settings| settings.servers_dir = dir, cx)
        })
    });
    cx.run_until_parked();
}

// Words and buttons

#[gpui_kit::test]
fn a_chosen_folder_that_is_never_given_says_so_once(cx: &mut TestAppContext) {
    let demo = DemoBackend::empty_mockup();
    demo.set_parent(r"D:\never", parent(false, Need::Never(Never::System)));
    demo.never_give(r"D:\never", Never::System);
    let run = launch(cx, demo);
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    choose_parent(&run, cx, r"D:\never");
    run.make(cx);

    let names = run.names(cx);
    let said = names.iter().filter(|name| name.contains(WINDOWS_FOLDER));
    assert_eq!(said.count(), 1, "{names:?}");
}

#[gpui_kit::test]
fn a_download_that_failed_for_rights_has_the_way_instead_of_trying_again(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    run.make(cx);
    let job = run.backend.jobs_now()[0].id;
    run.backend.need_rights(r"D:\servers", Use::Servers);
    run.backend.fail_job(
        job,
        Error::NeedsRights {
            folder: r"D:\servers".into(),
            what: Use::Servers,
        },
    );
    cx.run_until_parked();
    // On the page it is watched on.
    assert!(run.has(cx, ALLOW), "{:?}", run.names(cx));
    assert!(!run.has(cx, "다시 시도"));
    // And in the list of downloads.
    run.show_page(cx, Page::Home);
    run.click(cx, "다운로드");
    assert!(run.has(cx, "겨울 서버 권한 허용"), "{:?}", run.names(cx));
    assert!(!run.has(cx, "겨울 서버 다시 시도"));
    run.click(cx, "겨울 서버 권한 허용");
    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(run.count(|call| matches!(call, Call::RetryJob(_))), 1);
}

// The close of the window waits for what was pressed

#[gpui_kit::test]
fn a_window_closed_while_backups_are_in_hand_keeps_a_backup_that_was_pressed(
    cx: &mut TestAppContext,
) {
    let run = backup_page(cx, with_backups());
    run.backend.need_rights(r"D:\backups", Use::Backups);
    let slow = run.backend.hold_folder_checks();
    run.click(cx, "지금 백업");
    run.answer(cx, "백업하기");
    // As the core: the look at the folder counts as backup work.
    run.backend.set_backup_work(1);
    cx.run_until_parked();

    close_window(&run, cx);
    run.backend.stop_holding_folder_checks();
    slow.send_replace(false);
    cx.run_until_parked();

    assert_eq!(run.backend.prompts().len(), 1);
    assert_eq!(manual_backups(&run), 1);
    assert_eq!(run.desktop.quits.get(), 0, "the backup is in hand still");
    run.backend.set_backup_work(0);
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn a_window_closed_during_a_move_keeps_the_app_until_it_starts_again(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new());
    run.backend.need_rights(r"D:\java", Use::Java);
    run.backend.hold_rights();
    run.show_folders(cx);
    run.pick(cx, "Java 폴더 바꾸기", r"D:\java");
    close_window(&run, cx);
    assert_eq!(run.desktop.quits.get(), 0);

    run.backend.release_rights();
    cx.run_until_parked();

    assert_eq!(run.count(|call| matches!(call, Call::ArmRestart)), 1);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn the_notice_is_kept_when_the_window_was_closed_and_windows_was_said_no(cx: &mut TestAppContext) {
    let run = after_a_failed_backup(cx);
    run.backend.answer_rights(RightsAnswer::Declined);
    run.backend.hold_rights();
    run.answer(cx, ALLOW);
    close_window(&run, cx);

    run.backend.release_rights();
    cx.run_until_parked();

    assert_eq!(run.desktop.quits.get(), 0);
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert!(run.has(cx, ALLOW), "{:?}", run.names(cx));
}

// The way of adding that was left

/// Another way of adding a server is chosen.
fn way(run: &Run, cx: &mut TestAppContext, name: &str) {
    run.click(cx, name);
}

#[gpui_kit::test]
fn a_new_server_whose_way_was_left_brings_no_prompt(cx: &mut TestAppContext) {
    let run = new_server(cx);
    let slow = run.backend.hold_folder_checks();
    run.make(cx);
    way(&run, cx, "서버 불러오기");

    slow.send_replace(false);
    cx.run_until_parked();

    assert!(run.backend.prompts().is_empty());
    assert_eq!(run.installs(), 0);
}

#[gpui_kit::test]
fn a_server_whose_way_was_left_does_not_take_the_screen(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.add_page(cx);
    run.type_into(cx, "이름", "겨울 서버");
    let slow = run.backend.hold_folder_checks();
    run.make(cx);
    way(&run, cx, "모드팩");

    slow.send_replace(false);
    cx.run_until_parked();

    assert_eq!(run.installs(), 1);
    assert!(cx.read(|cx| run.model.read(cx).watching().is_none()));
}

#[gpui_kit::test]
fn two_presses_of_a_backup_by_hand_are_one(cx: &mut TestAppContext) {
    let run = backup_page(cx, with_backups());
    let slow = run.backend.hold_folder_checks();
    for _ in 0..2 {
        cx.update(|cx| {
            run.model
                .update(cx, |model, cx| model.back_up(OAK, String::new(), cx))
        });
    }
    cx.run_until_parked();

    slow.send_replace(false);
    cx.run_until_parked();

    assert_eq!(manual_backups(&run), 1);
}

// A backup folder that is never given

#[gpui_kit::test]
fn an_owed_backup_is_made_once_another_folder_is_chosen(cx: &mut TestAppContext) {
    let run = after_a_failed_backup(cx);
    run.backend.never_give(r"D:\backups", Never::System);
    run.answer(cx, ALLOW);
    assert!(run.shows(cx, WINDOWS_FOLDER), "{:?}", run.names(cx));
    assert!(!run.has(cx, ALLOW));
    assert!(backed_up_again(&run).is_empty());

    run.backend.give_every_folder();
    choose_backup_folder(&run, cx, r"D:\other");

    assert_eq!(backed_up_again(&run), [cause_of_seven()]);
    assert!(!run.shows(cx, WINDOWS_FOLDER), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_backup_that_is_never_given_at_once_is_owed_too(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup().with_server(OAK, NAME));
    let mut failed = failed_backup(7, r"D:\backups");
    failed.state = JobState::Failed(Arc::new(Error::NoRights(Never::System)));
    run.backend.set_backup_cause(7, cause_of_seven());
    run.backend.set_backup_jobs(vec![failed]);
    cx.run_until_parked();
    assert!(run.shows(cx, WINDOWS_FOLDER), "{:?}", run.names(cx));

    choose_backup_folder(&run, cx, r"D:\other");
    choose_backup_folder(&run, cx, r"D:\third");

    assert_eq!(backed_up_again(&run), [cause_of_seven()], "owed once");
    assert!(!run.shows(cx, WINDOWS_FOLDER), "{:?}", run.names(cx));
}

fn choose_backup_folder(run: &Run, cx: &mut TestAppContext, dir: &str) {
    let mut plan = run.backend.plans_now(OAK).backup;
    plan.dir = Some(dir.into());
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.set_backup_plan(OAK, plan, false, cx))
    });
    cx.run_until_parked();
}

/// A backup that is owed, as its folder is never given.
fn owed(cx: &mut TestAppContext) -> Run {
    let run = after_a_failed_backup(cx);
    run.backend.never_give(r"D:\backups", Never::System);
    run.answer(cx, ALLOW);
    run.backend.give_every_folder();
    run
}

/// The job of an automatic backup that failed with `error`, as the core lists
/// it.
fn list_failed_backup(run: &Run, cx: &mut TestAppContext, id: u64, error: Error) {
    let mut failed = failed_backup(id, r"D:\other");
    failed.state = JobState::Failed(Arc::new(error));
    run.backend.set_backup_jobs(vec![failed]);
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_backup_that_is_given_up_stays_owed(cx: &mut TestAppContext) {
    let run = owed(cx);
    run.backend.fail_next_auto_backup(Error::Cancelled);
    choose_backup_folder(&run, cx, r"D:\other");
    assert_eq!(backed_up_again(&run).len(), 1);
    assert!(run.shows(cx, WINDOWS_FOLDER), "{:?}", run.names(cx));

    choose_backup_folder(&run, cx, r"D:\third");

    assert_eq!(backed_up_again(&run), [cause_of_seven(), cause_of_seven()]);
    assert!(!run.shows(cx, "백업하지 못했습니다"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_backup_that_failed_stays_owed_with_why(cx: &mut TestAppContext) {
    let run = owed(cx);
    let full = || Error::DiskFull { need: None };
    run.backend.fail_next_auto_backup(full());
    choose_backup_folder(&run, cx, r"D:\other");
    list_failed_backup(&run, cx, 8, full());
    // The words are of what went wrong now, not of the folder that was left.
    assert!(!run.shows(cx, WINDOWS_FOLDER), "{:?}", run.names(cx));
    assert!(run.shows(cx, "'참나무 마을'을 백업하지 못했습니다"));

    choose_backup_folder(&run, cx, r"D:\third");

    assert_eq!(backed_up_again(&run).len(), 2);
    assert!(!run.shows(cx, "백업하지 못했습니다"), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn a_backup_that_was_owed_is_not_made_again_after_the_button(cx: &mut TestAppContext) {
    let run = owed(cx);
    let needs = || Error::NeedsRights {
        folder: r"D:\other".into(),
        what: Use::Backups,
    };
    run.backend.fail_next_auto_backup(needs());
    choose_backup_folder(&run, cx, r"D:\other");
    list_failed_backup(&run, cx, 8, needs());
    run.answer(cx, ALLOW);

    choose_backup_folder(&run, cx, r"D:\third");

    assert_eq!(backed_up_again(&run).len(), 2);
}

// A folder that is listed again

#[gpui_kit::test]
fn a_folder_listed_after_its_way_was_left_does_not_take_the_screen(cx: &mut TestAppContext) {
    for way_taken in ["모드팩", "새로 만들기"] {
        let run = brought_in(cx, Folder::Saved(saved_config()));
        run.backend.hold_rights();
        run.click(cx, "다시 추가");
        way(&run, cx, way_taken);

        run.backend.release_rights();
        cx.run_until_parked();

        let listed = cx.read(|cx| {
            let model = run.model.read(cx);
            model.servers().iter().any(|item| item.name == "옛 마을")
        });
        assert!(listed, "{way_taken}");
        assert_eq!(run.page(cx), Page::AddServer, "{way_taken}");
    }
}
