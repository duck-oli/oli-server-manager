//! The screens of modpacks: finding one and making a server of it, a file of
//! the user's own, the pack as one row of the page of contents, its update and
//! the way back, and the keyboard. Against a backend that only remembers what
//! it was asked.

mod common;

use std::{
    path::PathBuf,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, ExternalPaths, FileDropEvent, InputEvent as _,
    PathPromptOptions, TestAppContext, VisualTestContext, Window,
    base::actions::Confirm,
    px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    backup::MayStop,
    content::{Edit, ItemId, Kind, Looked, Sha512, modrinth::What},
    jobs::JobState,
    model::{ArclightLoader, ServerKind},
    packs::{Inside, Pack, PackChanged, Read, Source},
    run::RunState,
    web_files::WebFile,
};
use mcsm_manager::{
    AppModel, Backend as _, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    explain, open_main_window,
};
use mcsm_ui::tokens::{motion, size as sizes};

const COBBLE: &str = "cobble";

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

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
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
    // Tall, so that the whole of a form is on it.
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1100.), px(1300.)));
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    run
}

/// The page for adding a server, with "모드팩" in front.
fn finding(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    let run = launch(cx, backend);
    run.step(cx, |window, cx| window.click("add-server", cx));
    run.click(cx, "모드팩");
    run
}

/// The page of contents of the server that was made of a pack.
fn contents(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    let run = launch(cx, backend);
    run.select(cx, COBBLE);
    run.click(cx, "콘텐츠");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Content);
    run
}

impl Run {
    fn open(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.read(|cx| self.model.read(cx).window())
            .expect("the window is open")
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
        self.names(cx);
        self.step(cx, |window, _| {
            let found = window.find_by_label(name);
            found.description().unwrap_or_default().to_string()
        })
    }

    fn focused(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window
                .try_find_by_label(name)
                .is_some_and(|found| found.focused() == Some(true))
        })
    }

    fn tab_to(&self, cx: &mut TestAppContext, target: &str) {
        for _ in 0..80 {
            self.press(cx, "tab");
            if self.focused(cx, target) {
                return;
            }
        }
        panic!("could not reach {target} with Tab");
    }

    /// Every name on the screen, as a screen reader is told them.
    fn names(&self, cx: &mut TestAppContext) -> Vec<String> {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            let tree = window.debug_a11y_tree_json().unwrap();
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            let mut names = Vec::new();
            collect(&tree, &mut names);
            names
        })
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
    }

    fn select(&self, cx: &mut TestAppContext, id: &str) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.select(id, cx)));
        cx.run_until_parked();
    }

    /// Opens a list and takes one of it.
    fn choose(&self, cx: &mut TestAppContext, list: &str, option: &str) {
        self.click(cx, list);
        self.click(cx, option);
    }

    /// Picks `file` in the dialog of Windows that is open.
    fn pick_file(&self, cx: &mut TestAppContext, file: &str) {
        self.click(cx, "파일로 만들기");
        let file = PathBuf::from(file);
        cx.simulate_path_prompt_response(move |options: &PathPromptOptions| {
            assert!(options.files);
            Some(vec![file])
        });
        cx.run_until_parked();
    }
}

impl Run {
    /// Asks for a server of the pack that is chosen, and says yes to the EULA.
    fn make(&self, cx: &mut TestAppContext) {
        self.click(cx, "서버 만들기");
        self.answer(cx, "동의하고 만들기");
    }

    /// Back to the modpacks of the page that adds a server, which opened from
    /// anywhere else begins at a new server.
    fn to_form(&self, cx: &mut TestAppContext) {
        self.step(cx, |window, cx| window.click("add-server", cx));
        // The step after a pack is chosen has no row of ways: it is there still.
        if self.has(cx, "모드팩") {
            self.click(cx, "모드팩");
        }
    }

    fn update(&self, cx: &mut TestAppContext, button: &str) {
        self.click(cx, "Cobblemon 업데이트");
        self.answer(cx, button);
    }

    fn open_kept(&self, cx: &mut TestAppContext) {
        self.click(cx, "모드팩 메뉴");
        self.click(cx, "보관한 내 파일");
    }

    fn game(&self, cx: &mut TestAppContext, id: &str) -> String {
        cx.read(|cx| {
            let servers = self.model.read(cx).servers();
            let server = servers.iter().find(|server| server.id == id).unwrap();
            server.view().unwrap().config.game.clone()
        })
    }

    fn wait(&self, cx: &mut TestAppContext, time: Duration) {
        cx.executor().advance_clock(time);
        cx.run_until_parked();
    }
}

fn running() -> RunState {
    RunState::Running {
        since: SystemTime::now(),
    }
}

fn job_of(backend: &DemoBackend) -> u64 {
    backend.jobs_now().last().expect("a job").id
}

fn dropped(backend: &DemoBackend) -> bool {
    let drop = Call::DropContentWaiting(COBBLE.into());
    backend.calls().contains(&drop)
}

fn forgot(backend: &DemoBackend) -> bool {
    let forget = Call::ForgetKept(COBBLE.into());
    backend.calls().contains(&forget)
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

fn pack(name: &str, kind: ServerKind, game: &str, mods: usize, bytes: u64) -> Pack {
    Pack {
        name: name.to_string(),
        version: Some("1.0".to_string()),
        kind,
        game: game.to_string(),
        build: None,
        downloads: Vec::new(),
        inside: vec![Inside {
            at: "mods/one.jar".to_string(),
            entry: 0,
            size: 10,
        }],
        mods,
        bytes,
        left_out: Vec::new(),
        players: None,
        curseforge: false,
        seen: None,
    }
}

#[gpui_kit::test]
fn a_pack_is_found_chosen_and_made_into_a_server(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    assert!(run.shows(cx, "Cobblemon"));
    assert!(run.shows(cx, "Medieval Kingdom"));

    // The filters narrow the search.
    run.click(cx, "Fabric");
    run.click(cx, "모험");
    run.click(cx, "마법 빼고 보기");
    let asked = run.backend.pack_searches().pop().unwrap();
    assert_eq!(
        asked.what,
        What::Pack {
            game: None,
            loaders: vec!["fabric".to_string()]
        }
    );
    assert_eq!(asked.with, ["adventure"]);
    assert_eq!(asked.without, ["magic"]);
    run.click(cx, "Fabric");
    run.click(cx, "모험");
    run.click(cx, "마법 빼고 보기");
    run.choose(cx, "버전", "1.21.1");
    let asked = run.backend.pack_searches().pop().unwrap();
    assert_eq!(
        asked.what,
        What::Pack {
            game: Some("1.21.1".to_string()),
            loaders: Vec::new()
        }
    );

    run.click(cx, "Cobblemon 고르기");
    assert!(run.shows(cx, "Fabric 1.21.1, 모드 36개, 126 MB"));
    assert_eq!(run.value(cx, "이름"), "Cobblemon");
    assert!(run.shows(cx, "이 PC는 16 GB입니다"));
    // Nothing is made before the user agrees.
    run.click(cx, "서버 만들기");
    assert!(run.shows(cx, "Minecraft EULA에 동의하시겠어요?"));
    assert!(run.backend.pack_requests().is_empty());
    run.answer(cx, "취소");
    assert!(run.backend.pack_requests().is_empty());

    run.choose(cx, "모드팩 버전", "1.8.3");
    run.click(cx, "서버 만들기");
    run.answer(cx, "동의하고 만들기");
    let requests = run.backend.pack_requests();
    let [request] = requests.as_slice() else {
        panic!("one server was asked for: {requests:?}");
    };
    assert!(request.eula_accepted);
    assert_eq!(request.name, "Cobblemon");
    assert_eq!(request.memory_mb, 6144);
    assert_eq!(request.kind, None, "the pack says it itself");
    let Source::Modrinth { project, version } = &request.source else {
        panic!("{:?}", request.source);
    };
    assert_eq!(
        (project.as_str(), version.number.as_str()),
        ("cobblemon", "1.8.3")
    );
    assert!(run.shows(cx, "서버를 만들고 있습니다"));
}

#[gpui_kit::test]
fn an_answer_that_comes_late_is_dropped(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.hold_pack_looks();
    let run = finding(cx, backend);

    run.click(cx, "Cobblemon 고르기");
    assert!(run.shows(cx, "모드팩 파일을 읽는 중"));
    assert!(!run.has(cx, "서버 만들기"));
    run.click(cx, "목록으로");
    run.click(cx, "Factory Days 고르기");
    // The first answer comes after the second pack was chosen.
    run.backend.release_pack_look(0);
    cx.run_until_parked();
    assert!(!run.shows(cx, "Fabric 1.21.1, 모드 36개"));
    assert!(run.shows(cx, "모드팩 파일을 읽는 중"));
    run.backend.release_pack_look(1);
    cx.run_until_parked();
    assert!(run.shows(cx, "Forge 1.20.1, 모드 203개"));
}

#[gpui_kit::test]
fn a_file_of_my_pc_makes_a_server_or_says_why_not(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());

    run.backend.set_pack_read(Ok(Read::NoMods));
    run.pick_file(cx, "D:\\packs\\list.zip");
    assert!(run.shows(
        cx,
        "이 파일에는 모드가 들어 있지 않습니다. 서버용 묶음(Server Pack)을 받아 주세요"
    ));
    assert!(!run.has(cx, "서버 만들기"));
    run.click(cx, "목록으로");

    run.backend.set_pack_read(Err(mcsm_core::Error::BadPack));
    run.pick_file(cx, "D:\\packs\\broken.mrpack");
    assert!(run.shows(cx, "이 모드팩 파일은 쓸 수 없습니다"));
    assert!(!run.has(cx, "서버 만들기"));
    run.click(cx, "목록으로");

    // A server pack that does not say what it is for is asked about. NeoForge
    // has nothing for 1.20.1: Forge is what comes nearest.
    run.backend.set_pack_read(Ok(Read::AskKind(pack(
        "Sky Village",
        ServerKind::NeoForge,
        "1.20.1",
        96,
        380 << 20,
    ))));
    run.pick_file(cx, "D:\\packs\\SkyVillage-Server.zip");
    assert!(run.shows(cx, "모드 96개, 380 MB"));
    // Only kinds that load what it brings.
    assert!(!run.has(cx, "Vanilla"));
    assert!(!run.has(cx, "Paper"));
    assert!(run.shows(cx, "Forge 후원하기"));
    run.click(cx, "서버 만들기");
    run.answer(cx, "동의하고 만들기");
    let request = run.backend.pack_requests().pop().unwrap();
    assert_eq!(
        request.kind,
        Some((ServerKind::Forge, "1.20.1".to_string()))
    );
    assert_eq!(request.loader, None);
    assert_eq!(request.name, "Sky Village");
    assert_eq!(
        request.source,
        Source::File(PathBuf::from("D:\\packs\\SkyVillage-Server.zip"))
    );
}

