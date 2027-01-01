//! The page of the mods, plugins and data packs of a server: its tabs and rows,
//! updates, what waits for the next start, turning off and taking out, taking
//! back, the start that fails after a change, the looking for updates, and the
//! keyboard.

use std::{cell::Cell, cell::RefCell, path::PathBuf, rc::Rc, time::Duration, time::SystemTime};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Background, Bounds, Entity, ExternalPaths,
    FileDropEvent, Hsla, InputEvent as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
    PathPromptOptions, Pixels, PlatformInput, ScrollDelta, TestAppContext, VisualTestContext,
    Window, point, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    backup::MayStop,
    content::{
        Edit, From, Item, ItemId, Kind, Left, Looked, Told, Why,
        facts::Facts,
        modrinth::{Found, Query, Sort},
        worlds::FolderId,
    },
    core_change::{CoreWish, Seen, Why as WorldWhy},
    model::ServerKind,
    run::{RunState, StartError},
    web_files::WebFile,
};
use mcsm_manager::{
    AppModel, Backend as _, ContentDemo, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    open_main_window,
};
use mcsm_ui::tokens::{color, motion, radius, size as sizes};

mod common;

const OAK: &str = "oak";

#[derive(Default)]
struct FakeDesktop {
    quits: Cell<usize>,
    /// What was told beside the icon and whether the app ended, in order.
    log: RefCell<Vec<String>>,
}

impl Desktop for FakeDesktop {
    fn quit(&self, _: &mut App) {
        self.quits.set(self.quits.get() + 1);
        self.log.borrow_mut().push("quit".to_string());
    }

    fn notify(&self, notification: Notification) {
        self.log.borrow_mut().push(format!("{notification:?}"));
    }

    fn set_live(&self, _: usize) {}

    fn has_tray(&self) -> bool {
        true
    }

    fn minimize(&self, _: &mut Window) {}
}

struct Run {
    desktop: Rc<FakeDesktop>,
    backend: Rc<DemoBackend>,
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
        desktop,
        backend,
        model,
    };
    let window = run.open(cx);
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    run
}

/// The mockup, with its page of contents in front.
fn contents(cx: &mut TestAppContext) -> Run {
    shown(cx, DemoBackend::content_mockup())
}

fn shown(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    let run = launch(cx, backend);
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
        self.step(cx, |window, cx| window.press(key, cx));
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| window.try_find_by_label(name).is_some())
    }

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    fn checked(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).checked() == Some(true)
        })
    }

    fn focused(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window
                .try_find_by_label(name)
                .is_some_and(|found| found.focused() == Some(true))
        })
    }

    fn description(&self, cx: &mut TestAppContext, name: &str) -> String {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            window
                .find_by_label(name)
                .description()
                .unwrap_or_default()
                .to_string()
        })
    }

    /// Whether this text is on the screen, as a label of its own.
    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.has(cx, text)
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

    fn select(&self, cx: &mut TestAppContext, id: &str) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.select(id, cx)));
        cx.run_until_parked();
    }

    fn right_click(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let position = window.find_by_label(name).bounds().center();
            let down = MouseDownEvent {
                button: MouseButton::Right,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            };
            window.dispatch_event(PlatformInput::MouseDown(down), cx);
            let up = MouseUpEvent {
                button: MouseButton::Right,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            };
            window.dispatch_event(PlatformInput::MouseUp(up), cx);
        });
    }

    /// Lets what moves come to its end, with animations on as in the app.
    fn settle(&self, cx: &mut TestAppContext) {
        for _ in 0..3 {
            self.step(cx, |_, _| {});
            cx.executor().advance_clock(motion::ARM * 2);
            cx.run_until_parked();
        }
    }

    fn changes(&self) -> Vec<Vec<String>> {
        self.backend
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::ChangeContent(_, edits) => Some(edits),
                _ => None,
            })
            .collect()
    }

    fn count(&self, call: &Call) -> usize {
        self.backend
            .calls()
            .iter()
            .filter(|other| *other == call)
            .count()
    }
}

/// A plugin or mod that the app knows nothing of but its name.
fn own(path: &str, name: &str) -> Item {
    Item {
        at: ItemId::stand_in(path),
        file: path.rsplit('/').next().unwrap().to_string(),
        name: name.to_string(),
        version: None,
        on: true,
        folder: false,
        from: From::Own,
        newer: None,
        fits: true,
        needed_by: Vec::new(),
        waiting: None,
        before: None,
        in_pack: false,
        page: None,
        curseforge: false,
        makes_terrain: false,
        icon: None,
        beta: false,
        made_for: None,
    }
}

#[gpui_kit::test]
fn each_server_has_its_tabs_with_their_numbers(cx: &mut TestAppContext) {
    let run = contents(cx);

    assert_eq!(run.description(cx, "플러그인"), "9개");
    assert_eq!(run.description(cx, "데이터팩"), "2개");
    assert!(!run.has(cx, "모드"), "a Paper server takes no mods");
    assert_eq!(run.description(cx, "월드"), "2개");
    assert!(run.description(cx, "콘텐츠").contains("새 항목 3개"));
    assert!(run.shows(cx, "업데이트 3개"));
    assert!(run.shows(cx, "5.5.2 → 5.5.4"));
    assert!(run.shows(cx, "2.22.0"));
    assert!(run.shows(cx, "직접 넣음"));
    assert!(run.shows(cx, "1.20용이라 켜지지 않을 수 있습니다"));
    assert!(!run.checked(cx, "Chunky 켜기"));
    assert!(run.checked(cx, "LuckPerms 켜기"));

    run.click(cx, "데이터팩");
    assert!(run.has(cx, "Terralith 켜기"));
    assert!(!run.has(cx, "LuckPerms 켜기"));
    assert!(!run.has(cx, "모두 업데이트"));

    run.select(cx, "lab");
    assert!(run.has(cx, "모드"));
    assert!(run.has(cx, "데이터팩"));
    assert!(!run.has(cx, "플러그인"));
    assert!(run.has(cx, "Lithium 켜기"));

    run.select(cx, "build");
    assert!(!run.has(cx, "모드"));
    assert!(!run.has(cx, "플러그인"));
    assert!(run.shows(cx, "데이터팩이 없습니다"));
}

#[gpui_kit::test]
fn an_update_of_a_running_server_says_that_it_comes_with_the_next_start(cx: &mut TestAppContext) {
    let run = contents(cx);

    run.click(cx, "LuckPerms 업데이트");
    assert_eq!(run.changes(), [["put LuckPerms 5.5.4"]]);
    assert!(run.shows(cx, "5.5.2 → 5.5.4, 다음에 켤 때 바뀜"));
    assert!(run.shows(cx, "바뀐 것 1개는 다시 시작하면 적용됩니다"));
    assert!(run.shows(cx, "업데이트 2개"));
    assert!(!run.has(cx, "LuckPerms 업데이트"));
    assert!(run.has(cx, "LuckPerms 5.5.4로 업데이트했습니다"));

    run.click(cx, "다시 시작해 적용");
    run.answer(cx, "다시 시작");
    assert_eq!(run.count(&Call::Restart(OAK.into())), 1);
    assert!(!run.has(cx, "다시 시작해 적용"));
    assert!(run.shows(cx, "5.5.4"));
}

#[gpui_kit::test]
fn a_change_that_waits_for_a_server_that_is_off_comes_when_it_is_started(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.click(cx, "Chunky 켜기");
    assert_eq!(run.changes(), [["on Chunky"]]);
    assert!(run.shows(cx, "1.4.40, 다음에 켤 때 켜짐"));
    assert!(
        run.checked(cx, "Chunky 켜기"),
        "the switch shows what comes"
    );

    run.click(cx, "끄기");
    run.answer(cx, "끄기");
    assert!(run.shows(cx, "바뀐 것 1개는 켜면 적용됩니다"));
    assert!(!run.has(cx, "다시 시작해 적용"));

    run.click(cx, "켜기");
    assert!(!run.has(cx, "바뀐 것 1개는 켜면 적용됩니다"));
    assert!(run.shows(cx, "1.4.40"));
}

#[gpui_kit::test]
fn all_updates_are_one_change_and_one_way_back(cx: &mut TestAppContext) {
    let run = contents(cx);

    run.click(cx, "모두 업데이트");
    assert_eq!(
        run.changes(),
        [[
            "put LuckPerms 5.5.4",
            "put CoreProtect 23.2",
            "put WorldGuard 7.0.15"
        ]]
    );
    assert!(run.shows(cx, "바뀐 것 3개는 다시 시작하면 적용됩니다"));
    assert!(!run.has(cx, "모두 업데이트"));
    assert!(!run.description(cx, "콘텐츠").contains("새 항목"));
    assert!(run.has(cx, "3개를 업데이트했습니다"));

    run.click(cx, "되돌리기");
    assert_eq!(run.count(&Call::TakeBackContent(OAK.into())), 1);
    assert!(run.shows(cx, "업데이트 3개"));
    assert!(!run.has(cx, "바뀐 것 3개는 다시 시작하면 적용됩니다"));
}

#[gpui_kit::test]
fn undoing_one_change_leaves_what_waited_before_it(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.click(cx, "LuckPerms 업데이트");
    run.click(cx, "CoreProtect 업데이트");

    run.click(cx, "되돌리기");
    assert_eq!(run.count(&Call::TakeBackContent(OAK.into())), 1);
    assert_eq!(run.changes().len(), 2, "nothing is asked for anew");
    assert!(run.shows(cx, "5.5.2 → 5.5.4, 다음에 켤 때 바뀜"));
    assert!(run.has(cx, "CoreProtect 업데이트"));
    assert!(run.shows(cx, "바뀐 것 1개는 다시 시작하면 적용됩니다"));
}

#[gpui_kit::test]
fn what_is_turned_off_after_an_update_goes_for_the_new_version(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.click(cx, "LuckPerms 업데이트");
    run.click(cx, "LuckPerms 켜기");
    assert_eq!(run.changes().last().unwrap(), &["off LuckPerms"]);
    assert!(
        run.shows(cx, "5.5.2 → 5.5.4, 다음에 켤 때 바뀜"),
        "the update stays"
    );
    // The switch shows what will be, and turns it over.
    assert!(!run.checked(cx, "LuckPerms 켜기"));
    assert_eq!(
        run.description(cx, "LuckPerms"),
        "5.5.2 → 5.5.4, 다음에 켤 때 바뀜, 꺼짐"
    );
    run.click(cx, "LuckPerms 켜기");
    assert_eq!(run.changes().last().unwrap(), &["on LuckPerms"]);
    assert!(run.checked(cx, "LuckPerms 켜기"));
    run.click(cx, "LuckPerms 켜기");

    run.click(cx, "다시 시작해 적용");
    run.answer(cx, "다시 시작");
    assert!(!run.checked(cx, "LuckPerms 켜기"));
    assert!(run.shows(cx, "5.5.4"));
}

#[gpui_kit::test]
fn a_change_that_waits_can_be_taken_back_once(cx: &mut TestAppContext) {
    let run = contents(cx);
    let backend = run.backend.clone();
    let off = |path: &str| {
        let edits = vec![Edit::Off(ItemId::stand_in(path))];
        gpui_kit::block_on(backend.change_content(OAK, edits)).unwrap()
    };
    let first = off("plugins/luckperms-5.5.2.jar");
    let second = off("plugins/vault-1.7.3.jar");
    let waiting = || gpui_kit::block_on(backend.content_waiting(OAK));
    let back = |change| gpui_kit::block_on(backend.take_back_content(OAK, change));

    assert_eq!(back(second.change.clone()).unwrap(), Told::Now);
    assert_eq!(waiting(), 1, "the one before waits again");
    for change in [second.change, first.change] {
        let again = back(change);
        assert!(matches!(again, Err(Error::NoSuchChange)), "{again:?}");
    }
    assert_eq!(waiting(), 1);
}

#[gpui_kit::test]
fn what_another_needs_is_asked_about_before_it_is_turned_off(cx: &mut TestAppContext) {
    let run = contents(cx);

    run.click(cx, "Vault 켜기");
    assert!(run.shows(cx, "Vault를 끌까요?"));
    assert!(run.shows(cx, "EssentialsX에 필요합니다."));
    run.answer(cx, "취소");
    assert!(run.changes().is_empty());
    assert!(run.checked(cx, "Vault 켜기"));

    run.click(cx, "Vault 켜기");
    run.answer(cx, "끄기");
    assert_eq!(run.changes(), [["off Vault"]]);

    // One that nothing needs is turned off without a question.
    run.click(cx, "WorldEdit 켜기");
    assert!(!run.has(cx, "WorldEdit를 끌까요?"));
    assert_eq!(run.changes().last().unwrap(), &["off WorldEdit"]);

    run.click(cx, "데이터팩");
    run.click(cx, "Terralith 켜기");
    assert!(run.shows(cx, "Terralith를 끌까요?"));
    assert!(run.shows(cx, "월드가 이어지지 않을 수 있습니다."));
    run.answer(cx, "취소");

    run.click(cx, "Terralith 메뉴");
    run.click(cx, "빼기");
    assert!(run.shows(cx, "Terralith를 뺄까요?"));
    run.answer(cx, "빼기");
    assert_eq!(run.changes().last().unwrap(), &["out Terralith"]);
}

#[gpui_kit::test]
fn one_that_waits_to_be_turned_on_and_is_needed_is_asked_about(cx: &mut TestAppContext) {
    let mut library = own("plugins/lib.jar", "Lib");
    library.on = false;
    library.needed_by = vec!["Needy".to_string()];
    let backend = DemoBackend::content_mockup();
    backend.set_content(OAK, vec![(Kind::Plugin, library)]);
    let run = shown(cx, backend);
    // It waits to be turned on, and is turned off again.
    run.click(cx, "Lib 켜기");
    assert!(!run.shows(cx, "Needy에 필요합니다."));
    run.click(cx, "Lib 켜기");
    assert!(run.shows(cx, "Needy에 필요합니다."));
    assert_eq!(run.changes(), [["on Lib"]]);
}

#[gpui_kit::test]
fn both_reasons_to_ask_stand_in_one_question(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    let mut terrain = own("plugins/terrain.jar", "지형");
    terrain.needed_by = vec!["마을".to_string()];
    terrain.makes_terrain = true;
    backend.set_content(OAK, vec![(Kind::Plugin, terrain)]);
    let run = shown(cx, backend);

    run.click(cx, "지형 메뉴");
    run.click(cx, "빼기");
    assert!(run.shows(cx, "지형을 뺄까요?"));
    assert!(run.shows(cx, "마을에 필요합니다."));
    assert!(run.shows(cx, "월드가 이어지지 않을 수 있습니다."));
}

#[gpui_kit::test]
fn what_is_taken_out_can_be_brought_back(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.click(cx, "끄기");
    run.answer(cx, "끄기");

    run.click(cx, "WorldEdit 메뉴");
    run.click(cx, "빼기");
    assert_eq!(run.changes(), [["out WorldEdit"]]);
    assert!(!run.has(cx, "WorldEdit 켜기"));
    assert!(run.has(cx, "WorldEdit를 휴지통으로 보냈습니다"));
    run.click(cx, "되돌리기");
    assert_eq!(run.count(&Call::TakeBackContent(OAK.into())), 1);
    assert!(run.has(cx, "WorldEdit 켜기"));
}

#[gpui_kit::test]
fn the_list_stands_without_the_internet(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_content_offline(true);
    let run = shown(cx, backend);

    assert!(run.has(cx, "LuckPerms 켜기"));
    assert!(cx.read(|cx| run.model.read(cx).question().is_none()));
    run.click(cx, "Chunky 켜기");
    assert_eq!(run.changes(), [["on Chunky"]]);

    run.click(cx, "LuckPerms 업데이트");
    assert!(run.shows(cx, "업데이트하지 못했습니다"));
    assert!(run.shows(cx, "인터넷에 연결하지 못했습니다."));
    run.answer(cx, "닫기");
    assert!(run.has(cx, "LuckPerms 업데이트"), "it can be tried again");
}

#[gpui_kit::test]
fn what_an_update_cannot_bring_or_bears_no_company_is_asked_about(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_content_choice(
        vec!["Cloth Config".to_string()],
        vec![("LuckPerms".to_string(), "마을상점".to_string())],
        vec!["Fabric API".to_string(), String::new(), String::new()],
    );
    let run = shown(cx, backend);

    run.click(cx, "LuckPerms 업데이트");
    assert!(run.shows(cx, "업데이트할까요?"));
    assert!(run.shows(cx, "LuckPerms와 마을상점은 함께 쓸 수 없습니다."));
    assert!(run.shows(cx, "이 서버에 맞는 것이 없습니다: Fabric API 외 2개"));
    run.answer(cx, "취소");
    assert!(run.changes().is_empty());

    run.click(cx, "LuckPerms 업데이트");
    run.answer(cx, "업데이트");
    assert_eq!(run.changes(), [["put LuckPerms 5.5.4"]]);
    assert!(run.has(
        cx,
        "LuckPerms 5.5.4로 업데이트하고 함께 필요한 Cloth Config도 넣었습니다"
    ));
}

#[gpui_kit::test]
fn a_late_answer_for_another_server_is_dropped(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.hold_content_lists();
    let run = shown(cx, backend);
    assert!(!run.has(cx, "LuckPerms 켜기"));

    run.select(cx, "build");
    run.backend.release_content_lists();
    cx.run_until_parked();
    assert!(!run.has(cx, "LuckPerms 켜기"));
    assert!(run.shows(cx, "데이터팩이 없습니다"));

    run.select(cx, OAK);
    assert!(run.has(cx, "LuckPerms 켜기"));
}

