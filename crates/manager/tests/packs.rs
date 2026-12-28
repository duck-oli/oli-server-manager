//! The screens of modpacks: finding one and making a server of it, a file of
//! the user's own, the pack as one row of the page of contents, its update and
//! the way back, and the keyboard. Against a backend that only remembers what
//! it was asked.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, ExternalPaths, FileDropEvent, InputEvent as _,
    PathPromptOptions, TestAppContext, VisualTestContext, Window, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    content::{ItemId, Kind, Looked, modrinth::What},
    model::{ArclightLoader, ServerKind},
    packs::{Inside, Pack, PackChanged, Read, Source},
    run::RunState,
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    open_main_window,
};
use mcsm_ui::tokens::motion;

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
    assert!(run.shows(
        cx,
        "업데이트한 뒤 플레이한 내용이 사라집니다. 지금 상태는 먼저 백업합니다."
    ));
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
    assert!(run.shows(cx, "새것으로 바뀐 설정 파일"));
    assert!(
        run.backend
            .calls()
            .iter()
            .all(|call| !matches!(call, Call::ForgetKept(_)))
    );
    run.answer(cx, "휴지통으로 보내기");
    let forgot = Call::ForgetKept(COBBLE.into());
    assert!(
        run.backend.calls().contains(&forgot),
        "{:?}",
        run.backend.calls()
    );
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