#[gpui_kit::test]
fn a_pack_file_that_is_another_by_then_is_looked_at_anew(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    let file = PathBuf::from("D:\\packs\\SkyVillage.mrpack");
    let looked = |mods: usize, seen: u8| {
        let mut pack = pack("Sky Village", ServerKind::Fabric, "1.21.1", mods, 1 << 20);
        pack.seen = Some(Sha512([seen; 64]));
        Ok(Read::Pack(pack))
    };
    run.backend.set_pack_read(looked(5, 1));
    run.pick_file(cx, "D:\\packs\\SkyVillage.mrpack");
    run.make(cx);
    // What is asked for is the very file that was looked at.
    let first = run.backend.pack_requests().pop().unwrap();
    assert_eq!(
        first.source,
        Source::Looked {
            file: file.clone(),
            sha512: Sha512([1; 64]),
        }
    );

    // Another by the time it is made: nothing is made, and it is looked at anew.
    run.backend.set_pack_read(looked(9, 2));
    let job = job_of(&run.backend);
    let changed = Error::Changed {
        name: "SkyVillage.mrpack".to_string(),
    };
    run.backend.fail_job(job, changed);
    cx.run_until_parked();
    assert_eq!(
        run.backend.pack_looks().last(),
        Some(&Source::File(file.clone()))
    );
    assert_eq!(run.backend.pack_looks().len(), 2);

    run.click(cx, "고쳐서 다시 만들기");
    assert!(run.shows(cx, "모드 9개"));
    run.make(cx);
    let second = run.backend.pack_requests().pop().unwrap();
    assert_eq!(
        second.source,
        Source::Looked {
            file,
            sha512: Sha512([2; 64]),
        }
    );
}

#[gpui_kit::test]
fn the_pack_is_one_row_and_its_mods_have_no_update_of_their_own(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());

    assert!(run.shows(cx, "1.8.4 → 1.8.5, 모드 36개"));
    assert!(run.shows(cx, "따로 넣은 모드"));
    assert!(run.has(cx, "Lithium 켜기"));
    assert!(!run.has(cx, "Fabric API 켜기"), "inside the pack");
    assert!(!run.has(cx, "모두 업데이트"));
    // The side menu counts the pack's newer version.
    assert!(run.description(cx, "콘텐츠").contains("새 항목 1개"));
    assert!(run.has(cx, "Cobblemon 업데이트"));

    run.click(cx, "모드팩에 든 모드");
    assert!(run.has(cx, "Fabric API 켜기"));
    assert!(!run.has(cx, "Fabric API 업데이트"));
    run.click(cx, "Fabric API 켜기");
    let calls = run.backend.calls();
    assert!(
        calls.contains(&Call::ChangeContent(
            COBBLE.into(),
            vec!["off Fabric API".into()]
        )),
        "{calls:?}"
    );
    run.click(cx, "Fabric API 메뉴");
    assert!(run.has(cx, "빼기"));
    assert!(!run.has(cx, "버전 고르기"));
    run.press(cx, "escape");

    // The menu of the pack itself.
    run.click(cx, "모드팩 메뉴");
    assert!(run.has(cx, "버전 고르기"));
    assert!(run.has(cx, "웹 페이지 보기"));
    assert!(
        !run.has(cx, "1.8.3으로 되돌리기"),
        "nothing to take back yet"
    );
}

#[gpui_kit::test]
fn an_update_asks_and_names_the_settings_that_were_replaced(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_update(Ok(PackChanged {
        settings_kept: vec![
            "config/cobblemon/main.json".to_string(),
            "config/waystones-common.toml".to_string(),
        ],
        mods_kept: vec!["mods/waystones-mine.jar".to_string()],
        mods_off: vec!["mods/old-helper.jar".to_string()],
    }));
    let run = contents(cx, backend);

    run.click(cx, "Cobblemon 업데이트");
    assert!(run.shows(cx, "Cobblemon 1.8.5로 업데이트할까요?"));
    assert!(run.shows(cx, "서버 전체를 먼저 백업합니다."));
    // The server is on: the button says that it is stopped.
    run.answer(cx, "취소");
    assert!(run.backend.pack_updates().is_empty());
    run.click(cx, "Cobblemon 업데이트");
    run.answer(cx, "끄고 업데이트");
    assert_eq!(
        run.backend.pack_updates(),
        [(COBBLE.to_string(), "1.8.5".to_string(), true)]
    );

    assert!(run.shows(cx, "업데이트했습니다"));
    assert!(run.shows(cx, "고친 설정 파일 2개가 새것으로 바뀌었습니다"));
    assert!(run.shows(cx, "waystones-mine.jar"));
    assert!(run.shows(cx, "old-helper.jar"));
    assert!(run.shows(cx, "1.8.5, 모드 36개"));

    run.click(cx, "바뀐 설정 파일 보기");
    assert!(run.shows(cx, "새것으로 바뀐 설정 파일"));
    run.click(cx, "config/cobblemon/main.json 내 파일 보기");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Files);
    run.click(cx, "파일 내용");
    run.press(cx, "ctrl-a");
    run.press(cx, "ctrl-c");
    let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert!(copied.unwrap_or_default().contains("내가 고친 값"));
    // Nothing can be typed over it.
    run.press(cx, "x");
    run.press(cx, "ctrl-c");
    let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert!(copied.unwrap_or_default().contains("내가 고친 값"));
    assert!(run.has(cx, "파일 닫기"));
    assert!(!run.has(cx, "저장"), "it is read only");
}

#[gpui_kit::test]
fn the_way_back_says_what_is_lost(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.click(cx, "Cobblemon 업데이트");
    run.answer(cx, "끄고 업데이트");

    run.click(cx, "모드팩 메뉴");
    run.click(cx, "1.8.4로 되돌리기");
    assert!(run.shows(cx, "1.8.4로 되돌릴까요?"));
    // What is lost has a line of its own, which is written as a warning.
    assert!(run.has(cx, "업데이트한 뒤 플레이한 내용이 사라집니다."));
    assert!(run.has(cx, "지금 상태는 먼저 백업합니다."));
    run.answer(cx, "취소");
    assert!(run.backend.pack_undos().is_empty());

    run.click(cx, "모드팩 메뉴");
    run.click(cx, "1.8.4로 되돌리기");
    // The update left the server off.
    run.answer(cx, "되돌리기");
    assert_eq!(run.backend.pack_undos(), [(COBBLE.to_string(), false)]);
    assert!(run.shows(cx, "1.8.4 → 1.8.5, 모드 36개"));
}

#[gpui_kit::test]
fn the_pages_can_be_used_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());

    run.tab_to(cx, "Forge 빼고 보기");
    run.press(cx, "enter");
    assert_eq!(
        run.backend.pack_searches().pop().unwrap().without,
        ["forge"]
    );
    run.press(cx, "enter");
    run.tab_to(cx, "모드팩 이름으로 찾기");
    run.tab_to(cx, "찾은 것");
    run.press(cx, "down");
    run.press(cx, "enter");
    assert!(run.shows(cx, "NeoForge 1.21.1, 모드 148개"));
    run.tab_to(cx, "서버 만들기");
    run.press(cx, "enter");
    assert!(run.shows(cx, "Minecraft EULA에 동의하시겠어요?"));
    run.press(cx, "escape");

    let run = {
        run.select(cx, COBBLE);
        run.click(cx, "콘텐츠");
        run
    };
    run.tab_to(cx, "모드팩에 든 모드");
    run.press(cx, "enter");
    run.tab_to(cx, "모드팩에 든 모드 목록");
    run.press(cx, "down");
    run.press(cx, "space");
    let off = Call::ChangeContent(COBBLE.into(), vec!["off Architectury".into()]);
    assert!(
        run.backend.calls().contains(&off),
        "{:?}",
        run.backend.calls()
    );
}

#[gpui_kit::test]
fn forge_has_a_quiet_way_to_support_it(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::pack_mockup());
    run.step(cx, |window, cx| window.click("add-server", cx));
    assert!(!run.has(cx, "Forge 후원하기"));
    run.click(cx, "Forge");
    assert!(run.has(cx, "Forge 후원하기"));
    run.click(cx, "Forge 후원하기");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://www.patreon.com/LexManos/")
    );
}

#[gpui_kit::test]
fn changing_the_core_of_a_pack_server_says_that_the_pack_may_not_fit(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::pack_mockup());
    run.select(cx, COBBLE);
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run.click(cx, "서버의 코어 바꾸기");
    assert!(run.shows(cx, "모드팩과 맞지 않을 수 있습니다."));
    assert!(!run.has(cx, "Forge 후원하기"));
    run.click(cx, "Forge");
    assert!(run.has(cx, "Forge 후원하기"));
}

#[gpui_kit::test]
fn a_server_that_is_not_of_a_pack_is_as_it_was(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::pack_mockup());
    run.select(cx, "lab");
    run.click(cx, "콘텐츠");
    assert!(!run.has(cx, "모드팩 메뉴"));
    assert!(!run.shows(cx, "따로 넣은 모드"));
}

#[gpui_kit::test]
fn a_change_of_the_server_while_it_is_updated_keeps_what_the_update_brought(
    cx: &mut TestAppContext,
) {
    let backend = DemoBackend::pack_mockup();
    backend.hold_pack_updates();
    let run = contents(cx, backend);
    run.click(cx, "Cobblemon 업데이트");
    run.answer(cx, "끄고 업데이트");
    // The user looks at another server while it goes on.
    run.select(cx, "lab");
    run.backend.release_pack_updates();
    cx.run_until_parked();
    assert!(!run.shows(cx, "고친 설정 파일"));
    run.select(cx, COBBLE);
    run.click(cx, "콘텐츠");
    assert!(run.shows(cx, "고친 설정 파일 1개가 새것으로 바뀌었습니다"));
}

#[gpui_kit::test]
fn a_server_that_is_off_is_not_stopped_for_an_update(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_state(COBBLE, RunState::Stopped);
    let run = contents(cx, backend);
    run.click(cx, "Cobblemon 업데이트");
    run.answer(cx, "업데이트");
    assert_eq!(
        run.backend.pack_updates(),
        [(COBBLE.to_string(), "1.8.5".to_string(), false)]
    );
}