#[gpui_kit::test]
fn what_was_changed_for_a_server_is_not_told_over_another(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.backend.hold_content_changes();
    run.click(cx, "LuckPerms 업데이트");
    // While it is under way the rest waits.
    assert!(run.disabled(cx, "모두 업데이트"));
    assert!(run.disabled(cx, "CoreProtect 업데이트"));
    assert!(run.shows(cx, "5.5.2 → 5.5.4, 받는 중"));

    run.select(cx, "lab");
    run.backend.release_content_changes();
    cx.run_until_parked();
    assert!(!run.has(cx, "LuckPerms 5.5.4로 업데이트했습니다"));
    assert_eq!(run.changes(), [["put LuckPerms 5.5.4"]]);
}

#[gpui_kit::test]
fn a_start_that_failed_after_a_change_offers_to_take_it_back(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_content_failed_after(OAK, true);
    let run = launch(cx, backend);

    run.backend
        .fail_next_start(StartError::Other(Error::NoRoom { need: 1, free: 0 }));
    run.click(cx, "켜기");
    assert!(run.shows(cx, "'참나무 마을'을 켜지 않았습니다"));
    run.answer(cx, "바꾼 것 되돌리기");
    assert_eq!(run.count(&Call::TakeBackContent(OAK.into())), 1);
    assert_eq!(
        run.count(&Call::Start(OAK.into(), false)),
        1,
        "not on its own"
    );

    // A run that ends before it is on says it where it says that it ended.
    run.backend.set_content_failed_after(OAK, true);
    run.backend.set_state(
        OAK,
        RunState::Crashed {
            code: Some(1),
            report: None,
        },
    );
    cx.run_until_parked();
    run.click(cx, "바꾼 것 되돌리기");
    assert_eq!(run.count(&Call::TakeBackContent(OAK.into())), 2);
    assert!(!run.has(cx, "바꾼 것 되돌리기"));
}

/// Giving up what waits does not mend a folder that a restore left half done.
#[gpui_kit::test]
fn an_unfinished_restore_offers_nothing_about_the_contents(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.click(cx, "LuckPerms 업데이트");
    run.click(cx, "끄기");
    run.answer(cx, "끄기");
    run.backend
        .fail_next_start(StartError::Other(Error::RestoreUnfinished(OAK.into())));
    run.click(cx, "켜기");

    assert!(run.shows(cx, "'참나무 마을'을 켜지 않았습니다"));
    assert!(!run.has(cx, "바꾸지 않고 켜기"));
    assert!(!run.has(cx, "바꾼 것 되돌리기"));
}

#[gpui_kit::test]
fn a_start_that_kept_what_waits_offers_to_start_without_it(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.click(cx, "LuckPerms 업데이트");
    run.click(cx, "끄기");
    run.answer(cx, "끄기");
    run.backend
        .fail_next_start(StartError::Other(Error::NoRoom { need: 1, free: 0 }));
    run.click(cx, "켜기");

    assert!(run.shows(cx, "'참나무 마을'을 켜지 않았습니다"));
    run.answer(cx, "바꾸지 않고 켜기");
    assert_eq!(run.count(&Call::DropContentWaiting(OAK.into())), 1);
    assert_eq!(run.count(&Call::Start(OAK.into(), false)), 2);
    assert!(run.has(cx, "LuckPerms 업데이트"), "nothing waits any more");
}

#[gpui_kit::test]
fn what_a_start_left_as_it_was_is_told_once(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_content_left(vec![(
        OAK.to_string(),
        ["Vault", "LuckPerms"]
            .map(|title| Left {
                title: title.to_string(),
                why: Why::Changed,
            })
            .to_vec(),
    )]);
    let run = launch(cx, backend);

    run.click(cx, "켜기");
    assert!(run.shows(cx, "'참나무 마을'에서 바꾸지 않은 것이 있습니다"));
    assert!(run.shows(cx, "Vault, LuckPerms"));
    run.answer(cx, "닫기");
    run.click(cx, "끄기");
    run.answer(cx, "끄기");
    run.click(cx, "켜기");
    assert!(cx.read(|cx| run.model.read(cx).question().is_none()));
}

#[gpui_kit::test]
fn the_settings_of_one_open_in_the_files(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_content_settings("LuckPerms", "plugins", Some("LuckPerms"));
    let run = shown(cx, backend);

    run.click(cx, "Vault 메뉴");
    assert!(run.disabled(cx, "설정 파일 열기"));
    run.press(cx, "escape");

    run.click(cx, "LuckPerms 메뉴");
    assert!(!run.disabled(cx, "설정 파일 열기"));
    run.click(cx, "설정 파일 열기");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Files);
    assert!(run.has(cx, "plugins"), "the folder is shown");
}

#[gpui_kit::test]
fn a_folder_asked_for_opens_after_the_files_page_was_left(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_content_settings("LuckPerms", "plugins", Some("LuckPerms"));
    let run = shown(cx, backend);
    run.click(cx, "파일");
    run.click(cx, "logs");
    run.click(cx, "콘텐츠");
    run.click(cx, "LuckPerms 메뉴");
    run.click(cx, "설정 파일 열기");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Files);
    // What the demo has in `plugins`.
    assert!(run.has(cx, "EssentialsX.jar"));
    assert!(!run.has(cx, "latest.log"));
}

#[gpui_kit::test]
fn updates_are_looked_for_after_the_start_at_the_tab_and_every_six_hours(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(
        "build",
        RunState::Starting {
            since: SystemTime::now(),
        },
    );
    let run = launch(cx, backend);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(run.backend.content_looks(), Vec::<String>::new());

    run.backend.set_state("build", RunState::Stopped);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(run.backend.content_looks(), [OAK, "lab", "build"]);

    run.click(cx, "콘텐츠");
    assert_eq!(run.backend.content_looks().len(), 4);
    run.select(cx, "lab");
    assert_eq!(run.backend.content_looks().last().unwrap(), "lab");

    let so_far = run.backend.content_looks().len();
    cx.executor()
        .advance_clock(Duration::from_secs(6 * 60 * 60));
    cx.run_until_parked();
    assert_eq!(run.backend.content_looks().len(), so_far + 3);
}

#[gpui_kit::test]
fn of_many_only_the_lines_that_are_seen_are_drawn(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    let mods = (0..150)
        .map(|n| {
            let name = format!("mod{n:03}");
            (Kind::Mod, own(&format!("mods/{name}.jar"), &name))
        })
        .collect();
    backend.set_content("lab", mods);
    let run = launch(cx, backend);
    run.select(cx, "lab");
    run.click(cx, "콘텐츠");

    assert_eq!(run.description(cx, "모드"), "150개");
    assert!(run.has(cx, "mod000 켜기"));
    assert!(!run.has(cx, "mod149 켜기"));
}

#[gpui_kit::test]
fn the_page_can_be_used_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let run = contents(cx);

    run.tab_to(cx, "모두 업데이트");
    run.tab_to(cx, "플러그인 목록");
    // The keys of the list act on the line the keyboard is at.
    run.press(cx, "down");
    run.press(cx, "down");
    run.press(cx, "space");
    assert!(run.shows(cx, "Vault를 끌까요?"));
    run.answer(cx, "취소");
    run.press(cx, "up");
    run.press(cx, "enter");
    assert!(run.has(cx, "빼기"), "the menu of EssentialsX is open");
    run.press(cx, "escape");
    // Its controls are the next stops.
    run.tab_to(cx, "EssentialsX 켜기");
    run.press(cx, "space");
    assert_eq!(run.changes(), [["off EssentialsX"]]);
    run.tab_to(cx, "EssentialsX 메뉴");

    run.tab_to(cx, "모두 업데이트");
    run.press(cx, "enter");
    assert_eq!(run.changes().len(), 2);
}

#[gpui_kit::test]
fn a_server_of_another_kind_has_its_own_tab(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup().with_server_kind(
        "arc",
        "아크",
        ServerKind::Arclight,
        "1.21.1",
    );
    let run = launch(cx, backend);
    run.select(cx, "arc");
    run.click(cx, "콘텐츠");
    assert!(run.has(cx, "모드"));
    assert!(run.has(cx, "플러그인"));
    assert!(run.has(cx, "데이터팩"));
    assert!(run.shows(cx, "모드가 없습니다"));
    // Nothing there yet stands in the middle of its room, as on every page.
    let (words, page) = run.step(cx, |window, _| {
        (window.find("content-none").bounds(), window.viewport_size())
    });
    assert!(
        (words.center().y - page.height / 2.).abs() < page.height / 5.,
        "{words:?}"
    );
}

/// A server that is off has `items`, and its page of contents is in front.
fn off_with(cx: &mut TestAppContext, items: Vec<(Kind, Item)>) -> Run {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_content(OAK, items);
    shown(cx, backend)
}

#[gpui_kit::test]
fn a_pack_that_is_off_is_a_zip_still_and_can_be_brought_back(cx: &mut TestAppContext) {
    let mut zip = own("world/datapacks/sleep.zip", "한잠");
    zip.file = "sleep.zip.disabled".to_string();
    zip.on = false;
    let run = off_with(cx, vec![(Kind::DataPack, zip)]);
    run.click(cx, "데이터팩");

    run.click(cx, "한잠 메뉴");
    run.click(cx, "빼기");
    assert!(run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn a_folder_is_not_offered_back_whatever_it_is_called(cx: &mut TestAppContext) {
    let mut folder = own("world/datapacks/maps.zip", "지도 모음");
    folder.folder = true;
    let run = off_with(cx, vec![(Kind::DataPack, folder)]);
    run.click(cx, "데이터팩");

    run.click(cx, "지도 모음 메뉴");
    run.click(cx, "빼기");
    assert_eq!(run.changes(), [["out 지도 모음"]]);
    assert!(!run.has(cx, "되돌리기"), "a folder went to the Recycle Bin");
}

#[gpui_kit::test]
fn the_cursor_goes_to_the_neighbour_of_what_was_taken_out(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.click(cx, "끄기");
    run.answer(cx, "끄기");
    run.tab_to(cx, "플러그인 목록");
    for _ in 0..4 {
        run.press(cx, "down");
    }
    run.press(cx, "enter");
    // From "버전 고르기", the first that can be used, over "Modrinth에서 보기"
    // to "빼기".
    run.press(cx, "down");
    run.press(cx, "down");
    run.press(cx, "down");
    run.press(cx, "enter");
    assert_eq!(run.changes(), [["out WorldEdit"]]);

    assert!(run.focused(cx, "플러그인 목록"));
    run.press(cx, "space");
    assert_eq!(run.changes().last().unwrap(), &["off WorldGuard"]);
}

#[gpui_kit::test]
fn the_focus_of_a_button_that_goes_stays_in_the_list(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.tab_to(cx, "플러그인 목록");
    run.tab_to(cx, "LuckPerms 업데이트");
    run.press(cx, "enter");
    assert_eq!(run.changes(), [["put LuckPerms 5.5.4"]]);
    assert!(run.focused(cx, "플러그인 목록"));

    run.tab_to(cx, "모두 업데이트");
    run.press(cx, "enter");
    assert!(!run.has(cx, "모두 업데이트"));
    assert!(run.focused(cx, "플러그인 목록"));
}

#[gpui_kit::test]
fn the_focus_goes_to_the_tab_of_a_list_that_emptied(cx: &mut TestAppContext) {
    let run = off_with(cx, vec![(Kind::Plugin, own("plugins/a.jar", "a"))]);
    run.tab_to(cx, "플러그인 목록");
    run.press(cx, "enter");
    run.press(cx, "enter");
    assert_eq!(run.changes(), [["out a"]]);
    assert!(run.focused(cx, "플러그인"));
}

#[gpui_kit::test]
fn a_screen_reader_is_told_each_line_and_the_one_it_is_at(cx: &mut TestAppContext) {
    let run = contents(cx);
    assert_eq!(run.description(cx, "LuckPerms"), "5.5.2 → 5.5.4, 켜짐");
    assert_eq!(run.description(cx, "Chunky"), "1.4.40, 꺼짐");
    let selected = |run: &Run, cx: &mut TestAppContext, name: &str| {
        run.step(cx, |window, _| window.find_by_label(name).selected())
    };
    assert_eq!(selected(&run, cx, "LuckPerms"), Some(true));
    assert_eq!(selected(&run, cx, "EssentialsX"), Some(false));
    run.tab_to(cx, "플러그인 목록");
    run.press(cx, "down");
    assert_eq!(selected(&run, cx, "EssentialsX"), Some(true));
}

#[gpui_kit::test]
fn what_is_chosen_is_not_asked_about_once_its_tab_or_page_was_left(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    let clash = vec![("LuckPerms".to_string(), "마을상점".to_string())];
    backend.set_content_choice(Vec::new(), clash, Vec::new());
    let run = shown(cx, backend);

    for (away, back) in [("데이터팩", "플러그인"), ("파일", "콘텐츠")] {
        run.backend.hold_content_choices();
        run.click(cx, "LuckPerms 업데이트");
        run.click(cx, away);
        run.backend.release_content_choices();
        cx.run_until_parked();
        assert!(!run.shows(cx, "업데이트할까요?"), "{away}");
        run.click(cx, back);
        assert!(!run.disabled(cx, "LuckPerms 업데이트"), "{away}");
    }

    // Nor is what did not work told over another tab.
    run.backend.set_content_offline(true);
    run.backend.hold_content_choices();
    run.click(cx, "LuckPerms 업데이트");
    run.click(cx, "데이터팩");
    run.backend.release_content_choices();
    cx.run_until_parked();
    assert!(cx.read(|cx| run.model.read(cx).question().is_none()));
}

#[gpui_kit::test]
fn an_error_that_comes_over_another_server_names_its_own(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.backend.hold_content_changes();
    run.backend.fail_content_change(Error::Offline);
    run.click(cx, "Chunky 켜기");
    run.select(cx, "lab");
    run.backend.release_content_changes();
    cx.run_until_parked();
    assert!(run.shows(cx, "'참나무 마을'에서 바꾸지 못했습니다"));
    run.answer(cx, "닫기");

    run.select(cx, OAK);
    run.click(cx, "LuckPerms 업데이트");
    run.backend.hold_content_changes();
    run.backend.fail_content_take_back(Error::Offline);
    run.click(cx, "되돌리기");
    run.select(cx, "lab");
    run.backend.release_content_changes();
    cx.run_until_parked();
    assert!(run.shows(cx, "'참나무 마을'에서 되돌리지 못했습니다"));
}

#[gpui_kit::test]
fn what_was_left_is_told_by_why_it_was(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    let left = |title: &str, why| Left {
        title: title.to_string(),
        why,
    };
    let all = vec![
        left("Vault", Why::NoRecycleBin),
        left("LuckPerms", Why::Changed),
        left("Chunky", Why::Changed),
    ];
    backend.set_content_left(vec![(OAK.to_string(), all)]);
    let run = launch(cx, backend);

    run.click(cx, "켜기");
    for line in [
        "LuckPerms, Chunky",
        "파일이 바뀌었는지 확인하세요.",
        "Vault",
        "이 드라이브에는 휴지통이 없습니다.",
    ] {
        assert!(run.shows(cx, line), "{line}");
    }
}

#[gpui_kit::test]
fn the_menu_that_was_asked_for_last_is_the_one_that_opens(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_content_settings("LuckPerms", "plugins", Some("LuckPerms"));
    let run = shown(cx, backend);
    run.backend.hold_content_settings();
    run.click(cx, "LuckPerms 메뉴");
    run.click(cx, "Vault 메뉴");
    run.backend.release_content_settings(1);
    cx.run_until_parked();
    run.backend.release_content_settings(0);
    cx.run_until_parked();
    // Vault has no settings.
    assert!(run.disabled(cx, "설정 파일 열기"));
}

#[gpui_kit::test]
fn going_back_waits_while_the_server_is_being_changed(cx: &mut TestAppContext) {
    let mut had = own("plugins/a.jar", "a");
    had.before = Some("1.0".to_string());
    let other = own("plugins/b.jar", "b");
    let backend = DemoBackend::content_mockup();
    backend.set_content(OAK, vec![(Kind::Plugin, had), (Kind::Plugin, other)]);
    let run = shown(cx, backend);

    run.backend.hold_content_changes();
    run.click(cx, "b 켜기");
    run.click(cx, "a 메뉴");
    assert!(run.disabled(cx, "1.0으로 되돌리기"));
}

#[gpui_kit::test]
fn a_crash_that_is_answered_late_offers_nothing_for_a_later_run(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_content_failed_after(OAK, true);
    let run = launch(cx, backend);
    let crashed = || RunState::Crashed {
        code: Some(1),
        report: None,
    };

    run.backend.hold_content_failed_after();
    run.backend.set_state(OAK, crashed());
    cx.run_until_parked();
    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Running { since });
    cx.run_until_parked();
    run.backend.release_content_failed_after(0);
    cx.run_until_parked();

    run.backend.set_content_failed_after(OAK, false);
    run.backend.set_state(OAK, crashed());
    cx.run_until_parked();
    run.backend.release_content_failed_after(1);
    cx.run_until_parked();
    assert!(!run.has(cx, "바꾼 것 되돌리기"));
}

#[gpui_kit::test]
fn a_change_that_could_not_be_taken_back_is_offered_again(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_content_failed_after(OAK, true);
    let run = launch(cx, backend);
    run.backend.set_state(
        OAK,
        RunState::Crashed {
            code: Some(1),
            report: None,
        },
    );
    cx.run_until_parked();

    run.backend
        .fail_content_take_back(Error::Changing(OAK.into()));
    run.click(cx, "바꾼 것 되돌리기");
    run.answer(cx, "닫기");
    run.click(cx, "바꾼 것 되돌리기");
    assert_eq!(run.count(&Call::TakeBackContent(OAK.into())), 2);
    assert!(!run.has(cx, "바꾼 것 되돌리기"));
}

/// So that a mod has one colour here, where it is found, and in the launcher.
#[gpui_kit::test]
fn a_tile_goes_by_the_name_of_what_it_is_of(cx: &mut TestAppContext) {
    let run = contents(cx);
    for tab in ["플러그인", "월드"] {
        run.click(cx, tab);
        let names = match tab {
            "월드" => ["world", "하늘섬"],
            _ => ["LuckPerms", "Vault"],
        };
        for name in names {
            let is_so = run.step(cx, |window, _| {
                let scale = window.scale_factor();
                let row = window.find_by_label(name).bounds();
                let ground = Background::from(color::tile_of(name));
                window.painted_quads().iter().any(|quad| {
                    let at = quad.bounds.map(|part| px(part.0 / scale));
                    quad.background == ground
                        && at.size.width == sizes::CONTENT_TILE
                        && row.contains(&at.center())
                })
            });
            assert!(is_so, "{name}");
        }
    }
}

#[gpui_kit::test]
fn the_list_marks_the_focus_when_its_line_is_out_of_sight(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    let mods = (0..150)
        .map(|n| {
            let name = format!("mod{n:03}");
            (Kind::Mod, own(&format!("mods/{name}.jar"), &name))
        })
        .collect();
    backend.set_content("lab", mods);
    let run = launch(cx, backend);
    run.select(cx, "lab");
    run.click(cx, "콘텐츠");
    let marked = |run: &Run, cx: &mut TestAppContext| {
        run.step(cx, |window, _| window.try_find("list-mark").is_some())
    };

    run.tab_to(cx, "모드 목록");
    run.press(cx, "down");
    assert!(!marked(&run, cx), "the line shows it");
    run.step(cx, |window, cx| {
        let delta = ScrollDelta::Pixels(point(px(0.), px(-800.)));
        window.scroll("content-list", delta, cx);
    });
    // A key that moves nothing.
    run.press(cx, "x");
    assert!(marked(&run, cx));
}

#[gpui_kit::test]
fn only_the_button_itself_turns_off_what_another_needs(cx: &mut TestAppContext) {
    let run = contents(cx);

    // A click that was on its way when the question came.
    run.click(cx, "Vault 켜기");
    run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
    assert!(run.changes().is_empty());
    run.press(cx, "escape");

    // Enter is on 취소, which the question starts at.
    run.click(cx, "Vault 켜기");
    cx.executor().advance_clock(motion::ARM);
    cx.run_until_parked();
    run.press(cx, "enter");
    assert!(run.changes().is_empty());
    assert!(!run.shows(cx, "Vault를 끌까요?"));

    run.click(cx, "Vault 켜기");
    run.answer(cx, "끄기");
    assert_eq!(run.changes(), [["off Vault"]]);
}

#[gpui_kit::test]
fn a_question_cancelled_with_escape_gives_the_focus_back_to_its_switch(cx: &mut TestAppContext) {
    let run = contents(cx);
    cx.update(|cx| cx.set_reduce_motion(false));

    run.click(cx, "Vault 켜기");
    run.settle(cx);
    run.press(cx, "escape");
    run.settle(cx);
    assert!(!run.shows(cx, "Vault를 끌까요?"));
    assert!(run.focused(cx, "Vault 켜기"));
}

#[gpui_kit::test]
fn a_dialog_over_the_page_keeps_the_focus_it_loses(cx: &mut TestAppContext) {
    let run = contents(cx);
    cx.update(|cx| cx.set_reduce_motion(false));
    run.right_click(cx, "참나무 마을, 켜짐");
    run.step(cx, |window, cx| window.click("menu-copy", cx));
    run.settle(cx);
    assert!(run.shows(cx, "서버 복사"));

    // As when the control that has the focus goes.
    run.step(cx, |window, cx| window.blur(cx));
    run.settle(cx);
    assert!(!run.focused(cx, "플러그인 목록"), "behind the veil");
    run.press(cx, "escape");
    run.settle(cx);
    assert!(!run.shows(cx, "서버 복사"), "Escape reached the dialog");
}

#[gpui_kit::test]
fn what_goes_outside_the_page_does_not_move_the_focus_into_it(cx: &mut TestAppContext) {
    let run = contents(cx);
    // The tile of the server that is being made.
    let at_tile = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            let found = window.try_find("job-1");
            found.is_some_and(|found| found.focused() == Some(true))
        })
    };
    for _ in 0..80 {
        run.press(cx, "tab");
        if at_tile(cx) {
            break;
        }
    }
    assert!(at_tile(cx), "the tile has the focus");

    run.backend.finish_job(1, Vec::new());
    run.settle(cx);
    assert!(run.step(cx, |window, _| window.try_find("job-1").is_none()));
    assert!(!run.focused(cx, "플러그인 목록"));
}

