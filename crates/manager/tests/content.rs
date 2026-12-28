//! The page of the mods, plugins and data packs of a server: its tabs and rows,
//! updates, what waits for the next start, turning off and taking out, taking
//! back, the start that fails after a change, the looking for updates, and the
//! keyboard.

use std::{cell::Cell, rc::Rc, time::Duration, time::SystemTime};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    content::{From, Item, ItemId, Kind, Left, Why},
    model::ServerKind,
    run::{RunState, StartError},
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    open_main_window,
};
use mcsm_ui::tokens::motion;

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
    // Taking the change back as a whole would give up that of LuckPerms too.
    assert_eq!(run.count(&Call::TakeBackContent(OAK.into())), 0);
    assert_eq!(run.changes().last().unwrap(), &["on CoreProtect"]);
    assert!(run.shows(cx, "5.5.2 → 5.5.4, 다음에 켤 때 바뀜"));
    assert!(run.has(cx, "CoreProtect 업데이트"));
    assert!(run.shows(cx, "바뀐 것 1개는 다시 시작하면 적용됩니다"));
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