#[gpui_kit::test]
fn a_change_of_the_pack_stops_only_the_run_that_was_shown(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    let starts_again = |cx: &mut TestAppContext| {
        run.backend.set_state(COBBLE, RunState::Stopped);
        cx.run_until_parked();
        run.backend.set_state(COBBLE, running());
        cx.run_until_parked();
    };
    run.backend.hold_pack_updates();
    run.click(cx, "Cobblemon 업데이트");
    run.answer(cx, "끄고 업데이트");
    starts_again(cx);
    run.backend.release_pack_updates();
    cx.run_until_parked();
    let question = "Cobblemon 1.8.5로 업데이트할까요?";
    assert!(run.shows(cx, question), "{:?}", run.names(cx));
    run.answer(cx, "끄고 업데이트");
    assert!(!run.shows(cx, question));

    // The way back, of a server whose new run nobody has told of yet.
    run.backend.set_state(COBBLE, running());
    cx.run_until_parked();
    run.click(cx, "모드팩 메뉴");
    run.click(cx, "1.8.4로 되돌리기");
    run.backend.begin_run(COBBLE);
    run.answer(cx, "끄고 되돌리기");
    assert!(run.shows(cx, "1.8.4로 되돌릴까요?"), "{:?}", run.names(cx));
    assert!(!run.shows(cx, "되돌리지 못했습니다"));
    run.backend.set_state(COBBLE, running());
    cx.run_until_parked();
    run.answer(cx, "끄고 되돌리기");
    assert!(!run.shows(cx, "1.8.4로 되돌릴까요?"));
    let leaves = run.backend.leaves_to_stop();
    let runs = leaves.iter().map(|leave| match leave {
        MayStop::Run(run) => *run,
        other => panic!("{other:?}"),
    });
    let runs: Vec<u64> = runs.collect();
    assert_eq!(runs.len(), 4);
    assert!(runs.windows(2).all(|two| two[0] < two[1]), "{runs:?}");
}

#[gpui_kit::test]
fn another_version_of_the_pack_is_chosen_in_its_window(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.click(cx, "모드팩 메뉴");
    run.click(cx, "버전 고르기");
    assert!(run.shows(cx, "Cobblemon 버전"));
    assert!(run.disabled(cx, "바꾸기"));
    run.click(cx, "1.8.3");
    run.answer(cx, "바꾸기");
    assert!(run.shows(cx, "Cobblemon 1.8.3으로 업데이트할까요?"));
    run.answer(cx, "끄고 업데이트");
    assert_eq!(
        run.backend.pack_updates(),
        [(COBBLE.to_string(), "1.8.3".to_string(), true)]
    );
}

#[gpui_kit::test]
fn what_updates_set_aside_stays_until_the_user_removes_it(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.click(cx, "Cobblemon 업데이트");
    run.answer(cx, "끄고 업데이트");
    run.click(cx, "바뀐 설정 파일 보기");
    run.answer(cx, "확인");
    assert!(!run.shows(cx, "고친 설정 파일"), "it was looked at");

    run.click(cx, "모드팩 메뉴");
    run.click(cx, "보관한 내 파일");
    assert!(run.shows(cx, "config/cobblemon/main.json"));
    assert!(
        run.backend
            .calls()
            .iter()
            .all(|call| !matches!(call, Call::ForgetKept(_)))
    );
    run.answer(cx, "휴지통으로 보내기");
    run.answer(cx, "휴지통으로 보내기");
    assert!(forgot(&run.backend), "{:?}", run.backend.calls());
    run.click(cx, "모드팩 메뉴");
    assert!(!run.has(cx, "보관한 내 파일"));
}

#[gpui_kit::test]
fn a_pack_from_a_file_offers_no_menu_with_nothing_in_it(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_from_file(COBBLE);
    let run = contents(cx, backend);

    assert!(run.shows(cx, "1.8.4, 모드 36개"));
    assert!(run.has(cx, "모드팩에 든 모드"));
    assert!(!run.has(cx, "Cobblemon 업데이트"));
    assert!(!run.has(cx, "모드팩 메뉴"));
}

#[gpui_kit::test]
fn a_file_the_pack_brought_already_is_asked_about_by_its_name(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_warned(COBBLE);
    let brought = ItemId::stand_in("mods/fabric-api-0.140.2.jar");
    backend.set_looked(
        "api.jar",
        Looked {
            from: PathBuf::new(),
            name: "api.jar".to_string(),
            title: "api.jar".to_string(),
            version: None,
            kinds: vec![Kind::Mod],
            known: None,
            has: Some(brought),
            fits: true,
            page: None,
            curseforge: false,
            sha512: None,
            has_sha512: None,
            facts: Default::default(),
            coming: None,
        },
    );
    let run = contents(cx, backend);

    let paths = ExternalPaths([PathBuf::from("D:\\packs\\api.jar")].into_iter().collect());
    // Each is its own message of Windows, with frames in between.
    let position = run.step(cx, |window, cx| {
        let position = window.find_by_label("모드 목록").bounds().center();
        let entered = FileDropEvent::Entered { position, paths };
        window.dispatch_event(entered.to_platform_input(), cx);
        position
    });
    run.step(cx, |window, cx| {
        let submit = FileDropEvent::Submit { position };
        window.dispatch_event(submit.to_platform_input(), cx);
    });
    assert!(run.shows(cx, "Fabric API를 바꿀까요?"));
}

#[gpui_kit::test]
fn a_server_pack_that_brings_plugins_too_is_offered_the_loader_of_its_mods(
    cx: &mut TestAppContext,
) {
    let run = finding(cx, DemoBackend::pack_mockup());
    let mut both = pack("Both", ServerKind::NeoForge, "1.21.1", 2, 10 << 20);
    both.inside.push(Inside {
        at: "plugins/two.jar".to_string(),
        entry: 1,
        size: 10,
    });
    run.backend.set_pack_read(Ok(Read::AskKind(both)));
    run.pick_file(cx, "D:\\packs\\Both-Server.zip");
    // Only Arclight loads both, and its loader is that of the mods.
    assert!(!run.has(cx, "NeoForge"));
    run.click(cx, "Arclight");
    run.click(cx, "서버 만들기");
    run.answer(cx, "동의하고 만들기");
    let request = run.backend.pack_requests().pop().unwrap();
    assert_eq!(
        request.kind,
        Some((ServerKind::Arclight, "1.21.1".to_string()))
    );
    assert_eq!(request.loader, Some(ArclightLoader::NeoForge));
}

#[gpui_kit::test]
fn kept_files_go_to_the_bin_only_after_a_question_that_counts_them(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_kept(
        COBBLE,
        &["1.8.3/config/old.toml", "1.8.3/mods/mine.jar.disabled"],
    );
    let run = contents(cx, backend);

    run.open_kept(cx);
    assert!(run.has(cx, "1.8.3 · config/old.toml 내 파일 보기"));
    assert!(run.shows(cx, "mine.jar.disabled"));
    assert!(
        !run.has(cx, "1.8.3 · mods/mine.jar.disabled 내 파일 보기"),
        "a mod is not a text to read"
    );
    assert!(!run.shows(cx, "새것으로 바뀐 설정 파일"), "not all are");
    // 확인 is where the mockup has it, and what deletes stands apart.
    let (ok, bin) = run.step(cx, |window, _| {
        let ok = window.find_by_label("확인").bounds();
        (ok, window.find_by_label("휴지통으로 보내기").bounds())
    });
    assert!(bin.right() < ok.left(), "{bin:?} {ok:?}");

    run.answer(cx, "휴지통으로 보내기");
    assert!(run.shows(cx, "보관한 내 파일 2개를 휴지통으로 보낼까요?"));
    assert!(!forgot(&run.backend));
    run.answer(cx, "취소");
    assert!(!forgot(&run.backend));

    run.open_kept(cx);
    run.answer(cx, "휴지통으로 보내기");
    run.answer(cx, "휴지통으로 보내기");
    assert!(forgot(&run.backend));
}

#[gpui_kit::test]
fn kept_files_that_are_others_by_then_are_asked_about_anew(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_kept(COBBLE, &["1.8.3/config/old.toml"]);
    let run = contents(cx, backend);
    run.open_kept(cx);
    run.answer(cx, "휴지통으로 보내기");
    assert!(run.shows(cx, "보관한 내 파일 1개를 휴지통으로 보낼까요?"));

    // Another came while the question was up.
    run.backend.set_pack_kept(
        COBBLE,
        &["1.8.3/config/old.toml", "1.8.3/config/other.toml"],
    );
    run.answer(cx, "휴지통으로 보내기");
    assert_eq!(run.backend.pack_kept(COBBLE).len(), 2, "none is gone");
    assert!(run.shows(cx, "보관한 내 파일 2개를 휴지통으로 보낼까요?"));
    run.answer(cx, "휴지통으로 보내기");
    assert_eq!(run.backend.pack_kept(COBBLE), Vec::<String>::new());
}

#[gpui_kit::test]
fn kept_files_stay_while_the_pack_is_updated(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_kept(COBBLE, &["1.8.3/config/old.toml"]);
    backend.hold_pack_updates();
    let run = contents(cx, backend);
    run.update(cx, "끄고 업데이트");

    run.open_kept(cx);
    run.answer(cx, "휴지통으로 보내기");
    run.answer(cx, "휴지통으로 보내기");
    assert!(!forgot(&run.backend));
}

#[gpui_kit::test]
fn the_menu_lists_every_kept_file_and_the_card_those_of_the_update(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_kept(
        COBBLE,
        &["1.8.3/config/old.toml", "1.8.3/config/other.toml"],
    );
    let run = contents(cx, backend);
    run.update(cx, "끄고 업데이트");
    // The pack that was left is said once, above its files.
    let said = |run: &Run, cx: &mut TestAppContext, text: &str| {
        let names = run.names(cx);
        names.iter().filter(|name| *name == text).count()
    };

    run.click(cx, "바뀐 설정 파일 보기");
    assert!(run.has(cx, "config/cobblemon/main.json 내 파일 보기"));
    assert!(!run.has(cx, "config/old.toml 내 파일 보기"));
    assert_eq!(said(&run, cx, "1.8.4"), 1);
    assert_eq!(said(&run, cx, "1.8.3"), 0);
    run.press(cx, "escape");

    // Among all of them each line says which update it is of.
    run.open_kept(cx);
    for line in [
        "1.8.4 · config/cobblemon/main.json",
        "1.8.3 · config/old.toml",
        "1.8.3 · config/other.toml",
    ] {
        assert_eq!(said(&run, cx, line), 1, "{line}");
        assert!(run.has(cx, &format!("{line} 내 파일 보기")));
    }
    assert_eq!(said(&run, cx, "1.8.3"), 0, "no heading is needed");
    run.answer(cx, "휴지통으로 보내기");
    assert!(run.shows(cx, "보관한 내 파일 3개를 휴지통으로 보낼까요?"));
    run.answer(cx, "취소");
    // The file that is opened is the one of that pack.
    run.open_kept(cx);
    run.click(cx, "1.8.3 · config/old.toml 내 파일 보기");
    let read = run.backend.calls();
    let is_it =
        |call: &Call| matches!(call, Call::ReadKept(_, name) if name == "1.8.3/config/old.toml");
    assert!(read.iter().any(is_it), "{read:?}");
}