#[gpui_kit::test]
fn the_list_has_the_focus_of_a_line_that_went_after_a_question(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    let run = shown(cx, backend);
    cx.update(|cx| cx.set_reduce_motion(false));

    run.click(cx, "Vault 메뉴");
    run.settle(cx);
    run.click(cx, "빼기");
    run.settle(cx);
    run.answer(cx, "빼기");
    run.settle(cx);
    assert!(!run.has(cx, "Vault 메뉴"));
    assert!(run.focused(cx, "플러그인 목록"));
}

#[gpui_kit::test]
fn a_crash_that_is_answered_after_the_next_one_offers_nothing(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_content_failed_after(OAK, true);
    let run = launch(cx, backend);
    let crashed = || RunState::Crashed {
        code: Some(1),
        report: None,
    };
    let runs_and_crashes = |cx: &mut TestAppContext| {
        let since = SystemTime::now();
        run.backend.set_state(OAK, RunState::Running { since });
        cx.run_until_parked();
        run.backend.set_state(OAK, crashed());
        cx.run_until_parked();
    };

    run.backend.hold_content_failed_after();
    runs_and_crashes(cx);
    run.backend.set_content_failed_after(OAK, false);
    runs_and_crashes(cx);
    // What the first one was answered comes last.
    run.backend.release_content_failed_after(1);
    cx.run_until_parked();
    run.backend.release_content_failed_after(0);
    cx.run_until_parked();
    assert!(!run.has(cx, "바꾼 것 되돌리기"));
}

/// A server that crashed after its contents were changed, with the offer.
fn crashed_after_a_change(cx: &mut TestAppContext) -> Run {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_content_failed_after(OAK, true);
    let run = launch(cx, backend);
    let crashed = RunState::Crashed {
        code: Some(1),
        report: None,
    };
    run.backend.set_state(OAK, crashed);
    cx.run_until_parked();
    run
}

#[gpui_kit::test]
fn what_cannot_be_taken_back_any_more_is_not_offered_again(cx: &mut TestAppContext) {
    let run = crashed_after_a_change(cx);
    run.backend.fail_content_take_back(Error::NoSuchChange);
    run.click(cx, "바꾼 것 되돌리기");
    assert!(run.shows(cx, "되돌리지 못했습니다"));
    run.answer(cx, "닫기");
    assert!(!run.has(cx, "바꾼 것 되돌리기"));
}

#[gpui_kit::test]
fn a_late_error_of_the_banner_names_its_server(cx: &mut TestAppContext) {
    let run = crashed_after_a_change(cx);
    run.backend.hold_content_changes();
    run.backend
        .fail_content_take_back(Error::Changing(OAK.into()));
    run.click(cx, "바꾼 것 되돌리기");
    run.select(cx, "lab");
    run.backend.release_content_changes();
    cx.run_until_parked();
    assert!(run.shows(cx, "'참나무 마을'에서 되돌리지 못했습니다"));
}

#[gpui_kit::test]
fn nothing_stands_before_on_or_off_where_nothing_is_said(cx: &mut TestAppContext) {
    let mut bare = own("plugins/bare.jar", "Bare");
    bare.from = From::Modrinth {
        project: "bare".to_string(),
        slug: "bare".to_string(),
        version: "bare-1".to_string(),
    };
    let backend = DemoBackend::content_mockup();
    backend.set_content(OAK, vec![(Kind::Plugin, bare)]);
    let run = shown(cx, backend);
    assert_eq!(run.description(cx, "Bare"), "켜짐");
}

#[gpui_kit::test]
fn a_press_beside_everything_leaves_the_focus_in_the_list(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.click(cx, "데이터팩");
    run.tab_to(cx, "데이터팩 목록");

    // Between the tabs and the button beside them, where nothing is.
    run.step(cx, |window, cx| {
        let put = window.find_by_label("파일 넣기").bounds();
        let position = point(put.left() - px(20.), put.center().y);
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        let down = MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        };
        window.dispatch_event(PlatformInput::MouseDown(down), cx);
        let up = MouseUpEvent {
            button,
            position,
            modifiers,
            click_count: 1,
        };
        window.dispatch_event(PlatformInput::MouseUp(up), cx);
    });
    assert!(run.focused(cx, "데이터팩 목록"));
}

// The window for the user's own files, and dropping them

/// Lets go of these on what has this name, as Explorer does.
fn drop_on(run: &Run, cx: &mut TestAppContext, on: &str, names: &[&str]) {
    let paths = names
        .iter()
        .map(|name| PathBuf::from(format!(r"D:\받은 것\{name}")))
        .collect();
    let paths = ExternalPaths(paths);
    // Each is its own message of Windows, with frames in between.
    let position = run.step(cx, |window, cx| {
        let position = window.find_by_label(on).bounds().center();
        let entered = FileDropEvent::Entered { position, paths };
        window.dispatch_event(entered.to_platform_input(), cx);
        position
    });
    run.step(cx, |window, cx| {
        let submit = FileDropEvent::Submit { position };
        window.dispatch_event(submit.to_platform_input(), cx);
    });
}

/// The mockup, of which the owner was told already what their files are.
fn known_owner(cx: &mut TestAppContext) -> Run {
    let backend = DemoBackend::content_mockup();
    backend.set_warned(OAK);
    shown(cx, backend)
}

/// What a jar that nothing is known of is taken for.
fn looked(name: &str, kinds: Vec<Kind>) -> Looked {
    Looked {
        from: PathBuf::new(),
        name: name.to_string(),
        title: name.to_string(),
        version: None,
        kinds,
        known: None,
        has: None,
        fits: true,
        page: None,
        curseforge: false,
        sha512: None,
        has_sha512: None,
        facts: Facts::default(),
        coming: None,
    }
}

// Finding on Modrinth

/// The mockup with the finding of plugins in front.
fn finding(cx: &mut TestAppContext) -> Run {
    finding_with(cx, DemoBackend::content_mockup())
}

fn finding_with(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    let run = shown(cx, backend);
    run.click(cx, "플러그인 찾기");
    run
}

/// One result of a search, with nothing but what tells it from the others.
fn hit(title: &str, icon: Option<&str>) -> Found {
    Found {
        project: title.to_lowercase(),
        slug: title.to_lowercase(),
        title: title.to_string(),
        author: "someone".to_string(),
        description: "하는 일".to_string(),
        categories: Vec::new(),
        loaders: Vec::new(),
        games: Vec::new(),
        downloads: 12,
        modified: SystemTime::now(),
        icon: icon.map(str::to_string),
    }
}

impl Run {
    fn type_into(&self, cx: &mut TestAppContext, field: &str, text: &str) {
        self.step(cx, |window, cx| {
            let id = window.find_by_label(field).path().last().unwrap().clone();
            window.click(id, cx);
            window.press("ctrl-a", cx);
            window.input(text, cx);
        });
    }

    fn worlds_tab(&self, cx: &mut TestAppContext) {
        self.click(cx, "월드");
    }

    fn count_of(&self, matching: impl Fn(&Call) -> bool) -> usize {
        let calls = self.backend.calls();
        calls.iter().filter(|call| matching(call)).count()
    }

    fn put_worlds(&self) -> Vec<String> {
        let calls = self.backend.calls().into_iter();
        calls
            .filter_map(|call| match call {
                Call::PutWorld(_, name) => Some(name),
                _ => None,
            })
            .collect()
    }

    fn used_worlds(&self) -> Vec<(String, bool)> {
        let calls = self.backend.calls().into_iter();
        calls
            .filter_map(|call| match call {
                Call::UseWorld(_, name, may_stop) => Some((name, may_stop)),
                _ => None,
            })
            .collect()
    }

    fn type_text(&self, cx: &mut TestAppContext, text: &str) {
        self.step(cx, |window, cx| window.input(text, cx));
    }

    fn wait(&self, cx: &mut TestAppContext, time: Duration) {
        cx.executor().advance_clock(time);
        cx.run_until_parked();
    }

    fn searches(&self) -> Vec<Query> {
        self.backend.content_searches()
    }

    fn searched(&self) -> Query {
        self.searches().pop().expect("nothing was searched")
    }
}

#[gpui_kit::test]
fn files_that_are_dropped_go_to_their_tabs_in_one_change(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_warned(OAK);
    // A server that is off takes them at once, so that the tabs count them.
    backend.set_state(OAK, RunState::Stopped);
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["new.jar", "pack.zip"]);
    assert_eq!(run.changes(), [["put new.jar", "put pack.zip"]]);
    assert!(run.shows(cx, "2개를 넣었습니다"));
    assert!(run.has(cx, "되돌리기"));
    // Each went to its own tab.
    assert_eq!(run.description(cx, "플러그인"), "10개");
    assert_eq!(run.description(cx, "데이터팩"), "3개");
}

#[gpui_kit::test]
fn what_is_of_another_tab_is_shown_there(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    drop_on(&run, cx, "플러그인 목록", &["pack.zip"]);
    assert_eq!(run.changes(), [["put pack.zip"]]);
    assert!(run.has(cx, "데이터팩 목록"));
    assert!(run.shows(cx, "pack를 넣었습니다"));
}

#[gpui_kit::test]
fn files_are_chosen_with_the_buttons_of_the_window(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.click(cx, "파일 넣기");
    assert!(run.shows(cx, "플러그인 파일 넣기"));
    assert!(run.shows(cx, "파일을 여기에 놓으세요"));
    run.click(cx, "파일 고르기");
    cx.simulate_path_prompt_response(|options: &PathPromptOptions| {
        assert!(options.files && options.multiple && !options.directories);
        Some(vec![PathBuf::from(r"D:\받은 것\new.jar")])
    });
    cx.run_until_parked();
    assert_eq!(run.changes(), [["put new.jar"]]);
    // The window has done what it was for.
    assert!(!run.shows(cx, "플러그인 파일 넣기"));
}

#[gpui_kit::test]
fn a_folder_is_not_taken_as_a_data_pack(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.click(cx, "데이터팩");
    run.click(cx, "파일 넣기");
    assert!(!run.has(cx, "폴더 고르기"));
    run.answer(cx, "닫기");

    run.backend.set_folders(&["지형"]);
    drop_on(&run, cx, "데이터팩 목록", &["지형"]);
    assert!(run.shows(cx, "지형: 모드, 플러그인, 데이터팩이 아닙니다."));
    assert!(run.shows(cx, "jar나 zip 파일을 고르세요."));
    assert!(run.changes().is_empty());
    assert_eq!(run.count_of(|call| matches!(call, Call::LookAt(..))), 0);
}

/// What a jar of a plugin that calls itself `called` is taken for.
fn plugin_called(name: &str, called: &str) -> Looked {
    Looked {
        title: called.to_string(),
        facts: Facts {
            name: Some(called.to_string()),
            ..Facts::default()
        },
        ..looked(name, vec![Kind::Plugin])
    }
}

#[gpui_kit::test]
fn of_two_files_of_one_plugin_the_later_is_asked_about_as_one_that_replaces(
    cx: &mut TestAppContext,
) {
    for replaces in [true, false] {
        let run = known_owner(cx);
        run.backend
            .set_looked("v1.jar", plugin_called("v1.jar", "Vein"));
        run.backend
            .set_looked("v2.jar", plugin_called("v2.jar", "vein"));
        drop_on(&run, cx, "플러그인 목록", &["v1.jar", "v2.jar"]);
        assert!(run.shows(cx, "Vein을 바꿀까요?"));
        run.answer(cx, if replaces { "바꾸기" } else { "취소" });
        let put = if replaces { "put v2.jar" } else { "put v1.jar" };
        assert_eq!(run.changes(), [[put]], "replaces: {replaces}");
    }
}

#[gpui_kit::test]
fn one_that_waits_to_be_put_in_is_asked_about_as_one_that_is_there(cx: &mut TestAppContext) {
    for replaces in [true, false] {
        let run = known_owner(cx);
        let coming = Looked {
            coming: Some("a.jar".to_string()),
            ..looked("b.jar", vec![Kind::Plugin])
        };
        run.backend.set_looked("b.jar", coming);
        drop_on(&run, cx, "플러그인 목록", &["b.jar"]);
        assert!(run.shows(cx, "a.jar를 바꿀까요?"));
        run.answer(cx, if replaces { "바꾸기" } else { "취소" });
        assert_eq!(run.changes().len(), usize::from(replaces));
    }
}

#[gpui_kit::test]
fn a_file_that_is_another_by_then_is_looked_at_anew(cx: &mut TestAppContext) {
    // Once, and not for ever where it is another again.
    for again in [false, true] {
        let run = known_owner(cx);
        let changed = || Error::Changed {
            name: "new.jar".to_string(),
        };
        run.backend.fail_content_change(changed());
        if again {
            run.backend.fail_content_change(changed());
        }
        drop_on(&run, cx, "플러그인 목록", &["new.jar"]);
        assert_eq!(run.changes(), [["put new.jar"], ["put new.jar"]]);
        assert_eq!(run.count_of(|call| matches!(call, Call::LookAt(..))), 2);
        assert_eq!(run.shows(cx, "넣지 못했습니다"), again, "again: {again}");
    }
}

/// A server that is off, so that what is asked for is done or left at once.
fn stopped(cx: &mut TestAppContext) -> Run {
    let backend = DemoBackend::content_mockup();
    backend.set_warned(OAK);
    backend.set_state(OAK, RunState::Stopped);
    shown(cx, backend)
}

/// The next change leaves these, which are told of by name.
fn leave(run: &Run, names: &[&str]) {
    let left = names.iter().map(|name| Left {
        title: name.to_string(),
        why: Why::NoRecycleBin,
    });
    let at = names
        .iter()
        .map(|name| ItemId::stand_in(&format!("plugins/{name}")));
    run.backend
        .leave_of_content_change(left.collect(), at.collect());
}

