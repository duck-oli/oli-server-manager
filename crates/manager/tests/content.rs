//! The page of the mods, plugins and data packs of a server: its tabs and rows,
//! updates, what waits for the next start, turning off and taking out, taking
//! back, the start that fails after a change, the looking for updates, and the
//! keyboard.

use std::{cell::Cell, rc::Rc, time::Duration, time::SystemTime};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Background, Bounds, Entity, Hsla, Modifiers, Pixels,
    ScrollDelta, TestAppContext, VisualTestContext, Window, point, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    content::{
        Edit, From, Item, ItemId, Kind, Left, Told, Why,
        modrinth::{Found, Query, Sort},
    },
    core_change::{CoreWish, Seen},
    model::ServerKind,
    run::{RunState, StartError},
};
use mcsm_manager::{
    AppModel, Backend as _, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    open_main_window,
};
use mcsm_ui::tokens::{color, motion};

mod common;

const OAK: &str = "oak";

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

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop, cx);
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
    assert!(
        !run.has(cx, "월드"),
        "the tab of the worlds is not made yet"
    );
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
    assert_eq!(run.description(cx, "5.5.4"), "12월 24일");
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
    drop(run.backend.change_core(OAK, wish, Seen::stand_in(0), false));
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();

    run.click(cx, "콘텐츠");
    assert!(!run.has(cx, "목록으로"));
    assert!(run.has(cx, "데이터팩 찾기"));
}