#[gpui_kit::test]
fn a_long_list_of_kept_files_leaves_the_buttons_on_the_screen(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    let places = (0..60).map(|at| format!("1.8.3/config/{at:02}.toml"));
    let places: Vec<String> = places.collect();
    let places: Vec<&str> = places.iter().map(String::as_str).collect();
    backend.set_pack_kept(COBBLE, &places);
    let run = contents(cx, backend);
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(940.), px(600.)));
    cx.run_until_parked();

    run.open_kept(cx);
    let ok = run.step(cx, |window, _| window.find_by_label("확인").bounds());
    assert!(ok.bottom() <= px(600.), "{ok:?}");
}

#[gpui_kit::test]
fn a_second_press_leads_to_the_server_that_is_being_made(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    run.click(cx, "Cobblemon 고르기");
    run.make(cx);
    assert!(run.shows(cx, "서버를 만들고 있습니다"));
    run.to_form(cx);
    assert!(run.shows(cx, "Fabric 1.21.1, 모드 36개"), "still chosen");
    run.make(cx);
    assert_eq!(run.backend.pack_requests().len(), 1);
    assert!(run.shows(cx, "서버를 만들고 있습니다"));
}

#[gpui_kit::test]
fn what_was_chosen_comes_back_after_a_server_that_failed(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    run.click(cx, "Cobblemon 고르기");
    run.choose(cx, "모드팩 버전", "1.8.3");
    run.make(cx);
    let job = job_of(&run.backend);
    // Another pack is looked at while it goes on.
    run.to_form(cx);
    run.click(cx, "목록으로");
    run.click(cx, "Factory Days 고르기");
    run.backend.fail_job(job, Error::Offline);
    cx.run_until_parked();

    assert!(run.shows(cx, "만들지 못했습니다"));
    run.click(cx, "자세히 보기");
    run.click(cx, "고쳐서 다시 만들기");
    assert!(run.shows(cx, "Fabric 1.21.1, 모드 36개"));
    assert_eq!(run.value(cx, "이름"), "Cobblemon");
    run.make(cx);
    let asked = run.backend.pack_requests().pop().unwrap();
    let Source::Modrinth { version, .. } = &asked.source else {
        panic!("{:?}", asked.source);
    };
    assert_eq!(version.number, "1.8.3");
}

#[gpui_kit::test]
fn what_was_chosen_comes_back_after_a_server_that_was_called_off(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    run.click(cx, "Cobblemon 고르기");
    run.make(cx);
    let job = job_of(&run.backend);
    run.to_form(cx);
    run.click(cx, "목록으로");
    run.backend
        .update_job(job, |job| job.state = JobState::Cancelled);
    cx.run_until_parked();

    cx.update(|cx| run.model.update(cx, |model, cx| model.watch_job(job, cx)));
    cx.run_until_parked();
    run.click(cx, "고쳐서 다시 만들기");
    assert!(run.shows(cx, "Fabric 1.21.1, 모드 36개"));
}

#[gpui_kit::test]
fn a_server_that_came_to_be_clears_only_the_form_it_was_made_of(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    run.click(cx, "Cobblemon 고르기");
    run.make(cx);
    let job = job_of(&run.backend);
    run.to_form(cx);
    run.click(cx, "목록으로");
    run.click(cx, "Factory Days 고르기");
    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
    run.to_form(cx);
    assert!(run.shows(cx, "Forge 1.20.1, 모드 203개"), "it is another");

    run.make(cx);
    run.backend.finish_job(job_of(&run.backend), Vec::new());
    cx.run_until_parked();
    run.to_form(cx);
    assert!(run.has(cx, "Cobblemon 고르기"), "the list again");
}

#[gpui_kit::test]
fn a_server_that_is_tried_again_still_clears_its_form(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    run.click(cx, "Cobblemon 고르기");
    run.make(cx);
    run.backend.fail_job(job_of(&run.backend), Error::Offline);
    cx.run_until_parked();
    run.click(cx, "다시 시도");
    run.backend.finish_job(job_of(&run.backend), Vec::new());
    cx.run_until_parked();
    run.to_form(cx);
    assert!(run.has(cx, "Cobblemon 고르기"), "the list again");
}

#[gpui_kit::test]
fn a_pack_is_asked_about_at_most_every_five_minutes(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    assert_eq!(run.backend.pack_newer_asks(), [COBBLE]);
    let again = |run: &Run, cx: &mut TestAppContext| {
        run.select(cx, "lab");
        run.select(cx, COBBLE);
        run.click(cx, "콘텐츠");
    };
    again(&run, cx);
    run.wait(cx, Duration::from_secs(4 * 60));
    again(&run, cx);
    assert_eq!(run.backend.pack_newer_asks(), [COBBLE]);
    run.wait(cx, Duration::from_secs(61));
    again(&run, cx);
    assert_eq!(run.backend.pack_newer_asks(), [COBBLE, COBBLE]);
}

#[gpui_kit::test]
fn packs_are_asked_about_one_after_the_other(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_server("lab");
    backend.hold_pack_newer();
    let run = contents(cx, backend);
    run.select(cx, "lab");
    run.click(cx, "콘텐츠");
    assert_eq!(run.backend.pack_newer_asks().len(), 1);
    run.backend.release_pack_newer();
    cx.run_until_parked();
    let asked = run.backend.pack_newer_asks();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_ne!(asked[0], asked[1]);
}

#[gpui_kit::test]
fn no_pack_is_asked_about_while_a_server_starts(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    let since = SystemTime::now();
    backend.set_state("lab", RunState::Starting { since });
    let run = contents(cx, backend);
    assert!(run.backend.pack_newer_asks().is_empty());
    run.backend.set_state("lab", running());
    run.wait(cx, Duration::from_secs(2));
    assert_eq!(run.backend.pack_newer_asks(), [COBBLE]);
}

#[gpui_kit::test]
fn an_update_and_the_way_back_ask_about_the_pack_at_once(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.update(cx, "끄고 업데이트");
    assert_eq!(run.backend.pack_newer_asks().len(), 2);
    run.click(cx, "모드팩 메뉴");
    run.click(cx, "1.8.4로 되돌리기");
    run.answer(cx, "되돌리기");
    assert_eq!(run.backend.pack_newer_asks().len(), 3);
    // What is kept is another matter.
    run.open_kept(cx);
    run.answer(cx, "휴지통으로 보내기");
    run.answer(cx, "휴지통으로 보내기");
    assert_eq!(run.backend.pack_newer_asks().len(), 3);
}

#[gpui_kit::test]
fn the_server_is_read_again_after_an_update_and_after_the_way_back(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_update_game("1.21.4");
    let run = contents(cx, backend);
    run.update(cx, "끄고 업데이트");
    assert_eq!(run.game(cx, COBBLE), "1.21.4");

    run.backend.set_pack_update_game("1.21.1");
    run.click(cx, "모드팩 메뉴");
    run.click(cx, "1.8.4로 되돌리기");
    run.answer(cx, "되돌리기");
    assert_eq!(run.game(cx, COBBLE), "1.21.1");
}

#[gpui_kit::test]
fn a_way_back_that_fails_is_said_in_one_window(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.update(cx, "끄고 업데이트");
    run.backend.set_pack_undo_error(Error::Offline);
    run.click(cx, "모드팩 메뉴");
    run.click(cx, "1.8.4로 되돌리기");
    run.answer(cx, "되돌리기");

    run.answer(cx, "닫기");
    // The window of the app has a button of the same name.
    let another = run.step(cx, |window, _| {
        let found = window.find_all_by_label("닫기");
        found
            .into_iter()
            .any(|found| format!("{:?}", found.path()).contains("dialog-"))
    });
    assert!(!another, "it was said once");
}

#[gpui_kit::test]
fn a_way_back_the_core_refuses_for_what_waits_asks_in_one_window(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.update(cx, "끄고 업데이트");
    run.backend
        .set_pack_undo_error(Error::ContentWaits(COBBLE.to_string()));
    run.click(cx, "모드팩 메뉴");
    run.click(cx, "1.8.4로 되돌리기");
    run.answer(cx, "되돌리기");

    assert!(run.shows(cx, "다음에 켤 때 바뀔 콘텐츠가 있습니다."));
    run.answer(cx, "버리고 되돌리기");
    assert_eq!(run.backend.pack_undos().len(), 2);
    assert!(!run.shows(cx, "되살리지 못했습니다"));
}

#[gpui_kit::test]
fn nothing_is_begun_while_the_app_ends(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.click(cx, "Cobblemon 업데이트");
    cx.update(|cx| run.model.update(cx, |model, cx| model.session_ending(cx)));
    cx.run_until_parked();
    run.answer(cx, "끄고 업데이트");
    assert!(run.backend.pack_updates().is_empty());
}

#[gpui_kit::test]
fn what_waits_is_dropped_before_an_update_only_if_the_user_says_so(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_concerns(Ok(vec![mcsm_core::core_change::Concern::OlderVersion]));
    let run = contents(cx, backend);
    run.click(cx, "Lithium 켜기");
    let question = "다음에 켤 때 바뀔 콘텐츠 1개가 있습니다.";

    // Before the pack is looked at, which the core refuses while it waits.
    run.click(cx, "Cobblemon 업데이트");
    assert!(run.shows(cx, question));
    assert_eq!(run.backend.pack_asks().0, 0);
    run.answer(cx, "취소");
    assert!(run.backend.pack_updates().is_empty());
    assert!(!dropped(&run.backend));

    run.click(cx, "Cobblemon 업데이트");
    run.answer(cx, "버리고 업데이트");
    // Only then the look, and what is to be said of that version: nothing
    // was agreed to yet, so nothing is given up.
    assert!(!dropped(&run.backend));
    assert!(run.backend.pack_updates().is_empty());
    assert!(run.shows(cx, "Cobblemon 1.8.5로 업데이트할까요?"));
    assert!(run.shows(cx, "지금보다 낮은 버전이라 월드가 열리지 않을 수 있습니다."));
    assert!(!run.shows(cx, "다음에 켤 때 바뀔 콘텐츠가 있습니다."));
    run.answer(cx, "끄고 업데이트");
    assert_eq!(run.backend.pack_updates().len(), 1);
    assert_eq!(
        run.backend.pack_agreed(),
        [vec![mcsm_core::core_change::Concern::OlderVersion]]
    );
    assert!(dropped(&run.backend));
}