#[gpui_kit::test]
fn what_was_left_is_not_told_as_done(cx: &mut TestAppContext) {
    // All of it, and then one of two.
    let run = stopped(cx);
    leave(&run, &["new.jar"]);
    drop_on(&run, cx, "플러그인 목록", &["new.jar"]);
    assert!(run.shows(cx, "이 드라이브에는 휴지통이 없습니다."));
    assert!(!run.shows(cx, "new를 넣었습니다"));
    assert!(!run.has(cx, "되돌리기"));

    let run = stopped(cx);
    leave(&run, &["b.jar"]);
    drop_on(&run, cx, "플러그인 목록", &["a.jar", "b.jar"]);
    assert!(run.shows(cx, "a를 넣었습니다"));
    assert!(run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn what_could_not_be_taken_out_is_not_told_as_taken_out(cx: &mut TestAppContext) {
    let run = stopped(cx);
    let at = ItemId::stand_in("plugins/worldedit-7.4.0.jar");
    let left = Left {
        title: "WorldEdit".to_string(),
        why: Why::NoRecycleBin,
    };
    run.backend.leave_of_content_change(vec![left], vec![at]);
    run.click(cx, "WorldEdit 메뉴");
    run.click(cx, "빼기");
    assert_eq!(run.changes(), [["out WorldEdit"]]);
    assert!(!run.shows(cx, "WorldEdit를 휴지통으로 보냈습니다"));
    assert!(!run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn a_file_that_came_and_was_left_stays_among_what_was_found(cx: &mut TestAppContext) {
    let run = stopped(cx);
    run.click(cx, "플러그인 찾기");
    run.click(cx, "CurseForge");
    run.click(cx, "CurseForge 열기");
    run.came(cx, &["a.jar"]);
    leave(&run, &["a.jar"]);
    run.click(cx, "a.jar 넣기");
    assert_eq!(run.changes(), [["put a.jar"]]);
    run.answer(cx, "닫기");
    assert!(run.has(cx, "a.jar 넣기"));
    assert!(!run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn what_is_picked_after_the_server_was_left_goes_nowhere(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.click(cx, "파일 넣기");
    run.click(cx, "파일 고르기");
    run.select(cx, "lab");
    cx.simulate_path_prompt_response(|_: &PathPromptOptions| {
        Some(vec![PathBuf::from(r"D:\받은 것\new.jar")])
    });
    cx.run_until_parked();
    assert!(!run.shows(cx, "플러그인 파일 넣기"));
    assert!(run.changes().is_empty());
}

#[gpui_kit::test]
fn an_address_that_is_not_https_cannot_be_sent(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.click(cx, "파일 넣기");
    assert!(run.disabled(cx, "받기"));
    for address in ["http://example.com/a.jar", "example.com/a.jar", "https://"] {
        run.type_into(cx, "다운로드 주소로 넣기", address);
        assert!(run.disabled(cx, "받기"), "{address}");
        // Nor with Enter.
        run.press(cx, "enter");
    }
    assert_eq!(run.count_of(|call| matches!(call, Call::LookAt(..))), 0);

    run.type_into(cx, "다운로드 주소로 넣기", "https://example.com/a.jar");
    assert!(!run.disabled(cx, "받기"));
    run.click(cx, "받기");
    let asked = Call::LookAt(OAK.to_string(), "https://example.com/a.jar".to_string());
    assert_eq!(run.count(&asked), 1);
    assert_eq!(run.changes(), [["put a.jar"]]);
}

#[gpui_kit::test]
fn closing_the_window_cancels_the_download(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.backend.hold_looks();
    run.click(cx, "파일 넣기");
    run.type_into(cx, "다운로드 주소로 넣기", "https://example.com/a.jar");
    run.click(cx, "받기");
    assert!(run.shows(cx, "받는 중"));
    assert_eq!(run.backend.downloads_cancelled(), [false]);

    run.answer(cx, "닫기");
    assert_eq!(run.backend.downloads_cancelled(), [true]);
    run.backend.release_looks();
    cx.run_until_parked();
    assert!(run.changes().is_empty());
}

#[gpui_kit::test]
fn the_download_can_be_given_up_in_its_window(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.backend.hold_looks();
    run.click(cx, "파일 넣기");
    run.type_into(cx, "다운로드 주소로 넣기", "https://example.com/a.jar");
    run.click(cx, "받기");

    run.click(cx, "받기 취소");
    assert_eq!(run.backend.downloads_cancelled(), [true]);
    // The window stays, to try again.
    assert!(run.shows(cx, "플러그인 파일 넣기"));
    assert!(run.has(cx, "받기"));
    assert!(run.changes().is_empty());
}

#[gpui_kit::test]
fn a_download_that_failed_is_said_in_its_window(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.backend.fail_look(Error::BadAddress);
    run.click(cx, "파일 넣기");
    run.type_into(cx, "다운로드 주소로 넣기", "https://example.com/a.jar");
    run.click(cx, "받기");
    assert!(run.shows(cx, "받을 수 없는 주소입니다."));
    assert!(run.shows(cx, "플러그인 파일 넣기"));
}

#[gpui_kit::test]
fn the_first_own_file_warns_once(cx: &mut TestAppContext) {
    let run = contents(cx);
    drop_on(&run, cx, "플러그인 목록", &["a.jar", "b.jar"]);
    assert!(run.shows(cx, "a를 넣을까요?"));
    assert!(run.shows(
        cx,
        "서버에서 실행되는 프로그램입니다. 믿을 수 있는 것만 넣으세요."
    ));
    run.answer(cx, "넣기");
    // Told once: the second one of the same drop goes in without a word.
    assert_eq!(run.changes(), [["put a.jar", "put b.jar"]]);
    assert_eq!(run.count(&Call::Warned(OAK.to_string())), 1);

    drop_on(&run, cx, "플러그인 목록", &["c.jar"]);
    assert_eq!(run.changes().len(), 2);
}

#[gpui_kit::test]
fn a_warning_that_is_turned_down_puts_nothing_in_and_is_given_again(cx: &mut TestAppContext) {
    let run = contents(cx);
    drop_on(&run, cx, "플러그인 목록", &["a.jar"]);
    run.click(cx, "취소");
    assert!(run.changes().is_empty());
    assert_eq!(run.count(&Call::Warned(OAK.to_string())), 0);
    drop_on(&run, cx, "플러그인 목록", &["a.jar"]);
    assert!(run.shows(cx, "a를 넣을까요?"));
}

#[gpui_kit::test]
fn one_of_modrinth_is_not_warned_about(cx: &mut TestAppContext) {
    let run = contents(cx);
    let mut known = looked("a.jar", vec![Kind::Plugin]);
    known.known = Some(mcsm_core::content::modrinth::Version {
        id: "v".to_string(),
        project: "p".to_string(),
        number: "1".to_string(),
        channel: mcsm_core::content::modrinth::Channel::Release,
        published: SystemTime::UNIX_EPOCH,
        games: Vec::new(),
        loaders: Vec::new(),
        environment: None,
        needs: Vec::new(),
        files: Vec::new(),
    });
    run.backend.set_looked("a.jar", known);
    drop_on(&run, cx, "플러그인 목록", &["a.jar"]);
    assert_eq!(run.changes(), [["put a.jar"]]);
}

#[gpui_kit::test]
fn what_is_there_already_is_asked_about_one_question_at_a_time(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    for (file, there) in [("lp.jar", "luckperms-5.5.2"), ("we.jar", "worldedit-7.4.0")] {
        let mut same = looked(file, vec![Kind::Plugin]);
        same.has = Some(ItemId::stand_in(&format!("plugins/{there}.jar")));
        run.backend.set_looked(file, same);
    }
    drop_on(&run, cx, "플러그인 목록", &["lp.jar", "we.jar"]);
    assert!(run.shows(cx, "LuckPerms를 바꿀까요?"));
    assert!(!run.shows(cx, "WorldEdit를 바꿀까요?"));
    assert!(run.changes().is_empty());
    run.answer(cx, "바꾸기");
    assert!(run.shows(cx, "WorldEdit를 바꿀까요?"));
    run.answer(cx, "바꾸기");
    assert_eq!(
        run.changes(),
        [["put lp.jar over LuckPerms", "put we.jar over WorldEdit"]]
    );
}

#[gpui_kit::test]
fn a_replacement_that_is_turned_down_leaves_the_others(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    let mut same = looked("lp.jar", vec![Kind::Plugin]);
    same.has = Some(ItemId::stand_in("plugins/luckperms-5.5.2.jar"));
    run.backend.set_looked("lp.jar", same);
    drop_on(&run, cx, "플러그인 목록", &["lp.jar", "new.jar"]);
    run.click(cx, "취소");
    assert_eq!(run.changes(), [["put new.jar"]]);
}

#[gpui_kit::test]
fn what_cannot_be_told_is_asked_about(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup().with_server_kind(
        "arc",
        "아크",
        ServerKind::Arclight,
        "1.21.1",
    );
    backend.set_warned("arc");
    backend.set_looked("a.jar", looked("a.jar", Vec::new()));
    let run = launch(cx, backend);
    run.select(cx, "arc");
    run.click(cx, "콘텐츠");
    drop_on(&run, cx, "모드가 없습니다", &["a.jar"]);
    assert!(run.shows(cx, "어디에 넣을까요?"));
    assert!(run.shows(cx, "a.jar"));
    // A jar is no data pack.
    assert!(!run.has(cx, "데이터팩에 넣기"));
    run.answer(cx, "플러그인에 넣기");
    assert_eq!(run.changes(), [["put a.jar"]]);
    assert!(run.has(cx, "플러그인 목록"));
}

#[gpui_kit::test]
fn what_the_list_does_not_have_yet_is_asked_about_and_replaced(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    // Put there in Explorer since the list was read.
    let mut same = looked("lp.jar", vec![Kind::Plugin]);
    same.title = "LuckPerms".to_string();
    same.has = Some(ItemId::stand_in("plugins/by-hand.jar"));
    run.backend.set_looked("lp.jar", same);
    drop_on(&run, cx, "플러그인 목록", &["lp.jar"]);
    assert!(run.shows(cx, "LuckPerms를 바꿀까요?"));
    assert!(run.changes().is_empty());
    run.answer(cx, "바꾸기");
    assert_eq!(run.changes(), [["put lp.jar over plugins/by-hand.jar"]]);
}

#[gpui_kit::test]
fn what_is_not_listed_and_cannot_be_told_is_asked_where_and_then_replaced(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup().with_server_kind(
        "arc",
        "아크",
        ServerKind::Arclight,
        "1.21.1",
    );
    backend.set_warned("arc");
    let mut same = looked("a.jar", Vec::new());
    same.has = Some(ItemId::stand_in("plugins/by-hand.jar"));
    backend.set_looked("a.jar", same);
    let run = launch(cx, backend);
    run.select(cx, "arc");
    run.click(cx, "콘텐츠");
    drop_on(&run, cx, "모드가 없습니다", &["a.jar"]);
    run.answer(cx, "플러그인에 넣기");
    assert!(run.shows(cx, "a.jar를 바꿀까요?"));
    run.answer(cx, "바꾸기");
    assert_eq!(run.changes(), [["put a.jar over plugins/by-hand.jar"]]);
}

#[gpui_kit::test]
fn choosing_another_tab_gives_up_the_look_at_files(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.backend.hold_looks();
    drop_on(&run, cx, "플러그인 목록", &["a.jar"]);
    assert!(run.shows(cx, "파일을 확인하는 중"));
    run.click(cx, "데이터팩");
    assert!(!run.shows(cx, "파일을 확인하는 중"));
    // Also back on the tab before the answer is there, nothing comes of it.
    run.click(cx, "플러그인");
    run.backend.release_looks();
    cx.run_until_parked();
    assert!(run.changes().is_empty());
    run.click(cx, "Chunky 켜기");
    assert_eq!(run.changes(), [["on Chunky"]]);
}

#[gpui_kit::test]
fn a_small_download_is_said_in_its_own_size(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.backend.hold_looks();
    run.backend.set_download_bytes(200 * 1024, 900 * 1024);
    run.click(cx, "파일 넣기");
    run.type_into(cx, "다운로드 주소로 넣기", "https://example.com/a.jar");
    run.click(cx, "받기");
    assert!(run.shows(cx, "받는 중, 200 KB / 900 KB"));
}

#[gpui_kit::test]
fn what_runs_nowhere_here_is_not_offered_a_tab(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    let mut shader = looked("shader.zip", Vec::new());
    shader.fits = false;
    run.backend.set_looked("shader.zip", shader);
    // A mod for Paper, which has no tab for it.
    run.backend
        .set_looked("sodium.jar", looked("sodium.jar", vec![Kind::Mod]));
    drop_on(&run, cx, "플러그인 목록", &["shader.zip", "sodium.jar"]);
    assert!(run.changes().is_empty());
    assert!(run.shows(cx, "넣지 못했습니다"));
    assert!(run.shows(cx, "shader.zip: 이 서버에 맞지 않습니다."));
    assert!(run.shows(cx, "sodium.jar: 이 서버에 맞지 않습니다."));
    assert!(!run.shows(cx, "어디에 넣을까요?"));
}

#[gpui_kit::test]
fn what_may_not_run_is_asked_about_before_it_goes_in(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    let mut old = looked("old.jar", vec![Kind::Plugin]);
    old.fits = false;
    run.backend.set_looked("old.jar", old);
    drop_on(&run, cx, "플러그인 목록", &["old.jar"]);
    assert!(run.shows(cx, "old.jar를 넣을까요?"));
    assert!(run.shows(cx, "이 서버에서 켜지지 않을 수 있습니다."));
    run.answer(cx, "넣기");
    assert_eq!(run.changes(), [["put old.jar"]]);
}

#[gpui_kit::test]
fn a_file_that_cannot_be_read_is_told_and_the_others_go_in(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.backend.fail_look(Error::NotContent);
    drop_on(&run, cx, "플러그인 목록", &["bad.jar", "new.jar"]);
    assert_eq!(run.changes(), [["put new.jar"]]);
    assert!(run.shows(cx, "bad.jar: 모드, 플러그인, 데이터팩이 아닙니다."));
}

#[gpui_kit::test]
fn a_late_answer_about_a_file_is_dropped(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.backend.hold_looks();
    drop_on(&run, cx, "플러그인 목록", &["a.jar"]);
    assert!(run.shows(cx, "파일을 확인하는 중"));
    run.select(cx, "lab");
    run.backend.release_looks();
    cx.run_until_parked();
    assert!(run.changes().is_empty());
    assert!(!run.shows(cx, "파일을 확인하는 중"));
}

#[gpui_kit::test]
fn the_look_at_files_can_be_given_up(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.backend.hold_looks();
    drop_on(&run, cx, "플러그인 목록", &["a.jar"]);
    run.click(cx, "파일 확인 취소");
    run.backend.release_looks();
    cx.run_until_parked();
    assert!(run.changes().is_empty());
    assert!(!run.shows(cx, "파일을 확인하는 중"));
    // The page can be changed again.
    run.click(cx, "Chunky 켜기");
    assert_eq!(run.changes(), [["on Chunky"]]);
}

// The worlds

#[gpui_kit::test]
fn the_worlds_stand_in_their_tab_with_the_one_in_use_first(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.worlds_tab(cx);
    assert!(run.shows(cx, "쓰는 중"));
    assert!(run.shows(cx, "1.9 GB"));
    assert!(run.shows(cx, "212 MB"));
    assert!(run.has(cx, "하늘섬 월드로 바꾸기"));
    assert!(!run.has(cx, "world 월드로 바꾸기"));
    assert!(run.has(cx, "월드 넣기"));
    assert!(!run.has(cx, "파일 넣기"));
}

#[gpui_kit::test]
fn the_size_of_a_world_comes_once_it_is_counted(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.hold_world_sizes();
    let run = shown(cx, backend);
    run.worlds_tab(cx);
    assert!(run.has(cx, "하늘섬 월드로 바꾸기"));
    assert!(!run.shows(cx, "212 MB"));
    run.backend.release_world_sizes();
    cx.run_until_parked();
    assert!(run.shows(cx, "212 MB"));
}

#[gpui_kit::test]
fn a_world_is_changed_with_the_button_that_says_that_it_stops(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.worlds_tab(cx);
    run.click(cx, "하늘섬 월드로 바꾸기");
    assert!(run.shows(cx, "'하늘섬' 월드로 바꿀까요?"));
    assert!(run.shows(cx, "지금 월드는 먼저 백업합니다."));
    assert!(!run.has(cx, "바꾸기"));
    run.answer(cx, "끄고 바꾸기");
    assert_eq!(run.used_worlds(), [("하늘섬".to_string(), true)]);
    assert!(run.shows(cx, "'하늘섬' 월드로 바꿨습니다"));
    assert!(!run.has(cx, "되돌리기"));
    assert!(run.has(cx, "world 월드로 바꾸기"));
}

#[gpui_kit::test]
fn a_change_of_the_world_stops_only_the_run_that_was_shown(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.worlds_tab(cx);
    run.click(cx, "하늘섬 월드로 바꾸기");
    run.backend.hold_world_uses();
    run.answer(cx, "끄고 바꾸기");
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Running { since });
    cx.run_until_parked();
    run.backend.release_world_uses();
    cx.run_until_parked();
    assert!(run.shows(cx, "'하늘섬' 월드로 바꿀까요?"));
    assert!(!run.shows(cx, "'하늘섬' 월드로 바꿨습니다"));
    run.answer(cx, "끄고 바꾸기");
    assert!(run.shows(cx, "'하늘섬' 월드로 바꿨습니다"));
    let leaves = run.backend.leaves_to_stop();
    assert!(
        matches!(leaves[..], [MayStop::Run(first), MayStop::Run(then)] if first != then),
        "{leaves:?}"
    );
}

#[gpui_kit::test]
fn a_world_refused_for_a_server_that_came_on_is_asked_about_anew(cx: &mut TestAppContext) {
    let question = "'하늘섬' 월드로 바꿀까요?";
    let not_used = "월드를 바꾸지 못했습니다";
    let refused = |cx: &mut TestAppContext| {
        let backend = DemoBackend::content_mockup();
        backend.set_state(OAK, RunState::Stopped);
        let run = shown(cx, backend);
        run.worlds_tab(cx);
        run.click(cx, "하늘섬 월드로 바꾸기");
        run.backend.hold_world_uses();
        run.backend
            .fail_world_use(Error::AlreadyRunning(OAK.to_string()));
        run.answer(cx, "바꾸기");
        assert!(!run.shows(cx, question));
        run
    };
    let run = refused(cx);
    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Running { since });
    run.backend.release_world_uses();
    cx.run_until_parked();
    assert!(run.shows(cx, question));
    assert!(!run.shows(cx, not_used));
    run.answer(cx, "끄고 바꾸기");
    assert!(run.shows(cx, "'하늘섬' 월드로 바꿨습니다"));

    // The user turns to another page as the refusal comes: it is told.
    let run = refused(cx);
    let _turns = cx.update(|cx| {
        cx.observe(&run.model, |model, cx| {
            model.update(cx, |model, cx| {
                if model.page() == Page::Content {
                    model.open(Page::Overview, cx);
                }
            });
        })
    });
    run.backend.release_world_uses();
    cx.run_until_parked();
    assert!(!run.shows(cx, question));
    assert!(run.shows(cx, not_used));

    // The window is gone by then.
    let run = refused(cx);
    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Running { since });
    cx.run_until_parked();
    common::to_the_tray(&run.model, cx);
    run.backend.release_world_uses();
    cx.run_until_parked();
    assert_eq!(common::told(&run.model, cx), [not_used]);
}

#[gpui_kit::test]
fn a_server_that_is_off_has_its_world_changed_with_a_plain_button(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    let run = shown(cx, backend);
    run.worlds_tab(cx);
    run.click(cx, "하늘섬 월드로 바꾸기");
    run.answer(cx, "바꾸기");
    assert_eq!(run.used_worlds(), [("하늘섬".to_string(), false)]);
}

#[gpui_kit::test]
fn the_button_follows_a_server_that_starts_meanwhile(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    let run = shown(cx, backend);
    run.worlds_tab(cx);
    run.click(cx, "하늘섬 월드로 바꾸기");
    run.backend.set_state(
        OAK,
        RunState::Running {
            since: SystemTime::now(),
        },
    );
    cx.run_until_parked();
    assert!(run.has(cx, "끄고 바꾸기"));
}

#[gpui_kit::test]
fn a_newer_world_says_that_it_may_not_open(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.worlds_tab(cx);
    run.click(cx, "하늘섬 월드로 바꾸기");
    assert!(!run.shows(cx, "월드가 열리지 않을 수 있습니다."));
    run.click(cx, "취소");

    run.backend.set_newer_games(&["26.4.1"]);
    run.click(cx, "하늘섬 월드로 바꾸기");
    assert!(run.shows(cx, "월드가 열리지 않을 수 있습니다."));
}

#[gpui_kit::test]
fn a_world_is_asked_about_once_however_often_the_button_is_pressed(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.worlds_tab(cx);
    run.backend.hold_newer_games();
    run.click(cx, "하늘섬 월드로 바꾸기");
    run.click(cx, "하늘섬 월드로 바꾸기");
    run.backend.release_newer_games();
    cx.run_until_parked();
    run.click(cx, "취소");
    assert!(!run.shows(cx, "'하늘섬' 월드로 바꿀까요?"));
    // And it can be asked again.
    run.click(cx, "하늘섬 월드로 바꾸기");
    assert!(run.shows(cx, "'하늘섬' 월드로 바꿀까요?"));
}

#[gpui_kit::test]
fn a_world_that_is_gone_meanwhile_is_not_asked_about(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.worlds_tab(cx);
    run.backend.hold_newer_games();
    run.click(cx, "하늘섬 월드로 바꾸기");
    run.backend.set_worlds(OAK, Vec::new());
    run.backend.tell_content_changed();
    cx.run_until_parked();
    run.backend.release_newer_games();
    cx.run_until_parked();
    assert!(!run.shows(cx, "'하늘섬' 월드로 바꿀까요?"));
}

#[gpui_kit::test]
fn a_world_that_was_not_changed_is_said(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.worlds_tab(cx);
    run.backend
        .fail_world_use(Error::AlreadyRunning(OAK.to_string()));
    run.click(cx, "하늘섬 월드로 바꾸기");
    run.answer(cx, "끄고 바꾸기");
    assert!(run.shows(cx, "월드를 바꾸지 못했습니다"));
    assert!(run.shows(cx, "서버가 켜져 있습니다."));
}

#[gpui_kit::test]
fn the_world_in_use_has_no_delete(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.worlds_tab(cx);
    run.click(cx, "world 메뉴");
    assert!(run.has(cx, "탐색기로 열기"));
    assert!(!run.has(cx, "삭제"));
    run.press(cx, "escape");

    run.click(cx, "하늘섬 메뉴");
    run.click(cx, "삭제");
    assert!(run.shows(cx, "'하늘섬' 월드를 휴지통으로 보낼까요?"));
    assert_eq!(run.count_of(|call| matches!(call, Call::TrashWorld(..))), 0);
    // It can be had back: the button is the blue one, not that of a loss.
    assert!(run.step(cx, |window, _| common::is_blue(window, "휴지통으로 보내기")));
    run.answer(cx, "휴지통으로 보내기");
    let trashed = Call::TrashWorld(OAK.to_string(), "하늘섬".to_string());
    assert_eq!(run.count(&trashed), 1);
    assert!(run.shows(cx, "'하늘섬' 월드를 휴지통으로 보냈습니다"));
    assert!(!run.has(cx, "하늘섬 월드로 바꾸기"));
    assert!(!run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn a_dropped_folder_that_is_a_world_is_put_with_the_worlds(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_folders(&["섬"]);
    backend.set_found_worlds("섬", &[("섬", 88 * 1024 * 1024)]);
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["섬"]);
    assert_eq!(run.put_worlds(), ["섬"]);
    assert!(run.changes().is_empty());
    assert!(run.has(cx, "섬 월드로 바꾸기"));
    assert!(run.shows(cx, "'섬' 월드를 넣었습니다"));
    assert!(!run.has(cx, "되돌리기"));
    // A world is no program.
    assert!(!run.shows(cx, "섬을 넣을까요?"));
}

#[gpui_kit::test]
fn a_zip_with_two_worlds_asks_which(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_found_worlds("maps.zip", &[("첫째", 1024), ("둘째", 2048)]);
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["maps.zip"]);
    assert!(run.shows(cx, "어느 월드를 넣을까요?"));
    assert!(run.shows(cx, "maps.zip"));
    assert!(run.put_worlds().is_empty());
    run.click(cx, "둘째");
    run.answer(cx, "넣기");
    assert_eq!(run.put_worlds(), ["둘째"]);
}

#[gpui_kit::test]
fn a_world_that_was_not_put_in_is_said(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_found_worlds("map.zip", &[("섬", 1024)]);
    backend.fail_world_put(Error::DiskFull { need: None });
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["map.zip"]);
    assert!(run.shows(cx, "월드를 넣지 못했습니다"));
    assert!(run.shows(cx, "디스크에 공간이 부족합니다."));
}

#[gpui_kit::test]
fn a_zip_that_is_refused_as_a_world_is_not_taken_for_a_data_pack(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_warned(OAK);
    backend.fail_worlds_in("map.zip", Error::BadName("..".to_string()));
    backend.set_looked("map.zip", looked("map.zip", Vec::new()));
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["map.zip"]);
    assert!(run.changes().is_empty());
    assert!(!run.shows(cx, "어디에 넣을까요?"));
    assert!(run.shows(cx, "넣지 못했습니다"));
}

#[gpui_kit::test]
fn a_world_put_as_it_is_says_so(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_found_worlds("map.zip", &[("섬", 1024)]);
    backend.set_put_as_it_is(WorldWhy::UnknownVersion);
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["map.zip"]);
    assert!(run.shows(cx, "'섬' 월드를 있는 그대로 넣었습니다"));
    assert!(run.shows(cx, "네더와 엔드를 찾지 못할 수 있습니다."));
}

