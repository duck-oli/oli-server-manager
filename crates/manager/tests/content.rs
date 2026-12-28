//! The page of the mods, plugins and data packs of a server: its tabs and rows,
//! updates, what waits for the next start, turning off and taking out, taking
//! back, the start that fails after a change, the looking for updates, and the
//! keyboard.

use std::{cell::Cell, cell::RefCell, path::PathBuf, rc::Rc, time::Duration, time::SystemTime};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, ExternalPaths, FileDropEvent, InputEvent as _,
    Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PathPromptOptions, PlatformInput,
    ScrollDelta, TestAppContext, VisualTestContext, Window, point, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    content::{Edit, From, Item, ItemId, Kind, Left, Looked, Told, Why},
    core_change::Why as WorldWhy,
    model::ServerKind,
    run::{RunState, StartError},
};
use mcsm_manager::{
    AppModel, Backend as _, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    open_main_window,
};
use mcsm_ui::tokens::motion;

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
    run.tab_to(cx, "플러그인 목록");
    for _ in 0..4 {
        run.press(cx, "down");
    }
    run.press(cx, "enter");
    // From "Modrinth에서 보기", the first that can be used, to "빼기".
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
    }
}

impl Run {
    fn type_text(&self, cx: &mut TestAppContext, field: &str, text: &str) {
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
fn a_data_pack_that_is_a_folder_can_be_chosen_too(cx: &mut TestAppContext) {
    let run = known_owner(cx);
    run.click(cx, "데이터팩");
    run.click(cx, "파일 넣기");
    run.backend.set_folders(&["지형"]);
    run.click(cx, "폴더 고르기");
    cx.simulate_path_prompt_response(|options: &PathPromptOptions| {
        assert!(options.directories && !options.files);
        Some(vec![PathBuf::from(r"D:\받은 것\지형")])
    });
    cx.run_until_parked();
    assert_eq!(run.changes(), [["put 지형"]]);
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
        run.type_text(cx, "다운로드 주소로 넣기", address);
        assert!(run.disabled(cx, "받기"), "{address}");
        // Nor with Enter.
        run.press(cx, "enter");
    }
    assert_eq!(run.count_of(|call| matches!(call, Call::LookAt(..))), 0);

    run.type_text(cx, "다운로드 주소로 넣기", "https://example.com/a.jar");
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
    run.type_text(cx, "다운로드 주소로 넣기", "https://example.com/a.jar");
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
    run.type_text(cx, "다운로드 주소로 넣기", "https://example.com/a.jar");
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
    run.type_text(cx, "다운로드 주소로 넣기", "https://example.com/a.jar");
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
    run.type_text(cx, "다운로드 주소로 넣기", "https://example.com/a.jar");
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
    assert!(run.shows(cx, "'하늘섬' 월드를 삭제할까요?"));
    assert_eq!(run.count_of(|call| matches!(call, Call::TrashWorld(..))), 0);
    run.answer(cx, "삭제");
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
    assert!(run.shows(cx, "'하늘섬' 월드를 삭제할까요?"));
    run.press(cx, "escape");
    run.tab_to(cx, "하늘섬 월드로 바꾸기");
    run.press(cx, "enter");
    assert!(run.shows(cx, "'하늘섬' 월드로 바꿀까요?"));
}