#[gpui_kit::test]
fn what_waits_stays_until_nothing_is_in_the_way_of_the_change(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.click(cx, "Lithium 켜기");
    run.click(cx, "Cobblemon 업데이트");
    run.answer(cx, "버리고 업데이트");
    // It was started again, which nobody has told of yet.
    run.backend.begin_run(COBBLE);
    run.answer(cx, "끄고 업데이트");
    let question = "Cobblemon 1.8.5로 업데이트할까요?";
    assert!(run.shows(cx, question), "{:?}", run.names(cx));
    assert!(!dropped(&run.backend));
    // Asked about that run, what was said of the changes still holds.
    run.backend.set_state(COBBLE, running());
    cx.run_until_parked();
    run.answer(cx, "끄고 업데이트");
    assert!(dropped(&run.backend));
    assert!(run.shows(cx, "업데이트했습니다"));
}

#[gpui_kit::test]
fn what_waits_stays_until_nothing_is_in_the_way_of_the_way_back(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.update(cx, "끄고 업데이트");
    run.backend.set_state(COBBLE, running());
    cx.run_until_parked();
    run.click(cx, "Lithium 켜기");
    run.click(cx, "모드팩 메뉴");
    run.click(cx, "1.8.4로 되돌리기");
    run.answer(cx, "끄고 되돌리기");
    run.backend.begin_run(COBBLE);
    run.answer(cx, "버리고 되돌리기");
    assert!(run.shows(cx, "1.8.4로 되돌릴까요?"), "{:?}", run.names(cx));
    assert!(!dropped(&run.backend));
    run.backend.set_state(COBBLE, running());
    cx.run_until_parked();
    run.answer(cx, "끄고 되돌리기");
    assert!(dropped(&run.backend));
    assert!(!run.shows(cx, "1.8.4로 되돌릴까요?"));
}

#[gpui_kit::test]
fn a_refused_change_of_the_pack_is_not_asked_about_over_another_server(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_server("lab");
    let run = contents(cx, backend);
    run.click(cx, "Cobblemon 업데이트");
    run.backend.hold_pack_updates();
    run.backend.begin_run(COBBLE);
    run.answer(cx, "끄고 업데이트");
    // The user turns to another server as the refusal comes.
    let _turns = cx.update(|cx| {
        cx.observe(&run.model, |model, cx| {
            model.update(cx, |model, cx| {
                if model.selected().is_some_and(|item| item.id == COBBLE) {
                    model.select("lab", cx);
                }
            });
        })
    });
    run.backend.release_pack_updates();
    cx.run_until_parked();
    assert!(!run.shows(cx, "Cobblemon 1.8.5로 업데이트할까요?"));
    assert!(
        run.shows(cx, "업데이트하지 못했습니다"),
        "{:?}",
        run.names(cx)
    );
}

/// The user turns away as the core says that something else waits: that is not
/// asked about over what they are at by then.
#[gpui_kit::test]
fn what_waits_by_then_is_not_asked_about_over_another_server(cx: &mut TestAppContext) {
    let waits = |cx: &mut TestAppContext| {
        let backend = DemoBackend::pack_mockup();
        backend.set_pack_server("lab");
        backend.set_pack_update(Err(Error::ContentWaits(COBBLE.to_string())));
        let run = contents(cx, backend);
        run.click(cx, "Cobblemon 업데이트");
        run.backend.hold_pack_updates();
        run.answer(cx, "끄고 업데이트");
        run
    };
    let run = waits(cx);
    cx.update(|cx| run.model.update(cx, |model, cx| model.select("lab", cx)));
    cx.run_until_parked();
    run.backend.release_pack_updates();
    cx.run_until_parked();
    // The reason it is told with has the words of the question.
    assert!(!run.has(cx, "버리고 업데이트"), "{:?}", run.names(cx));
    let told = common::told(&run.model, cx);
    assert!(
        matches!(&told[..], [told] if told.ends_with("업데이트하지 못했습니다")),
        "{told:?}"
    );

    // Nor with no window.
    let run = waits(cx);
    common::to_the_tray(&run.model, cx);
    run.backend.release_pack_updates();
    cx.run_until_parked();
    assert_eq!(common::told(&run.model, cx).len(), 1);

    // It is where the yes was given.
    let run = waits(cx);
    run.backend.release_pack_updates();
    cx.run_until_parked();
    assert!(run.shows(cx, "다음에 켤 때 바뀔 콘텐츠가 있습니다."));
}

#[gpui_kit::test]
fn what_waits_by_the_look_at_the_pack_is_asked_about_at_once(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.backend
        .set_pack_concerns(Err(Error::ContentWaits(COBBLE.to_string())));
    run.backend.hold_pack_asks();
    run.click(cx, "Cobblemon 업데이트");
    assert!(run.shows(cx, "Cobblemon 1.8.5로 업데이트할까요?"));
    // Another change is made while the pack is looked at.
    let other = ItemId::stand_in("mods/겨울도우미.jar");
    let backend = run.backend.clone();
    gpui_kit::block_on(backend.change_content(COBBLE, vec![Edit::Off(other)])).unwrap();
    run.backend.release_pack_asks();
    cx.run_until_parked();
    assert!(!run.shows(cx, "Cobblemon 1.8.5로 업데이트할까요?"));
    assert!(run.shows(cx, "다음에 켤 때 바뀔 콘텐츠 1개가 있습니다."));
    run.answer(cx, "버리고 업데이트");
    run.answer(cx, "끄고 업데이트");
    assert!(dropped(&run.backend));
}

/// The question is closed, or its page left, at each turn of the app between the
/// end of the look and when somebody hears of it.
#[gpui_kit::test]
fn what_a_look_found_is_not_asked_about_once_its_question_is_gone(cx: &mut TestAppContext) {
    let (question, waits) = (
        "Cobblemon 1.8.5로 업데이트할까요?",
        "다음에 켤 때 바뀔 콘텐츠 1개가 있습니다.",
    );
    for leaves in [false, true] {
        let mut turns = 0;
        loop {
            let run = contents(cx, DemoBackend::pack_mockup());
            run.backend
                .set_pack_concerns(Err(Error::ContentWaits(COBBLE.to_string())));
            run.backend.hold_pack_asks();
            run.click(cx, "Cobblemon 업데이트");
            let other = ItemId::stand_in("mods/겨울도우미.jar");
            let backend = run.backend.clone();
            gpui_kit::block_on(backend.change_content(COBBLE, vec![Edit::Off(other)])).unwrap();
            cx.run_until_parked();
            run.backend.release_pack_asks();
            for _ in 0..turns {
                cx.executor().tick();
            }
            let window = run.open(cx);
            let is_there = cx
                .update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    let is_there = window.try_find_by_label(question).is_some();
                    if is_there && !leaves {
                        window.press("escape", cx);
                    }
                    is_there
                })
                .unwrap();
            if !is_there {
                break;
            }
            if leaves {
                cx.update(|cx| {
                    run.model
                        .update(cx, |model, cx| model.open(Page::Overview, cx))
                });
            }
            cx.run_until_parked();
            assert!(!run.shows(cx, waits), "{leaves}, after {turns}");
            assert!(!run.shows(cx, question), "{leaves}, after {turns}");
            turns += 1;
            assert!(turns < 200, "it is never answered");
        }
        assert!(turns > 1, "{leaves}");
    }
}

#[gpui_kit::test]
fn changes_that_are_others_by_then_are_not_dropped_unasked(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.click(cx, "Lithium 켜기");
    run.click(cx, "Cobblemon 업데이트");
    assert!(run.shows(cx, "다음에 켤 때 바뀔 콘텐츠 1개가 있습니다."));

    // Another change is made while the question is up.
    let other = ItemId::stand_in("mods/겨울도우미.jar");
    let backend = run.backend.clone();
    gpui_kit::block_on(backend.change_content(COBBLE, vec![Edit::Off(other)])).unwrap();
    cx.run_until_parked();
    run.answer(cx, "버리고 업데이트");
    assert!(!dropped(&run.backend));
    assert!(run.shows(cx, "다음에 켤 때 바뀔 콘텐츠 2개가 있습니다."));
    run.answer(cx, "버리고 업데이트");
    assert!(run.shows(cx, "Cobblemon 1.8.5로 업데이트할까요?"));
    run.answer(cx, "끄고 업데이트");
    assert!(dropped(&run.backend));
}

#[gpui_kit::test]
fn what_waits_is_asked_about_before_the_way_back_too(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.update(cx, "끄고 업데이트");
    run.backend.set_state(COBBLE, running());
    cx.run_until_parked();
    run.click(cx, "Lithium 켜기");

    run.click(cx, "모드팩 메뉴");
    run.click(cx, "1.8.4로 되돌리기");
    run.answer(cx, "끄고 되돌리기");
    assert!(run.shows(cx, "다음에 켤 때 바뀔 콘텐츠 1개가 있습니다."));
    assert!(run.backend.pack_undos().is_empty());
    run.answer(cx, "버리고 되돌리기");
    assert!(dropped(&run.backend));
    assert_eq!(run.backend.pack_undos(), [(COBBLE.to_string(), true)]);
}

#[gpui_kit::test]
fn an_update_the_core_refuses_for_what_waits_offers_to_drop_it(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_state(COBBLE, RunState::Stopped);
    backend.set_pack_update(Err(Error::ContentWaits(COBBLE.to_string())));
    let run = contents(cx, backend);

    run.update(cx, "업데이트");
    assert!(run.shows(cx, "다음에 켤 때 바뀔 콘텐츠가 있습니다."));
    run.answer(cx, "버리고 업데이트");
    assert_eq!(run.backend.pack_updates().len(), 2);
    assert!(run.shows(cx, "업데이트했습니다"));
}