#[gpui_kit::test]
fn a_world_being_put_in_is_among_the_downloads_and_can_be_cancelled(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_found_worlds("map.zip", &[("섬", 88 * 1024 * 1024)]);
    backend.hold_world_puts();
    // The mockup is downloading something else, which the button would tell of.
    backend.set_jobs(Vec::new());
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["map.zip"]);
    run.click(cx, "다운로드, 월드 넣는 중");
    assert!(run.shows(cx, "넣는 중, 44 / 88 MB"));
    run.click(cx, "참나무 마을 월드 넣기 취소");
    assert!(!run.shows(cx, "넣는 중, 44 / 88 MB"));
    run.backend.release_world_puts();
    cx.run_until_parked();
    assert!(!run.shows(cx, "월드를 넣지 못했습니다"));
    run.press(cx, "escape");
    run.worlds_tab(cx);
    assert!(!run.has(cx, "섬 월드로 바꾸기"));
}

#[gpui_kit::test]
fn the_app_ends_only_once_a_world_is_put_in(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_found_worlds("map.zip", &[("섬", 1024)]);
    backend.hold_world_puts();
    backend.set_jobs(Vec::new());
    backend.set_state(OAK, RunState::Stopped);
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["map.zip"]);
    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0);
    assert!(run.shows(cx, "월드를 넣는 중"));
    run.backend.release_world_puts();
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn the_app_ends_only_once_a_cancelled_world_put_has_come_back(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_found_worlds("map.zip", &[("섬", 88 * 1024 * 1024)]);
    backend.hold_world_puts();
    backend.set_jobs(Vec::new());
    backend.set_state(OAK, RunState::Stopped);
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["map.zip"]);
    run.click(cx, "다운로드, 월드 넣는 중");
    run.click(cx, "참나무 마을 월드 넣기 취소");
    assert!(!run.shows(cx, "넣는 중, 44 / 88 MB"));
    run.press(cx, "escape");

    // What was copied of it is still being taken away.
    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0);
    run.backend.release_world_puts();
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn what_came_of_a_world_is_told_before_the_app_ends(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_found_worlds("map.zip", &[("섬", 1024)]);
    backend.hold_world_puts();
    backend.fail_world_put(Error::DiskFull { need: None });
    backend.set_jobs(Vec::new());
    backend.set_state(OAK, RunState::Stopped);
    // For the schedules the app goes on without a window.
    backend.set_schedules_keep_app(true);
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["map.zip"]);
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    cx.run_until_parked();
    assert!(cx.read(|cx| run.model.read(cx).window()).is_none());
    run.desktop.log.borrow_mut().clear();

    run.backend.release_world_puts();
    cx.run_until_parked();
    assert_eq!(*run.desktop.log.borrow(), ["World", "quit"]);
}

#[gpui_kit::test]
fn a_world_goes_in_also_when_the_window_is_closed_meanwhile(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_found_worlds("map.zip", &[("섬", 1024)]);
    backend.hold_world_puts();
    backend.set_jobs(Vec::new());
    let run = shown(cx, backend);
    drop_on(&run, cx, "플러그인 목록", &["map.zip"]);
    // With a server running the app goes on without a window.
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| run.model.read(cx).window()).is_none());

    run.backend.release_world_puts();
    cx.run_until_parked();
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    run.worlds_tab(cx);
    assert!(run.shows(cx, "섬"));
}

#[gpui_kit::test]
fn the_worlds_window_takes_folders_and_zips_but_no_address(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_folders(&["섬"]);
    backend.set_found_worlds("섬", &[("섬", 1024)]);
    let run = shown(cx, backend);
    run.worlds_tab(cx);
    run.click(cx, "월드 넣기");
    assert!(run.shows(cx, "월드 폴더나 zip 파일을 여기에 놓으세요"));
    assert!(!run.has(cx, "받기"));
    run.click(cx, "폴더 고르기");
    cx.simulate_path_prompt_response(|options: &PathPromptOptions| {
        assert!(options.directories);
        Some(vec![PathBuf::from(r"D:\받은 것\섬")])
    });
    cx.run_until_parked();
    assert_eq!(run.put_worlds(), ["섬"]);
}

#[gpui_kit::test]
fn files_dropped_on_the_window_for_them_are_put_in(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.click(cx, "파일 넣기");
    drop_on(&run, cx, "파일을 여기에 놓으세요", &["new.jar"]);
    assert_eq!(run.changes(), [["put new.jar"]]);
    assert!(!run.shows(cx, "플러그인 파일 넣기"));
}

#[gpui_kit::test]
fn the_worlds_can_be_used_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.tab_to(cx, "플러그인 목록");
    run.worlds_tab(cx);
    run.tab_to(cx, "월드 목록");
    run.press(cx, "down");
    run.press(cx, "enter");
    // "탐색기로 열기" first, then "삭제".
    run.press(cx, "down");
    run.press(cx, "enter");
    assert!(run.shows(cx, "'하늘섬' 월드를 휴지통으로 보낼까요?"));
    run.press(cx, "escape");
    run.tab_to(cx, "하늘섬 월드로 바꾸기");
    run.press(cx, "enter");
    assert!(run.shows(cx, "'하늘섬' 월드로 바꿀까요?"));
}

#[gpui_kit::test]
fn what_is_typed_is_searched_once_after_a_moment(cx: &mut TestAppContext) {
    let run = finding(cx);
    assert_eq!(run.searches().len(), 1, "what there is, right away");
    assert_eq!(run.searched().text, "");
    assert_eq!(run.searched().sort, Sort::Relevance);
    assert!(run.shows(cx, "4개"));
    assert!(run.has(cx, "BlueMap"));

    let moment = Duration::from_millis(200);
    run.type_text(cx, "chu");
    run.wait(cx, moment);
    run.type_text(cx, "nky");
    run.wait(cx, moment);
    assert_eq!(run.searches().len(), 1, "still typing");
    run.wait(cx, Duration::from_millis(100));
    assert_eq!(run.searches().len(), 2);
    assert_eq!(run.searched().text, "chunky");
    assert!(run.shows(cx, "1개"));
    assert!(!run.has(cx, "BlueMap"));

    run.type_text(cx, "없는 것");
    run.wait(cx, Duration::from_millis(300));
    assert!(run.shows(
        cx,
        "맞는 것이 없습니다. 필터를 줄이거나 다른 이름으로 찾아보세요."
    ));
    run.step(cx, |window, cx| window.click("found-none-clear", cx));
    run.wait(cx, Duration::from_millis(300));
    assert_eq!(run.searched().text, "");
}

#[gpui_kit::test]
fn a_filter_takes_in_or_leaves_out(cx: &mut TestAppContext) {
    let run = finding(cx);
    let fit = run.searched().fit.expect("only what fits");
    assert_eq!((fit.kind, fit.game.as_str()), (Kind::Plugin, "26.4.1"));
    assert!(fit.loaders.contains(&"paper"));
    assert_eq!(run.description(cx, "맞는 것만 보기"), "26.4.1, Paper");
    assert!(!run.has(cx, "cursed"));

    run.click(cx, "월드 생성");
    assert_eq!(run.searched().with, ["worldgen"]);
    assert!(run.checked(cx, "월드 생성"));
    assert!(run.shows(cx, "1개"));

    run.click(cx, "월드 생성 빼고 보기");
    let query = run.searched();
    assert!(query.with.is_empty(), "one or the other");
    assert_eq!(query.without, ["worldgen"]);
    assert!(!run.checked(cx, "월드 생성"));
    assert!(run.shows(cx, "3개"));

    run.click(cx, "월드 생성 빼고 보기");
    assert!(run.searched().without.is_empty());

    run.click(cx, "맞는 것만 보기");
    assert_eq!(run.searched().fit, None);
}

#[gpui_kit::test]
fn what_is_there_already_is_not_offered(cx: &mut TestAppContext) {
    let run = finding(cx);
    assert!(run.disabled(cx, "Chunky 넣음"));
    assert!(!run.has(cx, "Chunky 넣기"));
    assert!(run.has(cx, "BlueMap 넣기"));
}

#[gpui_kit::test]
fn putting_in_says_what_came_along(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    let run = shown(cx, backend);
    run.select(cx, "lab");
    run.click(cx, "모드 찾기");

    run.backend.hold_content_changes();
    run.click(cx, "Farmer’s Delight 넣기");
    assert!(
        run.disabled(cx, "Farmer’s Delight 넣는 중"),
        "it turns there"
    );
    assert!(run.disabled(cx, "Terralith 넣기"), "one change at a time");
    run.backend.release_content_changes();
    cx.run_until_parked();

    assert_eq!(
        run.changes(),
        [["put Farmer’s Delight 최신 버전", "put Cloth Config 20.0"]]
    );
    assert!(run.has(
        cx,
        "Farmer’s Delight와 함께 필요한 Cloth Config도 넣었습니다"
    ));
    assert!(run.disabled(cx, "Farmer’s Delight 넣음"));

    run.click(cx, "되돌리기");
    assert_eq!(run.count(&Call::TakeBackContent("lab".into())), 1);
    assert!(run.has(cx, "Farmer’s Delight 넣기"));
}

#[gpui_kit::test]
fn a_title_that_came_along_twice_is_named_once(cx: &mut TestAppContext) {
    let run = finding(cx);
    let twice = vec!["Vault".to_string(), "Vault".to_string()];
    run.backend
        .set_content_choice(twice, Vec::new(), Vec::new());

    run.click(cx, "BlueMap 넣기");
    assert!(run.has(cx, "BlueMap와 함께 필요한 Vault도 넣었습니다"));
}