#[test]
fn where_nothing_offers_to_drop_what_waits_the_server_is_to_be_started() {
    let said = explain(&Error::ContentWaits(COBBLE.to_string()));
    assert_eq!(said.fix, "서버를 한 번 켠 뒤 다시 하세요.");
}

#[gpui_kit::test]
fn a_server_that_runs_outside_the_app_is_not_updated(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    let left = RunState::Left {
        since: SystemTime::now(),
    };
    run.backend.set_state(COBBLE, left.clone());
    cx.run_until_parked();
    assert!(run.disabled(cx, "Cobblemon 업데이트"));
    run.click(cx, "모드팩 메뉴");
    assert!(run.disabled(cx, "버전 고르기"));
    run.press(cx, "escape");

    run.backend.set_state(COBBLE, RunState::Stopped);
    cx.run_until_parked();
    run.update(cx, "업데이트");
    run.backend.set_state(COBBLE, left);
    cx.run_until_parked();
    run.click(cx, "모드팩 메뉴");
    assert!(run.disabled(cx, "1.8.4로 되돌리기"));
}

#[gpui_kit::test]
fn a_server_is_not_updated_while_it_is_not_known_whether_it_is_on(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_state(COBBLE, RunState::Unknown);
    let run = contents(cx, backend);
    assert!(run.disabled(cx, "Cobblemon 업데이트"));
}

#[gpui_kit::test]
fn a_pack_whose_file_could_not_be_read_offers_its_other_versions(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_read(Err(Error::Offline));
    let run = finding(cx, backend);
    run.click(cx, "Cobblemon 고르기");
    assert!(!run.has(cx, "서버 만들기"));
    assert!(run.has(cx, "모드팩 버전"));
    run.choose(cx, "모드팩 버전", "1.8.3");
    assert!(run.has(cx, "서버 만들기"));
}

#[gpui_kit::test]
fn the_mods_of_the_pack_are_left_alone_while_it_is_updated(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.hold_pack_updates();
    let run = contents(cx, backend);
    run.click(cx, "모드팩에 든 모드");
    run.update(cx, "끄고 업데이트");

    run.click(cx, "Fabric API 메뉴");
    assert!(run.disabled(cx, "빼기"));
    run.press(cx, "escape");
    run.tab_to(cx, "모드팩에 든 모드 목록");
    run.press(cx, "down");
    run.press(cx, "space");
    let changed = run
        .backend
        .calls()
        .iter()
        .any(|call| matches!(call, Call::ChangeContent(..)));
    assert!(!changed, "{:?}", run.backend.calls());
}

#[gpui_kit::test]
fn the_row_that_opens_the_pack_names_what_is_in_it(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_server("oak");
    backend.set_in_pack("oak");
    let run = launch(cx, backend);
    run.select(cx, "oak");
    run.click(cx, "콘텐츠");
    assert!(run.has(cx, "모드팩에 든 플러그인"));
}

#[gpui_kit::test]
fn a_pack_server_is_not_said_to_have_no_mods_before_its_pack_is_read(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_in_pack(COBBLE);
    backend.hold_pack_about();
    let run = contents(cx, backend);
    assert!(!run.shows(cx, "모드가 없습니다"));
    run.backend.release_pack_about();
    cx.run_until_parked();
    assert!(run.has(cx, "모드팩에 든 모드"));
}

#[gpui_kit::test]
fn back_to_the_list_the_keyboard_is_at_the_search(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    run.click(cx, "Cobblemon 고르기");
    run.click(cx, "목록으로");
    assert!(run.focused(cx, "모드팩 이름으로 찾기"));
}

#[gpui_kit::test]
fn a_kept_file_that_is_read_after_the_page_was_left_opens_nothing(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.hold_kept_reads();
    let run = contents(cx, backend);
    run.update(cx, "끄고 업데이트");
    run.click(cx, "바뀐 설정 파일 보기");
    run.click(cx, "config/cobblemon/main.json 내 파일 보기");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Files);
    run.click(cx, "콘텐츠");
    run.backend.release_kept_reads();
    cx.run_until_parked();
    run.click(cx, "파일");
    assert!(!run.has(cx, "파일 닫기"));
}

#[gpui_kit::test]
fn a_file_picked_after_the_user_turned_elsewhere_is_left(cx: &mut TestAppContext) {
    let answer = |cx: &mut TestAppContext| {
        cx.simulate_path_prompt_response(|_: &PathPromptOptions| {
            Some(vec![PathBuf::from("D:\\packs\\late.mrpack")])
        });
        cx.run_until_parked();
    };
    let run = finding(cx, DemoBackend::pack_mockup());
    run.click(cx, "파일로 만들기");
    run.click(cx, "Factory Days 고르기");
    answer(cx);
    assert!(run.shows(cx, "Forge 1.20.1, 모드 203개"));
    run.click(cx, "목록으로");

    run.click(cx, "파일로 만들기");
    run.click(cx, "새로 만들기");
    answer(cx);
    run.click(cx, "모드팩");
    assert!(run.has(cx, "Cobblemon 고르기"), "nothing was chosen");
}

// Packs from CurseForge

const PACKS_PAGE: &str = "https://www.curseforge.com/minecraft/search?class=modpacks";
const SERVER_PACK: &str = "SkyVillage-Server-1.12.zip";
const WAITING: &str = "받은 파일을 기다리는 중";

/// A server pack that has come into the downloads folder.
fn server_pack() -> WebFile {
    WebFile {
        path: PathBuf::from(r"D:\받은 것").join(SERVER_PACK),
        name: SERVER_PACK.to_string(),
        size: 380 << 20,
        page: None,
    }
}

/// "모드팩" with CurseForge chosen and its page opened, after which the server
/// pack has come.
fn downloaded(cx: &mut TestAppContext) -> Run {
    let run = finding(cx, DemoBackend::pack_mockup());
    run.click(cx, "CurseForge");
    run.click(cx, "CurseForge 열기");
    run.backend.set_came(vec![server_pack()]);
    cx.run_until_parked();
    run
}

#[gpui_kit::test]
fn the_source_switch_is_at_the_end_of_the_head_and_stays_there(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    let place = |cx: &mut TestAppContext, name: &'static str| {
        run.step(cx, |window, _| window.find_by_label(name).bounds())
    };
    let before = ["Modrinth", "CurseForge"].map(|name| place(cx, name));
    // In the row of the ways of adding, after the way to a file.
    assert_eq!(before[1].center().y, place(cx, "새로 만들기").center().y);
    assert!(place(cx, "파일로 만들기").right() < before[0].left());
    for chosen in ["CurseForge", "Modrinth"] {
        run.click(cx, chosen);
        let now = ["Modrinth", "CurseForge"].map(|name| place(cx, name));
        assert_eq!(now, before, "{chosen}");
    }
}

#[gpui_kit::test]
fn curseforge_has_only_the_way_to_its_modpacks(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    assert!(run.has(cx, "모드팩 이름으로 찾기"));
    run.click(cx, "CurseForge");
    for gone in ["모드팩 이름으로 찾기", "정렬", "모험", "Fabric"] {
        assert!(!run.has(cx, gone), "{gone}");
    }
    // A file of the user's own is taken from either.
    assert!(run.has(cx, "파일로 만들기"));
    assert_eq!(run.backend.watching(), 0);

    run.click(cx, "CurseForge 열기");
    assert_eq!(cx.opened_url().as_deref(), Some(PACKS_PAGE));
    assert_eq!(run.backend.watching(), 1);
    assert!(run.shows(cx, WAITING));

    run.click(cx, "Modrinth");
    assert!(run.has(cx, "모드팩 이름으로 찾기"));
    assert!(!run.has(cx, "CurseForge 열기"));
    // What was waited for is waited for still.
    assert_eq!(run.backend.watching(), 1);
}

#[gpui_kit::test]
fn a_pack_that_came_is_chosen_the_way_a_file_of_ones_own_is(cx: &mut TestAppContext) {
    let run = downloaded(cx);
    assert!(run.shows(cx, "SkyVillage-Server-1.12.zip, 380 MB"));
    run.click(cx, "SkyVillage-Server-1.12.zip 고르기");
    assert!(run.has(cx, "목록으로"));
    // Another file may be asked for by the form: the same watching goes on.
    assert_eq!(run.backend.watching(), 1);
    assert_eq!(run.backend.watches_begun(), 1);
    run.make(cx);
    // It ends when the job starts.
    assert_eq!(run.backend.watching(), 0);
    let asked: Vec<Source> = run
        .backend
        .pack_requests()
        .into_iter()
        .map(|request| request.source)
        .collect();
    assert_eq!(asked, [Source::File(server_pack().path)]);
}

#[gpui_kit::test]
fn what_came_is_still_there_after_the_form_of_one_is_left(cx: &mut TestAppContext) {
    let run = downloaded(cx);
    run.click(cx, "SkyVillage-Server-1.12.zip 고르기");
    run.click(cx, "목록으로");
    assert!(run.has(cx, "SkyVillage-Server-1.12.zip 고르기"));
    assert!(!run.shows(cx, WAITING));
    assert_eq!(run.backend.watching(), 1);
}

/// The download of a pack that players take, which has no mods in it.
fn client_pack() -> WebFile {
    let name = "SkyVillage-1.12.zip";
    WebFile {
        path: PathBuf::from(r"D:\받은 것").join(name),
        name: name.to_string(),
        ..server_pack()
    }
}

#[gpui_kit::test]
fn the_server_pack_that_comes_while_the_form_is_open_is_on_the_list(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    run.backend.set_pack_read(Ok(Read::NoMods));
    run.click(cx, "CurseForge");
    run.click(cx, "CurseForge 열기");
    run.backend.set_came(vec![client_pack()]);
    cx.run_until_parked();
    run.click(cx, "SkyVillage-1.12.zip 고르기");
    assert!(run.shows(cx, "서버용 묶음(Server Pack)을 받아 주세요"));

    // Got from the page that is still open in the browser.
    run.backend.set_came(vec![server_pack(), client_pack()]);
    cx.run_until_parked();
    run.click(cx, "목록으로");
    assert!(run.has(cx, "SkyVillage-Server-1.12.zip 고르기"));
    assert_eq!(run.backend.watches_begun(), 1);
}

#[gpui_kit::test]
fn the_watching_behind_a_form_ends_with_its_half_hour_or_the_page(cx: &mut TestAppContext) {
    let run = downloaded(cx);
    run.click(cx, "SkyVillage-Server-1.12.zip 고르기");
    run.wait(cx, Duration::from_secs(29 * 60));
    assert_eq!(run.backend.watching(), 1);
    run.wait(cx, Duration::from_secs(60));
    assert_eq!(run.backend.watching(), 0);

    run.click(cx, "목록으로");
    run.click(cx, "CurseForge 열기");
    run.click(cx, "SkyVillage-Server-1.12.zip 고르기");
    assert_eq!(run.backend.watching(), 1);
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Content, cx));
    });
    cx.run_until_parked();
    assert_eq!(run.backend.watching(), 0);
}

#[gpui_kit::test]
fn a_pack_file_that_is_gone_takes_its_card_with_it(cx: &mut TestAppContext) {
    // Found gone when the list is shown again.
    let run = downloaded(cx);
    run.backend.set_came(vec![server_pack(), client_pack()]);
    cx.run_until_parked();
    run.click(cx, "SkyVillage-Server-1.12.zip 고르기");
    run.wait(cx, Duration::from_secs(30 * 60));
    run.backend.remove_download(SERVER_PACK);
    run.click(cx, "목록으로");
    assert!(!run.has(cx, "SkyVillage-Server-1.12.zip 고르기"));
    assert!(run.has(cx, "SkyVillage-1.12.zip 고르기"));

    // Or when it is asked for: nothing is chosen, and nothing is said of it.
    run.backend.remove_download("SkyVillage-1.12.zip");
    run.click(cx, "SkyVillage-1.12.zip 고르기");
    assert!(!run.has(cx, "SkyVillage-1.12.zip 고르기"));
    assert!(!run.has(cx, "목록으로"));
}

#[gpui_kit::test]
fn nothing_is_kept_of_what_came_once_the_modpack_page_is_left(cx: &mut TestAppContext) {
    // Another way of adding a server.
    let run = downloaded(cx);
    run.click(cx, "새로 만들기");
    assert_eq!(run.backend.watching(), 0);
    run.click(cx, "모드팩");
    assert!(run.has(cx, "CurseForge 열기"));
    assert!(!run.has(cx, "SkyVillage-Server-1.12.zip 고르기"));

    // Another page.
    run.backend.set_came(Vec::new());
    run.click(cx, "CurseForge 열기");
    run.backend.set_came(vec![server_pack()]);
    cx.run_until_parked();
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Content, cx));
    });
    cx.run_until_parked();
    assert_eq!(run.backend.watching(), 0);
    run.to_form(cx);
    assert!(run.has(cx, "CurseForge 열기"));
    assert!(!run.has(cx, "SkyVillage-Server-1.12.zip 고르기"));
}

#[gpui_kit::test]
fn a_pack_from_curseforge_is_chosen_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    run.tab_to(cx, "Modrinth");
    run.press(cx, "right");
    // The switch stays where it is, and the focus with it.
    assert!(run.focused(cx, "CurseForge"));
    run.tab_to(cx, "CurseForge 열기");
    run.press(cx, "enter");
    assert_eq!(cx.opened_url().as_deref(), Some(PACKS_PAGE));
    run.backend.set_came(vec![server_pack()]);
    cx.run_until_parked();
    run.tab_to(cx, "SkyVillage-Server-1.12.zip 고르기");
    run.press(cx, "enter");
    assert!(run.focused(cx, "목록으로"));
}

#[gpui_kit::test]
fn an_update_for_another_loader_is_asked_as_a_change_of_the_core_is(cx: &mut TestAppContext) {
    use mcsm_core::core_change::Concern;
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_concerns(Ok(vec![
        Concern::ContentStops,
        Concern::OlderVersion,
        Concern::JavaDoesNotFit,
    ]));
    let run = contents(cx, backend);

    run.click(cx, "Cobblemon 업데이트");
    assert!(run.shows(cx, "다른 모드 로더용입니다. 내 모드는 꺼집니다."));
    assert!(run.shows(cx, "지금보다 낮은 버전이라 월드가 열리지 않을 수 있습니다."));
    assert!(run.shows(cx, "고른 Java가 새 버전에 맞지 않습니다."));
    run.answer(cx, "끄고 업데이트");
    // What was said is what was agreed to.
    assert_eq!(
        run.backend.pack_agreed(),
        [vec![
            Concern::ContentStops,
            Concern::OlderVersion,
            Concern::JavaDoesNotFit
        ]]
    );
}

#[gpui_kit::test]
fn a_pack_that_is_not_what_was_chosen_is_not_updated_to(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_concerns(Err(Error::PackOfAnother));
    let run = contents(cx, backend);

    run.click(cx, "Cobblemon 업데이트");
    assert!(run.shows(cx, "고른 것과 다른 모드팩이거나 다른 모드 로더용입니다."));
    assert!(run.disabled(cx, "끄고 업데이트"));
    run.answer(cx, "끄고 업데이트");
    assert!(run.backend.pack_updates().is_empty());
}

#[gpui_kit::test]
fn nothing_is_agreed_to_before_the_pack_was_looked_at(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.hold_pack_asks();
    let run = contents(cx, backend);

    run.click(cx, "Cobblemon 업데이트");
    assert!(run.disabled(cx, "끄고 업데이트"));
    assert!(run.shows(cx, "모드팩 파일을 읽는 중"));
    run.backend.release_pack_asks();
    cx.run_until_parked();
    assert!(!run.disabled(cx, "끄고 업데이트"));
    assert!(!run.shows(cx, "모드팩 파일을 읽는 중"));
    // An answer that was waited for is none that was given up.
    run.answer(cx, "취소");
    assert_eq!(run.backend.pack_asks(), (1, 0));
}

#[gpui_kit::test]
fn closing_the_question_gives_the_look_at_the_pack_up(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.hold_pack_asks();
    let run = contents(cx, backend);

    run.click(cx, "Cobblemon 업데이트");
    assert_eq!(run.backend.pack_asks(), (1, 0));
    run.answer(cx, "취소");
    assert_eq!(run.backend.pack_asks(), (1, 1));
}

#[gpui_kit::test]
fn mods_that_stay_on_are_not_said_to_go_off(cx: &mut TestAppContext) {
    use mcsm_core::core_change::Concern;
    // From Fabric to Quilt, which loads the mods of Fabric.
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_concerns(Ok(vec![Concern::ContentStops]));
    backend.set_pack_newer_loaders(COBBLE, &["quilt"]);
    let run = contents(cx, backend);

    run.click(cx, "Cobblemon 업데이트");
    assert!(run.shows(cx, "다른 모드 로더용입니다."));
    assert!(!run.shows(cx, "내 모드는 꺼집니다."));
}

#[gpui_kit::test]
fn a_file_laid_among_the_kept_ones_has_no_empty_heading(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_kept(COBBLE, &["1.8.3/a.toml", "1.8.3/b.toml", "loose.toml"]);
    let run = contents(cx, backend);

    run.open_kept(cx);
    // It stands a row below the last, with nothing between.
    let tops = run.step(cx, |window, _| {
        ["1.8.3 · a.toml", "1.8.3 · b.toml", "loose.toml"].map(|file| {
            let button = window.find_by_label(&format!("{file} 내 파일 보기"));
            button.bounds().top()
        })
    });
    assert_eq!(tops[2] - tops[1], tops[1] - tops[0], "{tops:?}");
}

#[gpui_kit::test]
fn a_pack_that_came_and_is_not_noted_is_said_as_that(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_update(Err(Error::PackUnsettled(COBBLE.to_string())));
    let run = contents(cx, backend);

    run.update(cx, "끄고 업데이트");
    assert!(run.shows(cx, "모드팩은 바뀌었지만 기록하지 못했습니다."));
    assert!(!run.shows(cx, "업데이트하지 못했습니다"));
}

#[gpui_kit::test]
fn an_answer_of_an_earlier_question_does_not_count_for_a_new_one(cx: &mut TestAppContext) {
    // An update that the user called off in the downloads, and one that
    // failed.
    for ended in [Error::Cancelled, Error::Offline] {
        let backend = DemoBackend::pack_mockup();
        backend.set_pack_update(Err(ended));
        let run = contents(cx, backend);
        run.update(cx, "끄고 업데이트");
        run.press(cx, "escape");
        assert_eq!(run.backend.pack_updates().len(), 1);

        // Then a mod is switched, and it is asked for again.
        run.click(cx, "Lithium 켜기");
        run.click(cx, "Cobblemon 업데이트");
        run.answer(cx, "버리고 업데이트");
        // The question of the update comes before anything is stopped or
        // given up.
        assert!(!dropped(&run.backend));
        assert!(run.shows(cx, "Cobblemon 1.8.5로 업데이트할까요?"));
        assert_eq!(run.backend.pack_updates().len(), 1);
        run.answer(cx, "끄고 업데이트");
        assert_eq!(run.backend.pack_updates().len(), 2);
    }
}

#[gpui_kit::test]
fn the_rows_of_a_pack_stay_while_another_version_of_it_is_read(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.hold_pack_looks();
    let run = finding(cx, backend);
    cx.update(|cx| cx.set_reduce_motion(false));
    run.click(cx, "Cobblemon 고르기");
    run.backend.release_pack_look(0);
    cx.run_until_parked();
    run.wait(cx, Duration::from_millis(300));
    let form =
        |cx: &mut TestAppContext| run.step(cx, |window, _| window.find("pack-form").bounds());
    let stands = form(cx);
    run.choose(cx, "모드팩 버전", "1.8.3");
    for _ in 0..4 {
        run.wait(cx, Duration::from_millis(50));
        assert_eq!(form(cx), stands);
    }
    assert!(run.shows(cx, "모드팩 파일을 읽는 중"));
    assert_eq!(run.value(cx, "이름"), "Cobblemon");
    assert!(run.disabled(cx, "서버 만들기"), "not known yet what of");
    run.backend.release_pack_look(1);
    cx.run_until_parked();
    assert_eq!(form(cx), stands);
    assert!(!run.disabled(cx, "서버 만들기"));
}

const EARLIER: &str = "이전 업데이트에서 보관한 파일도 함께 보냅니다.";