#[gpui_kit::test]
fn what_is_put_in_while_the_server_runs_is_there_already(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.click(cx, "BlueMap 넣기");
    assert!(run.has(cx, "BlueMap를 넣었습니다"));
    assert!(run.disabled(cx, "BlueMap 넣음"));

    run.click(cx, "목록으로");
    assert!(run.shows(cx, "바뀐 것 1개는 다시 시작하면 적용됩니다"));
    run.click(cx, "플러그인 찾기");
    assert!(
        run.disabled(cx, "BlueMap 넣음"),
        "it waits, and is not offered"
    );
}

#[gpui_kit::test]
fn what_is_taken_back_does_not_look_like_being_put_in(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.click(cx, "BlueMap 넣기");

    run.backend.hold_content_changes();
    run.click(cx, "되돌리기");
    assert!(!run.has(cx, "BlueMap 넣는 중"));
    assert!(run.disabled(cx, "ViaVersion 넣기"), "one change at a time");
    run.backend.release_content_changes();
    cx.run_until_parked();
    assert!(run.has(cx, "BlueMap 넣기"));
}

#[gpui_kit::test]
fn what_clashes_is_asked_about_first(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.backend.set_content_choice(
        Vec::new(),
        vec![("BlueMap".to_string(), "WorldEdit".to_string())],
        vec![String::new(), String::new()],
    );

    run.click(cx, "BlueMap 넣기");
    assert!(run.changes().is_empty());
    assert!(run.shows(cx, "BlueMap를 넣을까요?"));
    assert!(run.shows(cx, "BlueMap와 WorldEdit는 함께 쓸 수 없습니다."));
    assert!(run.shows(cx, "이 서버에 맞는 것이 없습니다: 2개"));
    run.press(cx, "escape");
    assert!(run.changes().is_empty());
    assert!(run.has(cx, "BlueMap 넣기"));

    run.click(cx, "BlueMap 넣기");
    run.answer(cx, "넣기");
    assert_eq!(run.changes(), [["put BlueMap 최신 버전"]]);
}

#[gpui_kit::test]
fn what_nothing_fits_of_is_told_why(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.backend.set_content_unfit("bluemap");

    run.click(cx, "BlueMap 넣기");
    assert!(run.changes().is_empty());
    assert!(run.shows(cx, "넣지 못했습니다"));
    assert!(run.shows(cx, "이 서버에 맞는 것이 없습니다"));
}

#[gpui_kit::test]
fn a_choice_that_comes_late_is_not_put_into_another_server(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.backend.hold_content_choices();
    run.click(cx, "BlueMap 넣기");
    assert!(run.disabled(cx, "BlueMap 넣는 중"));

    run.select(cx, "lab");
    run.backend.release_content_choices();
    cx.run_until_parked();
    assert!(run.changes().is_empty());
    assert!(run.has(cx, "Lithium 켜기"), "the list of the other server");

    run.select(cx, OAK);
    assert!(run.has(cx, "LuckPerms 켜기"), "the finding is left");
}

#[gpui_kit::test]
fn more_is_fetched_at_the_end_of_the_list(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    let many = (0..45).map(|n| hit(&format!("P{n:02}"), None)).collect();
    backend.set_content_results(Kind::Plugin, many);
    let run = finding_with(cx, backend);
    assert!(run.shows(cx, "45개"));
    assert_eq!(run.searched().offset, 0);

    run.tab_to(cx, "찾은 것");
    run.press(cx, "end");
    assert_eq!(run.searched().offset, 20);
    run.press(cx, "end");
    assert_eq!(run.searched().offset, 40);
    run.press(cx, "end");
    assert_eq!(run.searches().len(), 3, "there is no more");
    assert!(run.has(cx, "P44"));
}

#[gpui_kit::test]
fn the_results_can_be_used_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let run = finding(cx);
    assert!(run.focused(cx, "플러그인 이름으로 찾기"));

    run.tab_to(cx, "찾은 것");
    run.press(cx, "down");
    run.press(cx, "enter");
    assert_eq!(run.changes(), [["put BlueMap 최신 버전"]]);
}

#[gpui_kit::test]
fn the_page_says_when_modrinth_cannot_be_reached_and_tries_again(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_content_offline(true);
    let run = finding_with(cx, backend);
    assert!(run.shows(cx, "Modrinth에 연결할 수 없습니다"));
    assert!(!run.has(cx, "BlueMap"));

    run.backend.set_content_offline(false);
    run.click(cx, "다시 시도");
    assert!(run.has(cx, "BlueMap"));
    assert!(!run.shows(cx, "Modrinth에 연결할 수 없습니다"));
}

#[gpui_kit::test]
fn a_question_too_many_is_asked_once_more_by_itself(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_content_too_many(1);
    let run = finding_with(cx, backend);
    run.wait(cx, Duration::from_secs(5));
    assert_eq!(run.searches().len(), 2);
    assert!(run.has(cx, "BlueMap"));

    run.backend.set_content_too_many(2);
    run.click(cx, "모험");
    run.wait(cx, Duration::from_secs(5));
    assert_eq!(run.searches().len(), 4, "once more, and no more");
    assert!(run.shows(cx, "Modrinth에 연결할 수 없습니다"));
    assert!(run.has(cx, "다시 시도"));
}

#[gpui_kit::test]
fn four_pictures_are_fetched_at_a_time_and_none_of_passed_results(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    let with_icons: Vec<Found> = (0..6)
        .map(|n| {
            let url = format!("https://cdn.modrinth.com/data/p{n}/icon.png");
            hit(&format!("P{n}"), Some(&url))
        })
        .chain([hit("Plain", None)])
        .collect();
    backend.set_content_results(Kind::Plugin, with_icons);
    backend.hold_content_icons();
    let run = finding_with(cx, backend);
    assert_eq!(run.backend.content_icons().len(), 4);

    run.type_text(cx, "plain");
    run.wait(cx, Duration::from_millis(300));
    run.backend.release_content_icons();
    cx.run_until_parked();
    assert_eq!(
        run.backend.content_icons().len(),
        4,
        "the rest is passed by"
    );
}

#[gpui_kit::test]
fn another_version_can_be_chosen(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.click(cx, "LuckPerms 메뉴");
    run.click(cx, "버전 고르기");

    assert!(run.shows(cx, "LuckPerms 버전"));
    assert_eq!(run.description(cx, "5.5.4"), "2025년 12월 24일");
    assert_eq!(run.description(cx, "5.5.2"), "지금 버전");
    assert!(run.checked(cx, "5.5.2"));
    assert!(run.disabled(cx, "바꾸기"));

    run.click(cx, "5.5.1");
    assert!(run.checked(cx, "5.5.1"));
    assert!(!run.disabled(cx, "바꾸기"));
    run.answer(cx, "바꾸기");
    assert_eq!(run.changes(), [["put LuckPerms 5.5.1"]]);
    assert!(run.has(cx, "LuckPerms 5.5.1로 바꿨습니다"));
    assert!(run.shows(cx, "5.5.2 → 5.5.1, 다음에 켤 때 바뀜"));
}

#[gpui_kit::test]
fn what_is_not_from_modrinth_or_waits_has_no_versions_to_choose(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.click(cx, "마을상점.jar 메뉴");
    assert!(!run.has(cx, "버전 고르기"));
    run.press(cx, "escape");

    run.click(cx, "LuckPerms 업데이트");
    run.click(cx, "LuckPerms 메뉴");
    assert!(!run.has(cx, "버전 고르기"));
}

/// The mark of the keyboard around what is called `name` is painted whole:
/// inside the control, so that nothing beside it lies over it, and inside what
/// it is cut to.
fn seen_whole(run: &Run, cx: &mut TestAppContext, name: &str) {
    assert!(run.focused(cx, name), "{name} has not the focus");
    run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let control = window.find_by_label(name).bounds();
        let line: Hsla = color::BAR.into();
        // One mark can be painted in pieces, each cut to a part of it.
        let pieces: Vec<(Bounds<Pixels>, Bounds<Pixels>)> = window
            .painted_quads()
            .iter()
            .filter(|quad| quad.border_color == line && quad.border_widths.top.0 == 2. * scale)
            .map(|quad| {
                let drawn = quad.bounds.map(|part| px(part.0 / scale));
                let cut = quad.content_mask.bounds.map(|part| px(part.0 / scale));
                (drawn, cut)
            })
            .collect();
        let (mark, _) = *pieces
            .first()
            .unwrap_or_else(|| panic!("no mark on {name}"));
        assert!(
            pieces.iter().all(|(drawn, _)| *drawn == mark),
            "one mark, on {name}: {pieces:?}"
        );
        assert!(within(mark, control), "{name}: {mark:?} leaves {control:?}");
        // The middle of each of its four sides.
        let middle = mark.center();
        let sides = [
            point(middle.x, mark.top() + px(1.)),
            point(middle.x, mark.bottom() - px(1.)),
            point(mark.left() + px(1.), middle.y),
            point(mark.right() - px(1.), middle.y),
        ];
        for side in sides {
            let seen = pieces.iter().any(|(_, cut)| cut.contains(&side));
            assert!(seen, "{name}: {side:?} of the mark is cut off: {pieces:?}");
        }
    });
}

fn within(inner: Bounds<Pixels>, outer: Bounds<Pixels>) -> bool {
    let room = px(0.5);
    inner.left() >= outer.left() - room
        && inner.top() >= outer.top() - room
        && inner.right() <= outer.right() + room
        && inner.bottom() <= outer.bottom() + room
}

impl Run {
    fn resize(&self, cx: &mut TestAppContext, width: f32, height: f32) {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
    }

    /// Opens the window of versions from the menu of the line of `name`.
    fn versions_of(&self, cx: &mut TestAppContext, name: &str) {
        self.click(cx, &format!("{name} 메뉴"));
        self.click(cx, "버전 고르기");
    }
}

#[gpui_kit::test]
fn the_mark_of_the_keyboard_is_seen_whole_on_both_halves_of_a_category(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.tab_to(cx, "모험");
    seen_whole(&run, cx, "모험");
    run.press(cx, "tab");
    seen_whole(&run, cx, "모험 빼고 보기");
    // Also beside a half that is taken and has a ground of its own.
    run.press(cx, "enter");
    run.press(cx, "shift-tab");
    seen_whole(&run, cx, "모험");
}

#[gpui_kit::test]
fn the_mark_of_the_keyboard_is_seen_whole_on_every_line_of_the_versions(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.versions_of(cx, "LuckPerms");
    run.tab_to(cx, "5.5.2");
    seen_whole(&run, cx, "5.5.2");
    run.press(cx, "home");
    seen_whole(&run, cx, "5.5.4");
    run.press(cx, "end");
    seen_whole(&run, cx, "5.5.0");
}

#[gpui_kit::test]
fn the_categories_have_a_scroll_bar_and_show_what_tab_reaches(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.resize(cx, 940., 480.);
    assert!(run.step(cx, |window, _| common::has_thumb(window, "found-filters")));

    run.tab_to(cx, "월드 생성 빼고 보기");
    run.step(cx, |window, _| {
        let card = window.find("found-filters").bounds();
        let tag = window.find_by_label("월드 생성 빼고 보기").bounds();
        assert!(within(tag, card), "{tag:?} is not in {card:?}");
    });
}

#[gpui_kit::test]
fn more_than_five_versions_have_a_scroll_bar(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.versions_of(cx, "LuckPerms");
    assert!(!run.step(cx, |window, _| common::has_thumb(window, "versions")));
    run.press(cx, "escape");

    run.backend.set_content_older_versions(6);
    run.versions_of(cx, "LuckPerms");
    assert!(run.step(cx, |window, _| common::has_thumb(window, "versions")));
}

/// LuckPerms twice: the file that is on, and an older one beside it that is off.
fn two_of_luckperms() -> DemoBackend {
    let backend = DemoBackend::content_mockup();
    let of = |file: &str, name: &str, version: &str, on: bool| {
        let item = Item {
            version: Some(version.to_string()),
            on,
            from: From::Modrinth {
                project: "luckperms".to_string(),
                version: format!("luckperms-{version}"),
                slug: "luckperms".to_string(),
            },
            ..own(&format!("plugins/{file}"), name)
        };
        (Kind::Plugin, item)
    };
    let on = of("luckperms.jar", "LuckPerms", "5.5.2", true);
    let off = of("luckperms-old.jar", "LuckPerms 예전", "5.5.1", false);
    backend.set_content(OAK, vec![on, off]);
    backend
}

#[gpui_kit::test]
fn the_version_is_changed_of_the_file_whose_menu_was_used(cx: &mut TestAppContext) {
    let run = shown(cx, two_of_luckperms());
    run.versions_of(cx, "LuckPerms 예전");
    run.click(cx, "5.5.0");
    run.answer(cx, "바꾸기");
    assert_eq!(run.changes(), [["put LuckPerms 예전 5.5.0"]]);
}

#[gpui_kit::test]
fn what_went_or_waits_meanwhile_is_given_no_other_version(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.versions_of(cx, "LuckPerms");
    run.click(cx, "5.5.1");
    // Taken out in Explorer while the window is open.
    run.backend.set_content(OAK, Vec::new());
    cx.run_until_parked();
    run.answer(cx, "바꾸기");

    assert!(run.changes().is_empty());
    assert!(run.shows(cx, "바꾸지 못했습니다"));
    assert!(run.shows(cx, "작업하는 사이 luckperms-5.5.2.jar이(가) 바뀌었습니다."));
}

#[gpui_kit::test]
fn the_versions_come_only_over_the_list_that_still_has_the_thing(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.backend.hold_content_versions();
    run.versions_of(cx, "LuckPerms");
    run.click(cx, "플러그인 찾기");
    run.backend.release_content_versions();
    cx.run_until_parked();
    assert!(!run.shows(cx, "LuckPerms 버전"), "not over the finding");

    run.click(cx, "목록으로");
    run.backend.hold_content_versions();
    run.versions_of(cx, "LuckPerms");
    run.backend.set_content(OAK, Vec::new());
    cx.run_until_parked();
    run.backend.release_content_versions();
    cx.run_until_parked();
    assert!(!run.shows(cx, "LuckPerms 버전"), "not for one that is gone");
}

#[gpui_kit::test]
fn a_page_with_nothing_on_it_ends_the_list(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    let many = (0..25).map(|n| hit(&format!("P{n:02}"), None)).collect();
    backend.set_content_results(Kind::Plugin, many);
    // Modrinth counts more than it gives.
    backend.set_content_total(100);
    let run = finding_with(cx, backend);

    run.tab_to(cx, "찾은 것");
    for _ in 0..3 {
        run.press(cx, "end");
    }
    let asked: Vec<u32> = run.searches().iter().map(|query| query.offset).collect();
    assert_eq!(asked, [0, 20, 40]);
}

#[gpui_kit::test]
fn another_order_while_typing_searches_once_with_what_is_typed(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.type_text(cx, "chu");
    run.wait(cx, Duration::from_millis(100));
    run.click(cx, "정렬");
    run.click(cx, "다운로드순");
    assert_eq!(run.searches().len(), 2);
    assert_eq!(run.searched().text, "chu");
    assert_eq!(run.searched().sort, Sort::Downloads);

    run.wait(cx, Duration::from_millis(400));
    assert_eq!(run.searches().len(), 2);
}

#[gpui_kit::test]
fn the_count_of_what_was_found_is_grouped(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_content_total(1234);
    let run = finding_with(cx, backend);
    assert!(run.shows(cx, "1,234개"));
}

#[gpui_kit::test]
fn what_the_button_that_leaves_out_does_is_told_at_the_pointer(cx: &mut TestAppContext) {
    let run = finding(cx);
    // The grounds of the size of a tip.
    let grounds = |run: &Run, cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            let scale = window.scale_factor();
            let ground = Background::from(color::RAISED);
            let quads = window.painted_quads();
            let like_a_tip = quads.iter().filter(|quad| quad.background == ground);
            let bounds = like_a_tip.map(|quad| quad.bounds.map(|part| px(part.0 / scale)));
            bounds
                .filter(|at| at.size.width >= px(60.) && at.size.height >= px(18.))
                .filter(|at| at.size.height <= px(40.))
                .collect::<Vec<Bounds<Pixels>>>()
        })
    };
    let before = grounds(&run, cx);
    let at = run.step(cx, |window, _| {
        window.find_by_label("모험 빼고 보기").bounds().center()
    });
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).simulate_mouse_move(at, None, Modifiers::default());
    run.wait(cx, Duration::from_secs(1));
    let after = grounds(&run, cx);
    let near = after
        .iter()
        .filter(|ground| !before.contains(ground))
        .any(|ground| (ground.center().y - at.y).abs() <= px(60.));
    assert!(near, "no tip at {at:?}: {after:?}");
}

#[gpui_kit::test]
fn finding_is_left_when_the_core_has_no_tab_of_what_was_looked_for(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.click(cx, "현황");
    let wish = CoreWish {
        kind: ServerKind::Vanilla,
        loader: None,
        game: "26.4.1".to_string(),
        build: None,
    };
    drop(
        run.backend
            .change_core(OAK, wish, Seen::stand_in(0), false.into()),
    );
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();

    run.click(cx, "콘텐츠");
    assert!(!run.has(cx, "목록으로"));
    assert!(run.has(cx, "데이터팩 찾기"));
}

// Where finding and one's own files meet

#[gpui_kit::test]
fn files_dropped_while_something_is_found_go_in_on_the_list(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.backend.set_warned(OAK);
    drop_on(&run, cx, "목록으로", &["new.jar"]);
    assert!(!run.has(cx, "목록으로"));
    assert!(run.has(cx, "플러그인 목록"));
    assert_eq!(run.changes(), [["put new.jar"]]);
    assert!(run.shows(cx, "new를 넣었습니다"));
}

#[gpui_kit::test]
fn files_dropped_while_a_found_one_is_on_its_way_leave_the_finding(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.backend.set_warned(OAK);
    run.backend.hold_content_choices();
    run.click(cx, "BlueMap 넣기");
    drop_on(&run, cx, "목록으로", &["new.jar"]);
    assert!(run.shows(cx, "바꾸는 중입니다"));
    assert!(run.has(cx, "목록으로"));
    run.backend.release_content_choices();
    cx.run_until_parked();
    assert_eq!(run.changes().len(), 1);
    assert!(run.has(cx, "BlueMap를 넣었습니다"));
}