#[gpui_kit::test]
fn the_question_from_the_last_update_tells_of_older_files_and_shows_them(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_kept(COBBLE, &["1.8.3/config/old.toml"]);
    let run = contents(cx, backend);
    run.update(cx, "끄고 업데이트");

    run.click(cx, "바뀐 설정 파일 보기");
    run.answer(cx, "휴지통으로 보내기");
    assert!(run.has(cx, EARLIER));
    // An Enter that does not come from the button of the answer sends nothing
    // away: here it is as the dialog itself gets it, where a screen reader can
    // put the focus.
    assert!(run.focused(cx, "취소"));
    cx.executor().advance_clock(motion::ARM);
    run.step(cx, |window, cx| {
        window.dispatch_action(Box::new(Confirm { secondary: false }), cx)
    });
    assert!(!forgot(&run.backend));
    assert!(run.has(cx, EARLIER), "the question stays");
    run.answer(cx, "지울 파일 보기");
    assert!(run.has(cx, "1.8.3 · config/old.toml 내 파일 보기"));
    assert!(!forgot(&run.backend));

    // From the list of all of them nothing more is to be told.
    run.answer(cx, "휴지통으로 보내기");
    assert!(!run.has(cx, EARLIER));
    assert!(!run.has(cx, "지울 파일 보기"));
    run.answer(cx, "휴지통으로 보내기");
    assert!(forgot(&run.backend));
}

#[gpui_kit::test]
fn the_question_tells_of_nothing_older_where_there_is_nothing(cx: &mut TestAppContext) {
    let run = contents(cx, DemoBackend::pack_mockup());
    run.update(cx, "끄고 업데이트");
    run.click(cx, "바뀐 설정 파일 보기");
    run.answer(cx, "휴지통으로 보내기");
    assert!(run.shows(cx, "보관한 내 파일 1개를 휴지통으로 보낼까요?"));
    assert!(!run.has(cx, EARLIER));
    assert!(!run.has(cx, "지울 파일 보기"));
}

#[gpui_kit::test]
fn the_name_of_a_pack_that_was_found_opens_its_page_and_chooses_nothing(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    run.click(cx, "Cobblemon Modrinth에서 보기");
    let page = cx.opened_url().unwrap_or_default();
    assert!(page.starts_with("https://modrinth.com/modpack/"), "{page}");
    assert!(!run.has(cx, "목록으로"), "nothing was chosen");
}

#[gpui_kit::test]
fn two_updates_that_set_aside_the_same_name_are_told_apart(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_kept(
        COBBLE,
        &[
            "1.8.2/config/main.json",
            "1.8.2/mods/mine.jar",
            "1.8.3/config/main.json",
            "1.8.3/mods/mine.jar",
        ],
    );
    let run = contents(cx, backend);
    run.open_kept(cx);
    let names = run.names(cx);
    for line in [
        "1.8.2 · config/main.json",
        "1.8.3 · config/main.json",
        "1.8.2 · mods/mine.jar",
        "1.8.3 · mods/mine.jar",
    ] {
        let said = names.iter().filter(|name| *name == line).count();
        assert_eq!(said, 1, "{line}: {names:?}");
    }
}

#[gpui_kit::test]
fn the_question_to_bin_the_kept_files_has_a_blue_button(cx: &mut TestAppContext) {
    let backend = DemoBackend::pack_mockup();
    backend.set_pack_kept(COBBLE, &["1.8.3/config/old.toml"]);
    let run = contents(cx, backend);
    run.open_kept(cx);
    run.answer(cx, "휴지통으로 보내기");
    // It goes to the Recycle Bin, so it is no loss.
    let blue = run.step(cx, |window, _| common::is_blue(window, "휴지통으로 보내기"));
    assert!(blue);
}

#[gpui_kit::test]
fn what_curseforge_has_going_stays_while_the_packs_of_modrinth_are_looked_at(
    cx: &mut TestAppContext,
) {
    let run = downloaded(cx);
    let card = "SkyVillage-Server-1.12.zip 고르기";
    run.click(cx, "Modrinth");
    assert_eq!(run.backend.watching(), 1);
    assert!(!run.has(cx, card));
    // A pack of Modrinth is chosen and given up: the focus is on the search.
    run.click(cx, "Cobblemon 고르기");
    run.click(cx, "목록으로");
    assert!(run.focused(cx, "모드팩 이름으로 찾기"));
    run.click(cx, "CurseForge");
    assert!(run.has(cx, card));
    assert_eq!(run.backend.watches_begun(), 1);

    // Another way of adding ends it, whichever side is in front.
    run.click(cx, "Modrinth");
    run.click(cx, "새로 만들기");
    assert_eq!(run.backend.watching(), 0);
    run.click(cx, "모드팩");
    run.click(cx, "CurseForge");
    assert!(!run.has(cx, card));
}

#[gpui_kit::test]
fn no_pack_can_be_chosen_once_other_words_stand_in_the_field(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    let choose = "Cobblemon 고르기";
    assert!(!run.disabled(cx, choose));
    run.step(cx, |window, cx| {
        let field = window.find_by_label("모드팩 이름으로 찾기");
        let id = field.path().last().unwrap().clone();
        window.click(id, cx);
        window.input("factory", cx);
    });
    assert!(run.disabled(cx, choose));
    run.click(cx, choose);
    assert!(run.has(cx, "모드팩 이름으로 찾기"), "no form was opened");
}

#[gpui_kit::test]
fn the_form_of_a_pack_follows_the_keyboard(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    let mut both = pack("Both", ServerKind::NeoForge, "1.21.1", 2, 10 << 20);
    both.inside.push(Inside {
        at: "plugins/two.jar".to_string(),
        entry: 1,
        size: 10,
    });
    run.backend.set_pack_read(Ok(Read::AskKind(both)));
    run.pick_file(cx, "D:\\packs\\Both-Server.zip");
    run.click(cx, "Arclight");
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(940.), px(600.)));
    cx.run_until_parked();

    // The rows do not all fit. The one the keyboard is in comes into view
    // whole, not only its control: the note under "메모리" too.
    run.tab_to(cx, "메모리");
    let (form, note) = run.step(cx, |window, _| {
        (
            window.find("pack-form").bounds(),
            window.find_by_label("이 PC는 16 GB입니다").bounds(),
        )
    });
    assert!(note.bottom() <= form.bottom(), "{note:?} {form:?}");
}

/// Where a pack asks nothing, its memory stands below its version, and the name
/// alone at the right. What it asks about takes that place.
#[gpui_kit::test]
fn the_memory_of_a_pack_that_asks_nothing_stands_below_its_version(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    let places = |cx: &mut TestAppContext| {
        ["label-모드팩 버전", "label-이름", "label-메모리"]
            .map(|id| run.step(cx, move |window, _| window.find(id).bounds()))
    };
    let village = |mods| pack("Sky Village", ServerKind::Fabric, "1.21.1", mods, 1 << 20);
    run.backend.set_pack_read(Ok(Read::Pack(village(5))));
    run.pick_file(cx, "D:\\packs\\SkyVillage.mrpack");
    let [version, name, memory] = places(cx);
    assert_eq!(memory.left(), version.left());
    assert!(memory.top() > version.bottom());
    assert!(name.left() > version.left());
    run.click(cx, "목록으로");

    run.backend.set_pack_read(Ok(Read::AskKind(village(5))));
    run.pick_file(cx, "D:\\packs\\SkyVillage-Server.zip");
    let [version, name, memory] = places(cx);
    assert_eq!(memory.left(), name.left());
    assert!(memory.left() > version.left());
}

/// While a pack of this PC is read, and where it has no mods or cannot be read,
/// the card stands as wide and as high as it can and says so.
#[gpui_kit::test]
fn the_card_of_a_pack_stays_and_says_what_keeps_it_empty(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    let filled = |cx: &mut TestAppContext, what: &str| {
        let (card, about) = run.step(cx, |window, _| {
            (
                window.find("pack-form").bounds(),
                window.find("pack-about").bounds(),
            )
        });
        assert_eq!(card.right(), px(1600.) - sizes::PAGE_PAD_X, "{what}");
        assert_eq!(card.bottom(), px(900.) - sizes::PAGE_PAD_BOTTOM, "{what}");
        assert!(
            about.top() > card.top() && about.bottom() < card.bottom(),
            "{what}: {about:?} {card:?}"
        );
    };

    run.backend.set_pack_read(Err(mcsm_core::Error::BadPack));
    run.pick_file(cx, "D:\\packs\\broken.mrpack");
    assert!(run.shows(cx, "이 모드팩 파일은 쓸 수 없습니다"));
    filled(cx, "cannot be read");
    run.click(cx, "목록으로");

    run.backend.set_pack_read(Ok(Read::NoMods));
    run.pick_file(cx, "D:\\packs\\empty.zip");
    filled(cx, "no mods");
    run.click(cx, "목록으로");

    run.backend.hold_pack_looks();
    run.pick_file(cx, "D:\\packs\\slow.mrpack");
    assert!(run.shows(cx, "모드팩 파일을 읽는 중"));
    filled(cx, "read");
}

#[gpui_kit::test]
fn another_source_of_packs_comes_up_below_a_head_that_stays(cx: &mut TestAppContext) {
    let run = finding(cx, DemoBackend::pack_mockup());
    let top = |cx: &mut TestAppContext, id: &'static str| {
        run.step(cx, |window, _| window.find(id).bounds().top())
    };
    let head = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| window.find_by_label("CurseForge").bounds())
    };
    let (filters, switch) = (top(cx, "pack-filters"), head(cx));
    cx.update(|cx| cx.set_reduce_motion(false));
    assert_eq!(top(cx, "pack-filters"), filters, "what is there stands");
    run.click(cx, "CurseForge");
    let first = top(cx, "web-list");
    assert_eq!(head(cx), switch);
    cx.executor().advance_clock(motion::MOVE);
    assert_eq!(first, top(cx, "web-list") + sizes::ARRIVE);
    run.click(cx, "Modrinth");
    assert_eq!(top(cx, "pack-filters"), filters + sizes::ARRIVE);
    assert_eq!(head(cx), switch);
    cx.executor().advance_clock(motion::MOVE);
    assert_eq!(top(cx, "pack-filters"), filters);
}

#[gpui_kit::test]
fn what_waits_is_asked_about_only_where_the_pack_was_to_change(cx: &mut TestAppContext) {
    let refused = |cx: &mut TestAppContext| {
        let backend = DemoBackend::pack_mockup();
        backend.set_pack_server("lab");
        backend.set_pack_update(Err(Error::ContentWaits(COBBLE.to_string())));
        let run = contents(cx, backend);
        run.click(cx, "Cobblemon 업데이트");
        run.backend.hold_pack_updates();
        run.answer(cx, "끄고 업데이트");
        common::Refused {
            model: run.model,
            backend: run.backend,
            comes: |backend| backend.release_pack_updates(),
            done: |backend| backend.pack_updates().len(),
        }
    };
    let (yes, failed) = ("버리고 업데이트", "업데이트하지 못했습니다");
    common::asked_only_where_it_belongs(cx, yes, failed, refused, None);
}