#[gpui_kit::test]
fn the_worlds_tab_ends_the_finding_and_has_none_of_its_own(cx: &mut TestAppContext) {
    let run = finding(cx);
    // The page is taken there beside its tab row, which finding does not show.
    cx.update(|cx| {
        run.model
            .update(cx, |model, _| model.set_content_demo(ContentDemo::Worlds));
    });
    run.backend.tell_content_changed();
    cx.run_until_parked();
    assert!(!run.has(cx, "목록으로"));
    assert!(run.has(cx, "하늘섬 월드로 바꾸기"));
    assert!(run.has(cx, "월드 넣기"));
    for find in ["월드 찾기", "플러그인 찾기", "데이터팩 찾기"] {
        assert!(!run.has(cx, find), "{find}");
    }
    // Back on a tab of a kind, nothing is being found any more.
    run.click(cx, "플러그인");
    assert!(run.has(cx, "플러그인 찾기"));
    assert!(!run.has(cx, "목록으로"));
}

#[gpui_kit::test]
fn a_world_dropped_while_something_is_found_is_put_with_the_worlds(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.backend.set_found_worlds("map.zip", &[("섬", 1024)]);
    drop_on(&run, cx, "목록으로", &["map.zip"]);
    assert!(!run.has(cx, "목록으로"));
    assert_eq!(run.put_worlds(), ["섬"]);
    assert!(run.has(cx, "섬 월드로 바꾸기"));
    assert!(!run.has(cx, "월드 찾기"));
}

#[gpui_kit::test]
fn what_is_found_and_ones_own_file_go_in_one_after_the_other(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    drop_on(&run, cx, "플러그인 목록", &["new.jar"]);
    assert!(run.shows(cx, "new를 넣었습니다"));

    run.click(cx, "플러그인 찾기");
    run.click(cx, "BlueMap 넣기");
    assert!(run.shows(cx, "BlueMap를 넣었습니다"));
    assert!(run.disabled(cx, "BlueMap 넣음"));

    drop_on(&run, cx, "목록으로", &["other.jar"]);
    assert!(run.shows(cx, "other를 넣었습니다"));
    assert_eq!(run.changes().len(), 3);
    run.click(cx, "플러그인 찾기");
    assert!(run.disabled(cx, "BlueMap 넣음"));
    assert!(run.has(cx, "ViaVersion 넣기"));
}

#[gpui_kit::test]
fn nothing_is_found_while_files_are_looked_at(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.backend.hold_looks();
    drop_on(&run, cx, "플러그인 목록", &["a.jar"]);
    assert!(run.disabled(cx, "플러그인 찾기"));
    run.click(cx, "파일 확인 취소");
    run.click(cx, "플러그인 찾기");
    assert!(run.has(cx, "목록으로"));
}

#[gpui_kit::test]
fn a_change_of_the_core_gives_up_what_is_looked_at(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.click(cx, "데이터팩");
    run.backend.hold_looks();
    drop_on(&run, cx, "데이터팩 목록", &["pack.zip"]);
    assert!(run.shows(cx, "파일을 확인하는 중"));
    // The tab of data packs stays, and the server is another.
    let wish = CoreWish {
        kind: ServerKind::Vanilla,
        loader: None,
        game: "26.4.1".to_string(),
        build: None,
    };
    drop(
        run.backend
            .change_core(OAK, wish, Seen::stand_in(0), false.into()),
    );
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    assert!(!run.shows(cx, "파일을 확인하는 중"));
    run.backend.release_looks();
    cx.run_until_parked();
    assert!(run.changes().is_empty());
}

// Files from CurseForge

const PLUGINS_PAGE: &str = "https://www.curseforge.com/minecraft/search?class=bukkit-plugins";
const DATA_PACKS_PAGE: &str = "https://www.curseforge.com/minecraft/search?class=data-packs";
const WAITING: &str = "받은 파일을 기다리는 중";

/// A file that has come into the downloads folder.
fn downloaded(name: &str, page: Option<&str>) -> WebFile {
    WebFile {
        path: PathBuf::from(r"D:\받은 것").join(name),
        name: name.to_string(),
        size: 3 << 20,
        page: page.map(str::to_string),
    }
}

/// The finding of plugins with CurseForge chosen, on a server whose owner was
/// told already what their files are.
fn curseforge(cx: &mut TestAppContext) -> Run {
    let run = known_owner(cx);
    run.click(cx, "플러그인 찾기");
    run.click(cx, "CurseForge");
    run
}

impl Run {
    /// These are in the downloads folder now.
    fn came(&self, cx: &mut TestAppContext, names: &[&str]) {
        let files = names.iter().map(|name| downloaded(name, None)).collect();
        self.backend.set_came(files);
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn curseforge_has_only_the_button_that_opens_its_page(cx: &mut TestAppContext) {
    let run = finding(cx);
    assert!(run.has(cx, "플러그인 이름으로 찾기"));
    run.click(cx, "CurseForge");
    assert!(run.shows(cx, "CurseForge는 웹 페이지에서 받습니다"));
    assert!(run.has(cx, "CurseForge 열기"));
    // Nothing that cannot be used.
    for gone in ["플러그인 이름으로 찾기", "맞는 것만 보기", "모험", "정렬"] {
        assert!(!run.has(cx, gone), "{gone}");
    }
    // Nothing is opened or watched until it is asked for.
    assert_eq!(cx.opened_url(), None);
    assert_eq!(run.backend.watching(), 0);
    assert!(!run.shows(cx, WAITING));

    run.click(cx, "Modrinth");
    assert!(run.has(cx, "플러그인 이름으로 찾기"));
    assert!(run.has(cx, "맞는 것만 보기"));
    assert!(!run.has(cx, "CurseForge 열기"));
}

#[gpui_kit::test]
fn opening_the_page_goes_to_that_of_the_tab_and_waits(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    assert_eq!(cx.opened_url().as_deref(), Some(PLUGINS_PAGE));
    assert_eq!(run.backend.watching(), 1);
    assert!(run.shows(cx, WAITING));

    run.click(cx, "목록으로");
    run.click(cx, "데이터팩");
    run.click(cx, "데이터팩 찾기");
    run.click(cx, "CurseForge");
    run.click(cx, "CurseForge 열기");
    assert_eq!(cx.opened_url().as_deref(), Some(DATA_PACKS_PAGE));
}

#[gpui_kit::test]
fn a_file_that_came_is_offered_and_goes_in_the_way_of_ones_own(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    let run = shown(cx, backend);
    run.click(cx, "플러그인 찾기");
    run.click(cx, "CurseForge");
    run.click(cx, "CurseForge 열기");
    run.came(cx, &["ShopKeeper-4.0.jar"]);
    assert!(run.shows(cx, "ShopKeeper"));
    assert!(run.shows(cx, "ShopKeeper-4.0.jar"));
    assert!(run.shows(cx, "방금 받음"));
    assert!(!run.shows(cx, WAITING));
    assert!(run.changes().is_empty(), "nothing goes in unasked");

    run.click(cx, "ShopKeeper-4.0.jar 넣기");
    assert!(run.shows(
        cx,
        "서버에서 실행되는 프로그램입니다. 믿을 수 있는 것만 넣으세요."
    ));
    run.answer(cx, "넣기");
    assert_eq!(run.changes(), [["put ShopKeeper-4.0.jar"]]);
    assert!(run.shows(cx, "ShopKeeper-4.0을 넣었습니다"));
    assert!(run.has(cx, "되돌리기"));
    // Put in, it is not offered again, and CurseForge stays in front.
    assert!(!run.shows(cx, "방금 받음"));
    assert!(run.has(cx, "CurseForge 열기"));
}

#[gpui_kit::test]
fn a_file_whose_putting_is_taken_back_is_on_offer_again(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_warned(OAK);
    backend.set_state(OAK, RunState::Stopped);
    let run = shown(cx, backend);
    run.click(cx, "플러그인 찾기");
    run.click(cx, "CurseForge");
    run.click(cx, "CurseForge 열기");
    run.came(cx, &["ShopKeeper-4.0.jar"]);
    run.click(cx, "ShopKeeper-4.0.jar 넣기");
    assert!(!run.has(cx, "ShopKeeper-4.0.jar 넣기"));
    run.click(cx, "되돌리기");
    assert!(run.has(cx, "ShopKeeper-4.0.jar 넣기"));
}

#[gpui_kit::test]
fn a_file_that_is_gone_takes_its_card_with_it(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    run.came(cx, &["a.jar", "b.jar", "c.jar", "d.jar"]);
    run.wait(cx, Duration::from_secs(30 * 60));

    // Asked for: the card goes, nothing is put in and no window says why.
    run.backend.remove_download("a.jar");
    run.tab_to(cx, "a.jar 넣기");
    run.press(cx, "enter");
    assert!(!run.has(cx, "a.jar 넣기"));
    assert!(run.changes().is_empty());
    assert!(!run.shows(cx, "넣지 못했습니다"));
    assert!(run.focused(cx, "CurseForge 열기"));
    assert!(run.has(cx, "b.jar 넣기"));

    // The page is opened again.
    run.backend.remove_download("b.jar");
    run.click(cx, "CurseForge 열기");
    assert!(!run.has(cx, "b.jar 넣기"));

    // The window comes to the front again. What an earlier watching had found
    // is not seen to go by the one that runs now.
    run.backend.remove_download("c.jar");
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).deactivate_window();
    cx.run_until_parked();
    run.step(cx, |_, _| {});
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    run.step(cx, |_, _| {});
    assert!(!run.has(cx, "c.jar 넣기"));
    assert!(run.has(cx, "d.jar 넣기"));
}

#[gpui_kit::test]
fn a_file_that_is_being_looked_at_can_be_given_up(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    run.came(cx, &["a.jar", "b.jar"]);
    run.backend.hold_looks();
    run.click(cx, "a.jar 넣기");
    assert!(run.shows(cx, "파일을 확인하는 중"));
    assert!(run.disabled(cx, "a.jar 넣기") && run.disabled(cx, "b.jar 넣기"));
    run.click(cx, "파일 확인 취소");
    run.backend.release_looks();
    cx.run_until_parked();
    assert!(run.changes().is_empty());
    assert!(!run.disabled(cx, "a.jar 넣기"));
}

#[gpui_kit::test]
fn a_file_that_does_not_go_in_stays_on_offer(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    run.came(cx, &["a.jar"]);
    // What look_at says of it is told, and nothing is guessed.
    run.backend.fail_look(Error::NotContent);
    run.click(cx, "a.jar 넣기");
    assert!(run.shows(cx, "넣지 못했습니다"));
    assert!(run.changes().is_empty());
    run.answer(cx, "닫기");
    assert!(run.has(cx, "a.jar 넣기"));

    run.backend.fail_content_change(Error::NoSuchChange);
    run.click(cx, "a.jar 넣기");
    assert_eq!(run.changes().len(), 1);
    run.answer(cx, "닫기");
    assert!(run.has(cx, "a.jar 넣기"));
}

#[gpui_kit::test]
fn it_is_no_longer_looked_when_the_page_is_left_or_after_half_an_hour(cx: &mut TestAppContext) {
    let minutes = |m: u64| Duration::from_secs(m * 60);
    let run = curseforge(cx);

    // Back to the list.
    run.click(cx, "CurseForge 열기");
    run.came(cx, &["a.jar"]);
    run.click(cx, "목록으로");
    assert_eq!(run.backend.watching(), 0);

    // To another page, and back.
    run.click(cx, "플러그인 찾기");
    run.click(cx, "CurseForge");
    assert!(!run.shows(cx, "a.jar"), "no name is kept of what was seen");
    run.click(cx, "CurseForge 열기");
    run.came(cx, &["a.jar"]);
    run.click(cx, "현황");
    assert_eq!(run.backend.watching(), 0);
    run.click(cx, "콘텐츠");
    assert!(run.has(cx, "CurseForge 열기"));
    assert!(!run.shows(cx, "a.jar") && !run.shows(cx, WAITING));

    // After half an hour.
    run.backend.set_came(Vec::new());
    run.click(cx, "CurseForge 열기");
    run.wait(cx, minutes(29));
    assert_eq!(run.backend.watching(), 1);
    assert!(run.shows(cx, WAITING));
    run.wait(cx, minutes(1));
    assert_eq!(run.backend.watching(), 0);
    assert!(!run.shows(cx, WAITING));
}

#[gpui_kit::test]
fn the_page_opened_again_is_waited_at_for_half_an_hour_more(cx: &mut TestAppContext) {
    let minutes = |m: u64| Duration::from_secs(m * 60);
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    run.wait(cx, minutes(20));
    run.click(cx, "CurseForge 열기");
    run.wait(cx, minutes(20));
    // Watched on, so that what came between the two is not taken to be old.
    assert_eq!(run.backend.watching(), 1);
    assert_eq!(run.backend.watches_begun(), 1);
    run.came(cx, &["a.jar"]);
    run.wait(cx, minutes(10));
    assert_eq!(run.backend.watching(), 0);
    // What came stays on offer, also when the page is opened once more.
    assert!(run.has(cx, "a.jar 넣기"));
    run.backend.set_came(Vec::new());
    run.click(cx, "CurseForge 열기");
    assert_eq!(run.backend.watches_begun(), 2);
    assert!(run.has(cx, "a.jar 넣기"));
}

#[gpui_kit::test]
fn a_folder_that_cannot_be_watched_still_has_the_page_opened(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.backend.set_downloads_unwatchable();
    run.click(cx, "CurseForge 열기");
    assert_eq!(cx.opened_url().as_deref(), Some(PLUGINS_PAGE));
    assert!(!run.shows(cx, WAITING), "nothing is waited for in vain");
}

#[gpui_kit::test]
fn the_page_a_file_came_from_can_be_looked_at_from_its_line(cx: &mut TestAppContext) {
    let page = "https://www.curseforge.com/minecraft/bukkit-plugins/shopkeepers";
    let backend = DemoBackend::content_mockup();
    // Nothing is there, so that the line of what goes in is one that is seen.
    backend.set_content(OAK, Vec::new());
    backend.set_warned(OAK);
    backend.set_state(OAK, RunState::Stopped);
    let run = shown(cx, backend);
    run.click(cx, "플러그인 찾기");
    run.click(cx, "CurseForge");
    run.click(cx, "CurseForge 열기");
    run.backend
        .set_came(vec![downloaded("Shop.jar", Some(page))]);
    cx.run_until_parked();
    run.click(cx, "Shop.jar 넣기");
    run.click(cx, "목록으로");
    drop_on(&run, cx, "콘텐츠 종류", &["by-hand.jar"]);

    run.click(cx, "Shop.jar 메뉴");
    run.click(cx, "CurseForge에서 보기");
    assert_eq!(cx.opened_url().as_deref(), Some(page));
    // Only where one is noted.
    run.click(cx, "by-hand.jar 메뉴");
    assert!(run.has(cx, "빼기"));
    assert!(!run.has(cx, "CurseForge에서 보기"));
}

#[gpui_kit::test]
fn where_no_page_is_told_curseforge_is_searched_for_the_name_in_the_list(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    let item = Item {
        curseforge: true,
        ..own("plugins/shop.jar", "상점 & 거래 #2")
    };
    backend.set_content(OAK, vec![(Kind::Plugin, item)]);
    let run = shown(cx, backend);
    run.click(cx, "상점 & 거래 #2 메뉴");
    run.click(cx, "CurseForge에서 보기");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some(
            "https://www.curseforge.com/minecraft/search?class=bukkit-plugins\
             &search=%EC%83%81%EC%A0%90+%26+%EA%B1%B0%EB%9E%98+%232"
        )
    );
}

#[gpui_kit::test]
fn a_file_dropped_that_came_from_curseforge_is_searched_for_there(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    backend.set_content(OAK, Vec::new());
    backend.set_warned(OAK);
    backend.set_state(OAK, RunState::Stopped);
    backend.set_from_curseforge("Shop.jar");
    let run = shown(cx, backend);
    drop_on(&run, cx, "콘텐츠 종류", &["Shop.jar"]);
    run.click(cx, "Shop.jar 메뉴");
    run.click(cx, "CurseForge에서 보기");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://www.curseforge.com/minecraft/search?class=bukkit-plugins&search=Shop.jar")
    );
}

#[gpui_kit::test]
fn a_file_from_curseforge_is_put_in_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.click(cx, "플러그인 찾기");
    // The choice that is on is the stop of the two.
    run.tab_to(cx, "Modrinth");
    run.press(cx, "right");
    run.tab_to(cx, "CurseForge 열기");
    run.press(cx, "enter");
    assert_eq!(cx.opened_url().as_deref(), Some(PLUGINS_PAGE));
    run.came(cx, &["a.jar"]);
    run.tab_to(cx, "a.jar 넣기");
    run.press(cx, "enter");
    assert_eq!(run.changes(), [["put a.jar"]]);
    // The button went with its card: the focus is not lost with it.
    assert!(run.focused(cx, "CurseForge 열기"));
}

/// The corners, from the upper left clockwise, of the ground that is painted
/// behind the half of a category that is called `name`.
fn corners(run: &Run, cx: &mut TestAppContext, name: &str) -> Option<[Pixels; 4]> {
    run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let half = window.find_by_label(name).bounds();
        let taken = Background::from(color::RAISED);
        // A round shape is painted in pieces, of which some are square.
        window
            .painted_quads()
            .iter()
            .filter(|quad| {
                let at = quad.bounds.map(|part| px(part.0 / scale));
                quad.background == taken && at == half
            })
            .map(|quad| {
                let round = quad.corner_radii.map(|part| px(part.0 / scale));
                [
                    round.top_left,
                    round.top_right,
                    round.bottom_right,
                    round.bottom_left,
                ]
            })
            .reduce(|one, other| std::array::from_fn(|at| one[at].max(other[at])))
    })
}

/// A half of a category that has a ground of its own has the round corners of
/// the whole piece, and none where it lies against the other half.
#[gpui_kit::test]
fn the_ground_of_a_half_of_a_category_has_the_corners_of_the_piece(cx: &mut TestAppContext) {
    let run = finding(cx);
    let (round, flat) = (radius::CHIP, px(0.));
    assert_eq!(corners(&run, cx, "모험"), None, "none is taken");

    run.click(cx, "모험");
    assert_eq!(corners(&run, cx, "모험"), Some([round, flat, flat, round]));
    assert_eq!(corners(&run, cx, "모험 빼고 보기"), None);

    run.click(cx, "모험 빼고 보기");
    assert_eq!(
        corners(&run, cx, "모험 빼고 보기"),
        Some([flat, round, round, flat])
    );
    assert_eq!(corners(&run, cx, "모험"), None);
}

/// The mockup with its servers off and no downloads: only the contents can be
/// what something waits for.
fn still(cx: &mut TestAppContext) -> Run {
    let backend = DemoBackend::content_mockup();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_jobs(Vec::new());
    shown(cx, backend)
}

fn held(run: &Run, cx: &mut TestAppContext) -> (Option<&'static str>, Option<&'static str>) {
    cx.update(|cx| {
        let model = run.model.read(cx);
        (model.holds_update(cx), model.holds_places(cx))
    })
}

const FOR_UPDATE: &str = "하던 일이 끝나면 바꿉니다";
const FOR_PLACES: &str = "하던 일이 끝나면 바꿀 수 있습니다";

fn overview(run: &Run, cx: &mut TestAppContext) {
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Overview, cx))
    });
    cx.run_until_parked();
}

/// The yes is for the folders that were there when it was asked, also if the
/// list has been read since.
#[gpui_kit::test]
fn a_world_that_became_another_while_asked_is_not_deleted(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.worlds_tab(cx);
    run.click(cx, "하늘섬 메뉴");
    run.click(cx, "삭제");
    // Another world by the same name, and the page reads it.
    let listed = || gpui_kit::block_on(run.backend.worlds(OAK)).unwrap();
    let mut others = listed();
    others[1].ids = vec![FolderId::stand_in(u64::MAX)];
    let sized = others.into_iter().map(|world| (world, 1 << 20));
    run.backend.set_worlds(OAK, sized.collect());
    run.backend.tell_contents_changed();
    cx.run_until_parked();
    run.answer(cx, "휴지통으로 보내기");

    assert_eq!(listed().len(), 2, "nothing is deleted");
    assert!(run.shows(cx, "월드를 삭제하지 못했습니다"));
}

#[gpui_kit::test]
fn a_change_of_the_contents_holds_the_update_and_the_move(cx: &mut TestAppContext) {
    let run = still(cx);
    run.backend.hold_content_changes();
    run.click(cx, "LuckPerms 업데이트");
    // Also from another page: the change goes on.
    overview(&run, cx);
    assert_eq!(held(&run, cx), (Some(FOR_UPDATE), Some(FOR_PLACES)));
    run.backend.release_content_changes();
    cx.run_until_parked();
    assert_eq!(held(&run, cx), (None, None));
}

#[gpui_kit::test]
fn taking_a_change_back_holds_the_update_and_the_move(cx: &mut TestAppContext) {
    let run = still(cx);
    run.click(cx, "LuckPerms 업데이트");
    run.backend.hold_content_changes();
    run.click(cx, "되돌리기");
    overview(&run, cx);
    assert_eq!(held(&run, cx), (Some(FOR_UPDATE), Some(FOR_PLACES)));
    run.backend.release_content_changes();
    cx.run_until_parked();
    assert_eq!(held(&run, cx), (None, None));
}

/// As offered where a start failed, with no page of contents in front.
#[gpui_kit::test]
fn taking_back_after_a_failed_start_holds_the_update_and_the_move(cx: &mut TestAppContext) {
    let run = still(cx);
    run.click(cx, "LuckPerms 업데이트");
    overview(&run, cx);
    run.backend.set_content_failed_after(OAK, true);
    let change = gpui_kit::block_on(run.backend.content_failed_after(OAK)).expect("a change");
    run.backend.hold_content_changes();
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.take_back_change(OAK, change, cx))
    });
    cx.run_until_parked();
    assert_eq!(held(&run, cx), (Some(FOR_UPDATE), Some(FOR_PLACES)));
    run.backend.release_content_changes();
    cx.run_until_parked();
    // The notice of the update still offers its way back, and goes by itself.
    assert_eq!(held(&run, cx), (Some(FOR_UPDATE), None));
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert_eq!(held(&run, cx), (None, None));
}

#[gpui_kit::test]
fn giving_up_what_waits_holds_the_update_and_the_move(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.backend.set_jobs(Vec::new());
    run.click(cx, "LuckPerms 업데이트");
    run.click(cx, "끄기");
    run.answer(cx, "끄기");
    run.backend
        .fail_next_start(StartError::Other(Error::NoRoom { need: 1, free: 0 }));
    run.click(cx, "켜기");
    run.backend.hold_content_changes();
    run.answer(cx, "바꾸지 않고 켜기");
    overview(&run, cx);
    assert_eq!(held(&run, cx), (Some(FOR_UPDATE), Some(FOR_PLACES)));
    assert_eq!(run.count(&Call::Start(OAK.into(), false)), 1);
    run.backend.release_content_changes();
    cx.run_until_parked();
    assert_eq!(run.count(&Call::Start(OAK.into(), false)), 2);
}

/// The close of the window waits once, for the press: the window goes at once,
/// and the app once the change is through.
#[gpui_kit::test]
fn the_window_closed_on_a_change_of_the_contents_waits_for_it(cx: &mut TestAppContext) {
    let run = still(cx);
    run.backend.hold_content_changes();
    run.click(cx, "LuckPerms 업데이트");
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| run.model.read(cx).window()).is_none());
    assert_eq!(run.desktop.quits.get(), 0);
    run.backend.release_content_changes();
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn the_app_is_not_closed_on_a_change_of_the_contents(cx: &mut TestAppContext) {
    let run = still(cx);
    run.backend.hold_content_changes();
    run.click(cx, "LuckPerms 업데이트");
    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0);
    assert!(run.shows(cx, "서버의 파일을 바꾸는 중"));
    run.backend.release_content_changes();
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn the_cards_of_received_files_stand_as_far_apart_as_cards_do(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    run.came(cx, &["ShopKeeper-4.0.jar", "Homes-2.1.jar"]);
    let gaps = run.step(cx, |window, _| common::card_gaps(window));
    assert!(gaps.len() >= 2, "{gaps:?}");
    let cards = mcsm_ui::tokens::size::CARD_GAP;
    assert!(gaps.iter().all(|gap| *gap == cards), "{gaps:?}");
}

// The mends of the design

#[gpui_kit::test]
fn while_the_server_is_off_the_blue_button_is_that_of_the_page(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    let blue = run.step(cx, |window, _| {
        ["켜기", "플러그인 찾기"].map(|name| common::is_blue(window, name))
    });
    assert_eq!(blue, [false, true]);
}

#[gpui_kit::test]
fn on_the_worlds_the_blue_button_is_the_one_that_starts_the_server(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    run.worlds_tab(cx);
    // The tab has none of its own.
    let blue = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            ["켜기", "월드 넣기"].map(|name| common::is_blue(window, name))
        })
    };
    assert_eq!(blue(cx), [true, false]);
    run.click(cx, "플러그인");
    assert!(!run.step(cx, |window, _| common::is_blue(window, "켜기")));
}

#[gpui_kit::test]
fn the_source_switch_stands_at_the_same_place_on_the_page_of_modpacks(cx: &mut TestAppContext) {
    let run = finding(cx);
    let place = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| window.find_by_label("CurseForge").bounds())
    };
    let here = place(cx);
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::AddServer, cx))
    });
    cx.run_until_parked();
    run.click(cx, "모드팩");
    assert_eq!(place(cx), here);
}

const LOOKING: &str = "찾는 중";
const FETCHING: &str = "더 가져오는 중";

#[gpui_kit::test]
fn a_search_under_way_is_told_and_what_was_found_before_cannot_be_chosen(cx: &mut TestAppContext) {
    let run = finding(cx);
    assert!(!run.has(cx, LOOKING));
    run.backend.hold_content_searches();
    run.type_into(cx, "플러그인 이름으로 찾기", "blue");
    run.wait(cx, Duration::from_millis(400));
    assert!(run.has(cx, LOOKING));
    // The count of the search before is not said of this one.
    assert!(!run.has(cx, "4개"));
    assert!(run.disabled(cx, "BlueMap 넣기"));
    run.click(cx, "BlueMap 넣기");
    // Nor by the keyboard.
    run.tab_to(cx, "찾은 것");
    run.press(cx, "down");
    run.press(cx, "enter");
    assert!(run.changes().is_empty());

    run.backend.release_content_searches();
    cx.run_until_parked();
    assert!(!run.has(cx, LOOKING));
    assert!(!run.disabled(cx, "BlueMap 넣기"));
}

#[gpui_kit::test]
fn the_first_search_and_the_next_page_are_told_while_they_are_fetched(cx: &mut TestAppContext) {
    let backend = DemoBackend::content_mockup();
    let many = (0..25).map(|n| hit(&format!("P{n:02}"), None)).collect();
    backend.set_content_results(Kind::Plugin, many);
    backend.hold_content_searches();
    let run = finding_with(cx, backend);
    assert!(run.has(cx, LOOKING));
    run.backend.release_content_searches();
    cx.run_until_parked();
    assert!(!run.has(cx, LOOKING) && !run.has(cx, FETCHING));

    run.backend.hold_content_searches();
    run.tab_to(cx, "찾은 것");
    run.press(cx, "end");
    assert_eq!(run.searched().offset, 20);
    assert!(run.has(cx, FETCHING));
    // What is there is of this search, and can be chosen.
    assert!(!run.disabled(cx, "P19 넣기"));
    run.backend.release_content_searches();
    cx.run_until_parked();
    assert!(!run.has(cx, FETCHING));
}

#[gpui_kit::test]
fn the_notice_of_what_was_done_lies_over_no_line(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.resize(cx, 940., 600.);
    let low = |cx: &mut TestAppContext, id: &'static str| {
        run.step(cx, |window, _| window.find(id).bounds().bottom())
    };
    let before = low(cx, "content-card");
    run.click(cx, "모두 업데이트");
    assert!(run.has(cx, "3개를 업데이트했습니다"));
    let notice = run.step(cx, |window, _| window.find("toast").bounds());
    let card = low(cx, "content-card");
    assert!(card <= notice.top(), "{card:?} {notice:?}");

    // The room is given back with the notice.
    run.wait(cx, motion::TOAST + Duration::from_millis(500));
    assert!(!run.has(cx, "3개를 업데이트했습니다"));
    assert_eq!(low(cx, "content-card"), before);
}

#[gpui_kit::test]
fn a_notice_of_several_lines_lies_over_no_line_either(cx: &mut TestAppContext) {
    let run = contents(cx);
    run.resize(cx, 940., 600.);
    let low = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            window.find("content-card").bounds().bottom()
        })
    };
    let before = low(cx);
    let long = "함께 넣은 라이브러리 이름이 아주 긴 모드, ".repeat(6);
    run.step(cx, |window, cx| mcsm_ui::toast(long).show(window, cx));
    let notice = run.step(cx, |window, _| window.find("toast").bounds());
    assert!(notice.size.height > px(60.), "{notice:?}");
    let card = low(cx);
    assert!(card <= notice.top(), "{card:?} {notice:?}");

    run.wait(cx, motion::TOAST + Duration::from_millis(500));
    assert_eq!(low(cx), before);
}

#[gpui_kit::test]
fn the_notice_lies_over_no_result_that_was_found(cx: &mut TestAppContext) {
    let run = finding(cx);
    run.resize(cx, 940., 600.);
    run.click(cx, "BlueMap 넣기");
    assert!(run.shows(cx, "BlueMap를 넣었습니다"));
    let notice = run.step(cx, |window, _| window.find("toast").bounds());
    for part in ["found-list", "found-filters"] {
        let low = run.step(cx, |window, _| window.find(part).bounds().bottom());
        assert!(low <= notice.top(), "{part}: {low:?} {notice:?}");
    }
}

#[gpui_kit::test]
fn the_name_of_a_result_opens_its_page_and_adds_nothing(cx: &mut TestAppContext) {
    let run = finding(cx);
    // By the keyboard: from the list, the name of its line comes first.
    run.tab_to(cx, "찾은 것");
    run.press(cx, "down");
    run.press(cx, "tab");
    assert!(run.focused(cx, "BlueMap Modrinth에서 보기"));
    run.press(cx, "enter");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://modrinth.com/plugin/bluemap")
    );
    // And [넣기] after it.
    run.press(cx, "tab");
    assert!(run.focused(cx, "BlueMap 넣기"));

    run.click(cx, "ViaVersion Modrinth에서 보기");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://modrinth.com/plugin/viaversion")
    );
    assert!(run.changes().is_empty());
}

#[gpui_kit::test]
fn nothing_found_can_be_chosen_once_other_words_stand_in_the_field(cx: &mut TestAppContext) {
    let run = finding(cx);
    let field = "플러그인 이름으로 찾기";
    run.type_into(cx, field, "blue");
    // Before the search of these words is made.
    assert_eq!(run.searched().text, "");
    assert!(run.disabled(cx, "BlueMap 넣기"));
    run.click(cx, "BlueMap 넣기");
    run.tab_to(cx, "찾은 것");
    run.press(cx, "down");
    run.press(cx, "enter");
    assert!(run.changes().is_empty());

    // The words that were searched stand there again: none.
    run.step(cx, |window, cx| {
        let id = window.find_by_label(field).path().last().unwrap().clone();
        window.click(id, cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
    });
    assert_eq!(run.searched().text, "");
    assert!(!run.disabled(cx, "BlueMap 넣기"));

    // An answer of words that are gone by then opens nothing.
    run.backend.hold_content_searches();
    run.type_into(cx, field, "blue");
    run.wait(cx, Duration::from_millis(400));
    run.type_into(cx, field, "bluemap");
    run.backend.release_content_searches();
    cx.run_until_parked();
    assert!(run.disabled(cx, "BlueMap 넣기"));
    run.wait(cx, Duration::from_millis(400));
    assert!(!run.disabled(cx, "BlueMap 넣기"));
}

#[gpui_kit::test]
fn what_curseforge_has_going_stays_while_modrinth_is_looked_at(cx: &mut TestAppContext) {
    let minutes = |m: u64| Duration::from_secs(m * 60);
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    run.came(cx, &["a.jar"]);
    run.click(cx, "Modrinth");
    assert_eq!(run.backend.watching(), 1);
    assert!(!run.has(cx, "a.jar 넣기"));
    // What comes meanwhile is seen too.
    run.came(cx, &["a.jar", "b.jar"]);
    run.click(cx, "CurseForge");
    assert!(run.has(cx, "a.jar 넣기") && run.has(cx, "b.jar 넣기"));
    assert_eq!(run.backend.watches_begun(), 1);

    // The time ends as before, and what came stays.
    run.click(cx, "Modrinth");
    run.wait(cx, minutes(30));
    assert_eq!(run.backend.watching(), 0);
    // A file that is deleted meanwhile is not offered on the way back.
    run.backend.remove_download("b.jar");
    run.click(cx, "CurseForge");
    assert!(run.has(cx, "a.jar 넣기"));
    assert!(!run.has(cx, "b.jar 넣기"));

    // Leaving the page ends all of it, whichever side is in front.
    run.click(cx, "CurseForge 열기");
    run.click(cx, "Modrinth");
    run.click(cx, "현황");
    assert_eq!(run.backend.watching(), 0);
    run.click(cx, "콘텐츠");
    run.click(cx, "CurseForge");
    assert!(!run.has(cx, "a.jar 넣기"));
}

#[gpui_kit::test]
fn another_source_comes_up_below_a_head_that_stays(cx: &mut TestAppContext) {
    let run = finding(cx);
    let top = |cx: &mut TestAppContext, id: &'static str| {
        run.step(cx, |window, _| window.find(id).bounds().top())
    };
    let head = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| window.find_by_label("CurseForge").bounds())
    };
    let (filters, switch) = (top(cx, "found-filters"), head(cx));
    cx.update(|cx| cx.set_reduce_motion(false));
    assert_eq!(top(cx, "found-filters"), filters, "what is there stands");
    run.click(cx, "CurseForge");
    let first = top(cx, "web-list");
    assert_eq!(head(cx), switch);
    cx.executor().advance_clock(motion::MOVE);
    assert_eq!(first, top(cx, "web-list") + sizes::ARRIVE);
    run.click(cx, "Modrinth");
    assert_eq!(top(cx, "found-filters"), filters + sizes::ARRIVE);
    assert_eq!(head(cx), switch);
    cx.executor().advance_clock(motion::MOVE);
    assert_eq!(top(cx, "found-filters"), filters);
}

#[gpui_kit::test]
fn a_file_that_comes_fades_in_as_the_wait_for_it_closes(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    cx.update(|cx| cx.set_reduce_motion(false));
    let wait = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(motion::MOVE);
        run.step(cx, |_, _| ());
    };
    let asks_for_frames = |cx: &mut TestAppContext| {
        let window = run.open(cx);
        cx.update_window(window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            window.simulate_next_frame(cx) > 0
        })
        .unwrap()
    };
    let card = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            window.find(("web-title", 0usize)).bounds().top()
        })
    };
    wait(cx);
    run.came(cx, &["Shop-1.0.jar"]);
    let first = card(cx);
    wait(cx);
    assert!(first > card(cx), "the waiting words close above it");
    wait(cx);
    assert!(!asks_for_frames(cx));
    run.came(cx, &["Shop-1.0.jar", "Chairs-2.0.jar"]);
    assert!(asks_for_frames(cx), "only the new one fades in");
    wait(cx);
    assert!(!asks_for_frames(cx));
}
