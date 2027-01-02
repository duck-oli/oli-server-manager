//! What the host has of the launcher: the page "런처", and those who came and
//! are not on a whitelist, on the page of players. The model hides all of it
//! until the launcher is released.

mod common;

use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ClipboardItem, Context, Entity, ExternalPaths,
    FileDropEvent, InputEvent as _, TestAppContext, VisualTestContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    content::{Looked, facts::Facts},
    friends::{Asked, InTheWay, NotSent, OfWhat},
    install::Step,
    jobs::{JobState, JobView},
    model::ServerKind,
    people::{Account, Found, lists::Edit},
    run::RunState,
    web_files::WebFile,
};
use mcsm_link::Place;
use mcsm_manager::{
    AppModel, Desktop, Notification, Page,
    demo::{Call, DemoBackend, demo_added, demo_server_file},
    open_main_window,
};
use mcsm_ui::{
    bar::format_file_size,
    tokens::{motion, size},
};
use uuid::Uuid;

const LAB: &str = "lab";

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

/// One Fabric server, as the mockup has it.
fn lab() -> DemoBackend {
    DemoBackend::empty_mockup().with_server_kind(LAB, "모드 실험실", ServerKind::Fabric, "26.4.1")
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
    Run {
        backend,
        desktop,
        model,
    }
}

impl Run {
    fn window(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.read(|cx| self.model.read(cx).window())
            .expect("the window is open")
    }

    fn step<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let window = self.window(cx);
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

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| window.try_find_by_label(name).is_some())
    }

    fn description(&self, cx: &mut TestAppContext, name: &str) -> String {
        let window = self.window(cx);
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

    /// What is chosen in the box of this name.
    fn value(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            let found = window.find_by_label(name);
            found.value().unwrap_or_default().to_string()
        })
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.model.read(cx).page())
    }

    /// Presses the button of this name in the question that is open, once it
    /// takes a press.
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

    /// Replaces what is in the field of this name.
    fn type_in(&self, cx: &mut TestAppContext, name: &str, text: &str) {
        self.click(cx, name);
        self.press(cx, "ctrl-a");
        self.press(cx, "backspace");
        let window = self.window(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_input(text);
        cx.run_until_parked();
        self.step(cx, |_, _| ());
    }

    /// Lets go of these files on what has this name, as Explorer does.
    fn drop_on(&self, cx: &mut TestAppContext, on: &str, names: &[&str]) {
        let paths = names.iter().map(PathBuf::from).collect();
        let paths = ExternalPaths(paths);
        let position = self.step(cx, |window, cx| {
            let position = window.find_by_label(on).bounds().center();
            let entered = FileDropEvent::Entered { position, paths };
            window.dispatch_event(entered.to_platform_input(), cx);
            position
        });
        self.step(cx, |window, cx| {
            let submit = FileDropEvent::Submit { position };
            window.dispatch_event(submit.to_platform_input(), cx);
        });
    }

    /// What the clipboard holds.
    fn copied(&self, cx: &mut TestAppContext) -> String {
        let item = cx.read_from_clipboard();
        item.and_then(|item| item.text()).unwrap_or_default()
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

    /// Lets as long pass as it takes for those who came to be read anew.
    fn read_again(&self, cx: &mut TestAppContext) {
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        self.step(cx, |_, _| ());
    }

    /// Lets every write that waits through, the latest first.
    fn let_writes_through(&self, cx: &mut TestAppContext) {
        while self.backend.release_latest_friends_write() {
            cx.run_until_parked();
        }
        self.step(cx, |_, _| ());
    }

    fn model<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut AppModel, &mut Context<AppModel>) -> R,
    ) -> R {
        let result = cx.update(|cx| self.model.update(cx, f));
        cx.run_until_parked();
        self.step(cx, |_, _| ());
        result
    }

    /// The names that were put on the whitelist of the server.
    fn allowed(&self) -> Vec<String> {
        let calls = self.backend.calls().into_iter();
        calls
            .filter_map(|call| match call {
                Call::EditPeople(_, Edit::Allow(who)) => Some(who.name),
                _ => None,
            })
            .collect()
    }
}

fn came(name: &str, number: u128) -> Asked {
    Asked {
        name: name.to_string(),
        claimed: Uuid::from_u128(number),
        at: SystemTime::now(),
    }
}

/// The account the manager finds by the name.
fn found(backend: &DemoBackend, name: &str, number: u128) {
    let account = Account {
        name: name.to_string(),
        uuid: Uuid::from_u128(number),
    };
    backend.set_player_found(name, Found::Account(account));
}

#[gpui_kit::test]
fn before_the_release_nothing_of_the_launcher_is_shown(cx: &mut TestAppContext) {
    let backend = lab();
    backend.hide_launcher();
    backend.set_asked(LAB, vec![came("oli_friend", 1)]);
    let run = launch(cx, backend);

    assert!(!run.has(cx, "런처"));
    run.click(cx, "유저");
    assert!(!run.has(cx, "접속하려는 사람"));
    assert!(!run.has(cx, "oli_friend"));
    assert_eq!(run.description(cx, "유저"), "지금 보는 화면");
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Friends, cx))
    });
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Users);
}

#[gpui_kit::test]
fn who_came_is_counted_on_the_menu_and_named_on_the_tab_of_all(cx: &mut TestAppContext) {
    let backend = lab();
    backend.set_asked(LAB, vec![came("oli_friend", 1), came("dal_dal", 2)]);
    let run = launch(cx, backend);

    assert!(run.has(cx, "런처"));
    assert_eq!(run.description(cx, "유저"), "새 항목 2개");
    run.click(cx, "유저");
    let there = |cx: &mut TestAppContext| {
        assert!(run.has(cx, "접속하려는 사람"));
        for name in ["oli_friend", "dal_dal"] {
            assert!(run.has(cx, &format!("{name} 화이트리스트에 추가")));
            assert!(run.has(cx, &format!("{name} 지우기")));
        }
    };
    there(cx);
    for tab in ["OP", "화이트리스트", "밴"] {
        run.click(cx, tab);
        assert!(!run.has(cx, "접속하려는 사람"), "{tab}");
        assert!(!run.has(cx, "oli_friend 화이트리스트에 추가"), "{tab}");
    }
    // The menu still counts them there, and they are back with the tab.
    assert_eq!(run.description(cx, "유저"), "지금 보는 화면, 새 항목 2개");
    run.click(cx, "모두");
    there(cx);
}

#[gpui_kit::test]
fn one_who_came_is_let_in_by_the_name_as_one_who_is_typed_in(cx: &mut TestAppContext) {
    let backend = lab();
    backend.set_asked(LAB, vec![came("oli_friend", 5)]);
    found(&backend, "oli_friend", 5);
    let run = launch(cx, backend);
    run.click(cx, "유저");

    run.click(cx, "oli_friend 화이트리스트에 추가");

    let calls = run.backend.calls();
    let looked = Call::FindPlayer(LAB.to_string(), "oli_friend".to_string());
    assert!(calls.contains(&looked), "{calls:?}");
    assert_eq!(run.allowed(), ["oli_friend"]);
    assert!(!run.has(cx, "oli_friend 지우기"));
    assert!(run.has(cx, "oli_friend님을 화이트리스트에 넣었습니다"));

    // And back, to where they were.
    run.click(cx, "되돌리기");
    assert!(run.has(cx, "oli_friend 지우기"));
    assert_eq!(run.description(cx, "유저"), "지금 보는 화면, 새 항목 1개");
}

#[gpui_kit::test]
fn a_number_that_is_not_the_one_told_adds_nobody(cx: &mut TestAppContext) {
    for running in [false, true] {
        let backend = lab();
        backend.set_asked(LAB, vec![came("oli_friend", 9)]);
        found(&backend, "oli_friend", 5);
        if running {
            let since = SystemTime::now();
            backend.set_state(LAB, RunState::Running { since });
        }
        let run = launch(cx, backend);
        run.click(cx, "유저");

        run.click(cx, "oli_friend 화이트리스트에 추가");

        assert!(run.allowed().is_empty(), "{running}");
        assert!(
            run.has(cx, "알려 준 번호와 달라 넣지 않았습니다"),
            "{running}"
        );
        assert!(run.has(cx, "oli_friend 지우기"), "{running}");
    }
}

#[gpui_kit::test]
fn a_server_that_makes_numbers_of_names_takes_the_name(cx: &mut TestAppContext) {
    // Without accounts the number the server knows is not the one of the
    // account, which the launcher tells.
    let backend = lab();
    backend.set_asked(LAB, vec![came("oli_friend", 9)]);
    let run = launch(cx, backend);
    run.click(cx, "유저");

    run.click(cx, "oli_friend 화이트리스트에 추가");

    assert_eq!(run.allowed(), ["oli_friend"]);
}

#[gpui_kit::test]
fn one_who_came_can_be_taken_off_and_put_back(cx: &mut TestAppContext) {
    let backend = lab();
    backend.set_asked(LAB, vec![came("dal_dal", 2)]);
    let run = launch(cx, backend);
    run.click(cx, "유저");

    run.click(cx, "dal_dal 지우기");

    assert!(!run.has(cx, "접속하려는 사람"));
    assert!(run.has(cx, "dal_dal님을 지웠습니다"));
    assert!(run.allowed().is_empty());
    run.click(cx, "되돌리기");
    assert!(run.has(cx, "dal_dal 지우기"));
}

// The page "런처"

/// What the draft has: the server sends four files, and two mods are for
/// friends only.
fn draft() -> DemoBackend {
    let backend = lab();
    let server = vec![
        demo_server_file("winter.jar", "겨울도우미.jar", "1.2", 2, "host"),
        demo_server_file("fabric-api.jar", "Fabric API", "0.141.0", 2, "modrinth"),
        demo_server_file("create.jar", "Create", "6.2.1", 18, "modrinth"),
    ];
    backend.set_server_files(LAB, server, &[]);
    let own = vec![
        demo_added(Place::Mod, "sodium.jar", "Sodium", "0.8.2", 1, true),
        demo_added(Place::Mod, "modmenu.jar", "Mod Menu", "15.0.0", 1, false),
    ];
    backend.set_own_for_friends(LAB, own);
    backend
}

fn on_the_page(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    let run = launch(cx, backend);
    run.click(cx, "런처");
    run
}

fn own_names(run: &Run) -> Vec<(String, bool)> {
    let own = run.backend.own_for_friends(LAB).into_iter();
    own.map(|one| (one.title, one.must)).collect()
}

#[gpui_kit::test]
fn the_page_shows_what_friends_get_in_two_groups(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());

    assert_eq!(run.page(cx), Page::Friends);
    for there in [
        "친구에게 보이기",
        "초대 링크 복사",
        "초대 링크 메뉴",
        "서버와 함께",
        "친구에게만",
    ] {
        assert!(run.has(cx, there), "{there}");
    }
    assert_eq!(run.description(cx, "겨울도우미.jar"), "1.2, 내 PC에서 보냄");
    assert_eq!(run.description(cx, "Create"), "6.2.1, Modrinth");
    assert_eq!(run.description(cx, "Sodium"), "0.8.2, Modrinth");
    // What comes with the server is not chosen here.
    assert!(!run.has(cx, "Create 필수"));
    assert!(!run.has(cx, "Create 메뉴"));
    let sum = format!(
        "친구가 받는 파일 5개, {}",
        format_file_size(24 * 1024 * 1024)
    );
    assert!(run.has(cx, &sum), "{sum}");
    // A whole number of megabytes is said as one.
    assert!(run.has(cx, "내 PC에서 보냄 2 MB"));
}

#[gpui_kit::test]
fn what_changes_at_the_next_start_and_what_friends_take_themselves_is_said(
    cx: &mut TestAppContext,
) {
    let backend = draft();
    let server = vec![
        demo_server_file("boss.jar", "BossArena", "3.2", 3, "web"),
        demo_server_file("create.jar", "Create", "6.2.1", 18, "modrinth"),
    ];
    backend.set_server_files(LAB, server, &["create.jar"]);
    backend.set_own_for_friends(LAB, Vec::new());
    let run = on_the_page(cx, backend);

    assert_eq!(
        run.description(cx, "BossArena"),
        "3.2, 친구가 직접 받아야 합니다"
    );
    assert_eq!(
        run.description(cx, "Create"),
        "6.2.1, Modrinth, 다음에 켤 때 바뀜"
    );
    let size = format_file_size(18 * 1024 * 1024);
    let sum = format!("친구가 받는 파일 1개, {size}, 직접 받는 파일 1개");
    assert!(run.has(cx, &sum), "{sum}");
}

#[gpui_kit::test]
fn the_list_is_waited_for_and_an_empty_tab_says_so(cx: &mut TestAppContext) {
    let backend = draft();
    backend.hold_friends_lists();
    let run = on_the_page(cx, backend);

    assert!(run.has(cx, "파일을 확인하는 중"));
    run.backend.release_friends_lists();
    cx.run_until_parked();
    assert!(!run.has(cx, "파일을 확인하는 중"));
    assert!(run.has(cx, "Sodium"));
    for (tab, none) in [
        ("리소스팩", "리소스팩이 없습니다"),
        ("셰이더", "셰이더가 없습니다"),
    ] {
        run.click(cx, tab);
        assert!(run.has(cx, none), "{tab}");
    }
}

#[gpui_kit::test]
fn a_switch_and_a_tick_are_saved_as_they_are_changed(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    assert!(run.backend.friends_shown(LAB));

    run.click(cx, "친구에게 보이기");
    assert!(!run.backend.friends_shown(LAB));

    run.click(cx, "Mod Menu 필수");
    assert_eq!(
        own_names(&run),
        [("Sodium".to_string(), true), ("Mod Menu".to_string(), true)]
    );
    run.click(cx, "Sodium 필수");
    assert_eq!(
        own_names(&run),
        [
            ("Sodium".to_string(), false),
            ("Mod Menu".to_string(), true)
        ]
    );
}

#[gpui_kit::test]
fn what_is_taken_out_can_be_put_back(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());

    run.click(cx, "Sodium 메뉴");
    assert!(run.has(cx, "Modrinth에서 보기"));
    run.click(cx, "빼기");

    assert_eq!(own_names(&run), [("Mod Menu".to_string(), false)]);
    assert!(run.has(cx, "Sodium을 뺐습니다"));
    assert!(!run.has(cx, "Sodium 메뉴"));
    run.click(cx, "되돌리기");
    assert_eq!(own_names(&run).len(), 2);
    assert!(run.has(cx, "Sodium 메뉴"));
}

#[gpui_kit::test]
fn a_shader_for_friends_is_never_required_and_has_no_tick(cx: &mut TestAppContext) {
    let backend = draft();
    // As an earlier build could keep it.
    let shader = demo_added(
        Place::Shader,
        "complementary.zip",
        "Complementary",
        "5.5",
        14,
        true,
    );
    backend.set_own_for_friends(LAB, vec![shader]);
    let run = on_the_page(cx, backend);

    run.click(cx, "셰이더");

    assert!(run.has(cx, "Complementary 메뉴"));
    assert!(!run.has(cx, "Complementary 필수"));
}

#[gpui_kit::test]
fn files_that_are_let_go_of_on_the_page_are_put_in_and_taken_back(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());

    run.drop_on(cx, "서버와 함께", &[r"D:\받은 것\내 모드.jar"]);

    assert_eq!(own_names(&run).len(), 3);
    assert!(run.has(cx, "내 모드.jar를 넣었습니다"));
    run.click(cx, "되돌리기");
    assert_eq!(own_names(&run).len(), 2);
}

#[gpui_kit::test]
fn the_window_for_files_is_of_the_tab_it_was_opened_on(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "리소스팩");

    run.click(cx, "파일 넣기");

    assert!(run.has(cx, "리소스팩 파일 넣기"));
    assert!(run.has(cx, "파일을 여기에 놓으세요"));
    assert!(run.has(cx, "파일 고르기"));
    run.press(cx, "escape");
    assert!(!run.has(cx, "파일 고르기"));
}

#[gpui_kit::test]
fn what_is_found_is_put_in_for_friends(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());

    run.click(cx, "모드 찾기");
    assert!(run.has(cx, "목록으로"));
    assert!(run.has(cx, "Zoomify 넣기"));
    // What is for friends already is not offered.
    assert!(run.has(cx, "Sodium 넣음"));
    run.click(cx, "Zoomify 넣기");

    assert!(
        run.backend
            .own_for_friends(LAB)
            .iter()
            .any(|one| one.title == "Zoomify")
    );
    assert!(run.has(cx, "Zoomify를 넣었습니다"));
    assert!(run.has(cx, "Zoomify 넣음"));
    run.click(cx, "목록으로");
    assert!(run.has(cx, "Zoomify 메뉴"));
}

#[gpui_kit::test]
fn what_no_version_of_fits_is_said_to_be_so(cx: &mut TestAppContext) {
    let backend = draft();
    backend.set_friends_unfit("zoomify");
    let run = on_the_page(cx, backend);

    run.click(cx, "모드 찾기");
    run.click(cx, "Zoomify 넣기");

    assert!(run.has(cx, "이 서버에 맞는 것이 없습니다"));
    assert_eq!(own_names(&run).len(), 2);
}

#[gpui_kit::test]
fn packs_are_found_for_their_tab(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "리소스팩");

    run.click(cx, "리소스팩 찾기");
    run.click(cx, "Fresh Animations 넣기");

    let own = run.backend.own_for_friends(LAB);
    let pack = own.iter().find(|one| one.title == "Fresh Animations");
    assert_eq!(pack.map(|one| one.place), Some(Place::ResourcePack));
}

#[gpui_kit::test]
fn the_link_is_copied_with_how_many_servers_it_shows(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());

    run.click(cx, "초대 링크 복사");

    let link = run.copied(cx);
    assert!(link.starts_with("https://duck-oli.github.io/"), "{link}");
    assert!(run.has(cx, "초대 링크를 복사했습니다. 서버 1개가 보입니다"));
    run.click(cx, "친구에게 보이기");
    run.click(cx, "초대 링크 복사");
    assert!(run.has(cx, "초대 링크를 복사했습니다. 이 서버는 보이지 않습니다"));
}

#[gpui_kit::test]
fn a_new_link_asks_first_with_how_many_are_in_a_game(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "초대 링크 복사");
    let old = run.copied(cx);
    run.backend.set_playing(3);
    cx.run_until_parked();

    run.click(cx, "초대 링크 메뉴");
    run.click(cx, "링크 새로 만들기");

    assert!(run.has(cx, "초대 링크를 새로 만들까요?"));
    assert!(run.has(cx, "전에 준 링크로는 더 들어올 수 없습니다."));
    assert!(run.has(cx, "친구 3명의 접속이 끊깁니다."));
    run.backend.set_playing(5);
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert!(run.has(cx, "친구 5명의 접속이 끊깁니다."));
    // Nothing is made before the answer.
    assert_eq!(run.copied(cx), old);
    run.click(cx, "새로 만들기");
    assert_ne!(run.copied(cx), old);
    assert!(run.has(cx, "새 초대 링크를 복사했습니다"));
}

#[gpui_kit::test]
fn a_new_link_that_cuts_nobody_off_says_nothing_of_it(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    // Their launchers are open, and nobody plays.
    run.backend.set_friends(2);
    cx.run_until_parked();

    run.click(cx, "초대 링크 메뉴");
    run.click(cx, "링크 새로 만들기");

    assert!(run.has(cx, "전에 준 링크로는 더 들어올 수 없습니다."));
    for friends in [0, 2] {
        assert!(!run.has(cx, &format!("친구 {friends}명의 접속이 끊깁니다.")));
    }
    run.click(cx, "취소");
    assert!(!run.has(cx, "새로 만들기"));
}

#[gpui_kit::test]
fn what_is_in_the_way_of_friends_is_said_and_taken_away(cx: &mut TestAppContext) {
    let backend = draft();
    backend.set_in_the_way(
        LAB,
        InTheWay {
            open_to_all: true,
            refuses_proxies: true,
            voice_host: true,
        },
    );
    let since = SystemTime::now();
    backend.set_state(LAB, RunState::Running { since });
    let run = on_the_page(cx, backend);

    assert!(run.has(cx, "링크가 있으면 누구나 들어올 수 있습니다"));
    let proxies = "prevent-proxy-connections 때문에 친구가 못 들어옵니다";
    assert!(run.has(cx, proxies));
    assert!(run.has(cx, "voice_host 때문에 친구의 음성 채팅이 안 될 수 있습니다"));
    run.click(cx, "설정 끄기");
    assert!(!run.has(cx, proxies));
    assert!(run.has(cx, "다시 시작하면 적용됩니다"));
}

#[gpui_kit::test]
fn the_recommended_settings_are_saved_as_they_are_changed(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "기본 설정");

    for there in ["모드 로더", "추천 메모리", "추천 JVM 옵션", "6 GB"] {
        assert!(run.has(cx, there), "{there}");
    }
    // The buttons for files are of the lists.
    assert!(!run.has(cx, "파일 넣기"));
    assert!(!run.has(cx, "모드 찾기"));

    run.type_in(cx, "추천 JVM 옵션", "-XX:+UseZGC");
    assert_eq!(run.backend.friends_defaults(LAB).jvm, "-XX:+UseZGC");

    // The click puts it in the middle, and the key moves it one step.
    run.click(cx, "추천 메모리");
    assert_eq!(run.backend.friends_defaults(LAB).memory_mb, Some(7168));
    run.press(cx, "right");
    assert_eq!(run.backend.friends_defaults(LAB).memory_mb, Some(8192));
    assert!(run.has(cx, "8 GB"));
}

/// A recommendation was changed once more while the first change is written.
fn with_one_that_waits(cx: &mut TestAppContext) -> Run {
    let run = on_the_page(cx, draft());
    run.click(cx, "기본 설정");
    run.backend.hold_friends_writes();
    run.type_in(cx, "추천 JVM 옵션", "-Xss1M");
    run.type_in(cx, "추천 JVM 옵션", "-Xss2M");
    run
}

/// The close button of the window.
fn close(run: &Run, cx: &mut TestAppContext) {
    let window = run.window(cx);
    let model = run.model.clone();
    cx.update_window(window, |_, window, cx| {
        model.update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
}

fn let_through_without_a_window(run: &Run, cx: &mut TestAppContext) {
    while run.backend.release_latest_friends_write() {
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn a_recommendation_that_waits_is_written_after_the_window_is_gone(cx: &mut TestAppContext) {
    let run = with_one_that_waits(cx);
    let since = SystemTime::now();
    run.backend.set_state(LAB, RunState::Running { since });
    cx.run_until_parked();
    close(&run, cx);
    assert!(cx.read(|cx| run.model.read(cx).window()).is_none());

    let_through_without_a_window(&run, cx);

    assert_eq!(run.backend.friends_defaults(LAB).jvm, "-Xss2M");
}

#[gpui_kit::test]
fn the_end_waits_for_a_recommendation_that_is_not_written(cx: &mut TestAppContext) {
    let run = with_one_that_waits(cx);

    run.model(cx, |model, cx| model.quit_from_tray(cx));

    assert_eq!(run.desktop.quits.get(), 0);
    let_through_without_a_window(&run, cx);
    assert_eq!(run.backend.friends_defaults(LAB).jvm, "-Xss2M");
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn an_update_waits_for_a_recommendation_that_is_not_written(cx: &mut TestAppContext) {
    let run = with_one_that_waits(cx);
    // The page itself holds an update up as long as it is open.
    run.click(cx, "현황");
    let held = |cx: &mut TestAppContext| cx.read(|cx| run.model.read(cx).holds_update(cx));

    assert_eq!(held(cx), Some("잠시 뒤 바꿉니다"));
    run.let_writes_through(cx);

    assert_eq!(run.backend.friends_defaults(LAB).jvm, "-Xss2M");
    assert_eq!(held(cx), None);
}

#[gpui_kit::test]
fn a_recommendation_that_cannot_be_saved_is_told_and_not_shown(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "기본 설정");
    run.backend
        .fail_next_choice(mcsm_core::Error::UnknownServer(LAB.to_string()));

    run.click(cx, "추천 메모리");

    assert!(run.has(cx, "저장하지 못했습니다"));
    assert!(run.has(cx, "6 GB"), "what is kept");
}

#[gpui_kit::test]
fn the_loader_of_another_core_is_that_of_the_server(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "기본 설정");
    run.click(cx, "모드 로더");
    run.click(cx, "Fabric 2.0");
    assert_eq!(
        run.backend.friends_defaults(LAB).loader.as_deref(),
        Some("2.0")
    );
    assert_eq!(run.value(cx, "모드 로더"), "Fabric 2.0");

    // The core is changed on its own page.
    run.click(cx, "현황");
    run.backend.change_config(LAB, |config| {
        config.kind = ServerKind::NeoForge;
        config.game = "1.21.11".to_string();
    });
    run.model(cx, |model, cx| model.reload(cx));
    run.click(cx, "런처");
    assert_eq!(run.value(cx, "모드 로더"), "NeoForge 0.18.4");

    // What else is recommended is changed, and the way back finds the choice.
    run.click(cx, "추천 메모리");
    run.click(cx, "현황");
    run.backend.change_config(LAB, |config| {
        config.kind = ServerKind::Fabric;
        config.game = "26.4.1".to_string();
    });
    run.model(cx, |model, cx| model.reload(cx));
    run.click(cx, "런처");
    assert_eq!(run.value(cx, "모드 로더"), "Fabric 2.0");
    assert!(run.has(cx, "7 GB"));
}

#[gpui_kit::test]
fn a_change_that_does_not_work_is_told(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.backend
        .fail_next_choice(mcsm_core::Error::UnknownServer(LAB.to_string()));

    run.click(cx, "친구에게 보이기");

    assert!(run.has(cx, "바꾸지 못했습니다"));
    assert!(run.backend.friends_shown(LAB));
}

#[gpui_kit::test]
fn the_keyboard_stays_with_the_one_who_came_that_it_is_on(cx: &mut TestAppContext) {
    let backend = lab();
    backend.set_asked(LAB, vec![came("dal_dal", 2), came("bam_bam", 3)]);
    let run = launch(cx, backend);
    run.click(cx, "유저");

    for button in ["화이트리스트에 추가", "지우기"] {
        let (newer, dal, bam) = (
            came("oli_friend", 1),
            came("dal_dal", 2),
            came("bam_bam", 3),
        );
        run.backend.set_asked(LAB, vec![dal.clone(), bam.clone()]);
        run.read_again(cx);
        let mine = format!("dal_dal {button}");
        run.tab_to(cx, &mine);

        // A newer one comes in front.
        run.backend
            .set_asked(LAB, vec![newer.clone(), dal, bam.clone()]);
        run.read_again(cx);
        assert!(run.focused(cx, &mine), "{button}");

        // That one is gone.
        run.backend.set_asked(LAB, vec![newer, bam]);
        run.read_again(cx);
        for name in ["oli_friend", "bam_bam"] {
            for other in ["화이트리스트에 추가", "지우기"] {
                let other = format!("{name} {other}");
                assert!(!run.focused(cx, &other), "{other}");
            }
        }
    }
}

#[gpui_kit::test]
fn what_is_pressed_last_is_what_is_saved(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.backend.hold_friends_writes();

    run.click(cx, "친구에게 보이기");
    run.click(cx, "친구에게 보이기");
    run.click(cx, "Mod Menu 필수");
    run.click(cx, "Mod Menu 필수");
    run.let_writes_through(cx);

    assert!(run.backend.friends_shown(LAB));
    assert_eq!(
        own_names(&run),
        [
            ("Sodium".to_string(), true),
            ("Mod Menu".to_string(), false)
        ]
    );
}

#[gpui_kit::test]
fn an_older_reading_does_not_come_over_a_newer_press(cx: &mut TestAppContext) {
    let backend = draft();
    let open_to_all = InTheWay {
        open_to_all: true,
        ..InTheWay::default()
    };
    backend.set_in_the_way(LAB, open_to_all);
    let run = on_the_page(cx, backend);
    let shown = "링크가 있으면 누구나 들어올 수 있습니다";
    assert!(run.has(cx, shown));
    // The server starts, and the page reads anew.
    run.backend.hold_friends_choices();
    let since = SystemTime::now();
    run.backend.set_state(LAB, RunState::Running { since });
    cx.run_until_parked();

    run.click(cx, "친구에게 보이기");
    assert!(!run.has(cx, shown));
    run.backend.release_oldest_friends_choices();
    cx.run_until_parked();

    assert!(!run.has(cx, shown));
}

#[gpui_kit::test]
fn what_is_chosen_and_not_sent_says_why_and_is_not_counted(cx: &mut TestAppContext) {
    let backend = draft();
    let own = vec![
        demo_added(Place::Mod, "sodium.jar", "Sodium", "0.8.2", 1, true),
        demo_added(Place::Mod, "modmenu.jar", "Mod Menu", "15.0.0", 1, false),
        // The very file the server has.
        demo_added(Place::Mod, "create.jar", "내 Create", "6.2.1", 18, true),
    ];
    backend.set_own_for_friends(LAB, own);
    backend.set_friends_unsent(LAB, "sodium.jar", NotSent::Gone);
    backend.set_friends_unsent(LAB, "modmenu.jar", NotSent::OnServer);
    let run = on_the_page(cx, backend);

    assert_eq!(run.description(cx, "Sodium"), "0.8.2, 파일이 없습니다");
    assert_eq!(
        run.description(cx, "Mod Menu"),
        "15.0.0, 서버에 이미 있습니다"
    );
    assert_eq!(
        run.description(cx, "내 Create"),
        "6.2.1, 서버에 이미 있습니다"
    );
    assert_eq!(run.description(cx, "Create"), "6.2.1, Modrinth");
    // They can still be taken out.
    assert!(run.has(cx, "Sodium 메뉴"));
    assert_eq!(run.description(cx, "모드"), "3개");
    let size = format_file_size(22 * 1024 * 1024);
    let sum = format!("친구가 받는 파일 3개, {size}");
    assert!(run.has(cx, &sum), "{sum}");
}

#[gpui_kit::test]
fn a_new_link_is_one_exchange_until_it_is_saved(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "초대 링크 복사");
    let old = run.copied(cx);
    run.backend.hold_friends_writes();
    run.click(cx, "초대 링크 메뉴");
    run.click(cx, "링크 새로 만들기");
    run.click(cx, "새로 만들기");

    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    run.click(cx, "초대 링크 복사");
    assert_eq!(run.copied(cx), "");
    run.click(cx, "초대 링크 메뉴");
    assert!(!run.has(cx, "링크 새로 만들기"));

    run.let_writes_through(cx);
    let new = run.copied(cx);
    assert!(!new.is_empty() && new != old);
    assert!(run.has(cx, "새 초대 링크를 복사했습니다"));
    run.click(cx, "초대 링크 메뉴");
    assert!(run.has(cx, "링크 새로 만들기"));
}

#[gpui_kit::test]
fn the_question_at_the_end_waits_behind_a_new_link(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.backend.set_playing(3);
    cx.run_until_parked();
    run.click(cx, "초대 링크 메뉴");
    run.click(cx, "링크 새로 만들기");

    run.model(cx, |model, cx| model.quit_from_tray(cx));

    let end = "매니저를 끝낼까요?";
    assert!(!run.has(cx, end));
    run.backend.hold_friends_writes();
    run.click(cx, "새로 만들기");
    assert!(!run.has(cx, end));
    run.let_writes_through(cx);
    assert!(run.has(cx, end));
}

#[gpui_kit::test]
fn the_settings_of_a_server_fill_its_fields_while_another_is_written(cx: &mut TestAppContext) {
    let backend = draft().with_server_kind("snow", "눈 서버", ServerKind::Fabric, "26.4.1");
    let run = on_the_page(cx, backend);
    run.click(cx, "기본 설정");
    run.backend.hold_friends_writes();
    run.type_in(cx, "추천 JVM 옵션", "-Xss1M");

    run.model(cx, |model, cx| model.select("snow", cx));
    run.click(cx, "기본 설정");

    assert!(!run.has(cx, "파일을 확인하는 중"));
    for there in ["모드 로더", "추천 메모리", "6 GB"] {
        assert!(run.has(cx, there), "{there}");
    }
    run.let_writes_through(cx);
    assert_eq!(run.backend.friends_defaults(LAB).jvm, "-Xss1M");
    assert_eq!(run.backend.friends_defaults("snow").jvm, "");
}

#[gpui_kit::test]
fn an_option_that_is_not_sent_is_named_below_the_field(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "기본 설정");

    run.type_in(cx, "추천 JVM 옵션", "-XX:+UseZGC -javaagent:a.jar");

    assert!(run.has(cx, "보내지 않는 옵션: -javaagent:a.jar"));
    assert!(!run.has(cx, "보내지 않는 옵션: -XX:+UseZGC"));
    run.type_in(cx, "추천 JVM 옵션", "-XX:+UseZGC");
    assert!(!run.has(cx, "보내지 않는 옵션: -javaagent:a.jar"));
}

#[gpui_kit::test]
fn nobody_is_said_only_where_those_who_came_do_not_stand(cx: &mut TestAppContext) {
    let backend = lab();
    backend.set_asked(LAB, vec![came("oli_friend", 1)]);
    let run = launch(cx, backend);
    run.click(cx, "유저");

    assert!(!run.has(cx, "아무도 없습니다"));
    for tab in ["OP", "화이트리스트", "밴"] {
        run.click(cx, tab);
        assert!(run.has(cx, "아무도 없습니다"), "{tab}");
    }
    run.click(cx, "모두");
    run.click(cx, "oli_friend 지우기");
    assert!(run.has(cx, "아무도 없습니다"));
}

#[gpui_kit::test]
fn a_copy_that_an_exchange_overtakes_writes_nothing(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.backend.hold_friends_count();
    run.click(cx, "초대 링크 복사");
    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    run.click(cx, "초대 링크 메뉴");
    run.click(cx, "링크 새로 만들기");

    run.backend.release_friends_count();
    cx.run_until_parked();
    run.step(cx, |_, _| ());

    assert_eq!(run.copied(cx), "");
    assert!(!run.has(cx, "초대 링크를 복사했습니다. 서버 1개가 보입니다"));
}

#[gpui_kit::test]
fn the_end_asks_with_the_friends_there_are_when_it_asks(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.backend.set_playing(3);
    cx.run_until_parked();
    run.click(cx, "초대 링크 메뉴");
    run.click(cx, "링크 새로 만들기");
    run.model(cx, |model, cx| model.quit_from_tray(cx));
    run.backend.hold_friends_writes();
    run.click(cx, "새로 만들기");

    run.backend.set_playing(1);
    run.let_writes_through(cx);

    assert!(run.has(cx, "매니저를 끝낼까요?"));
    assert!(run.has(cx, "1명의 접속이 끊깁니다."));
    assert!(!run.has(cx, "3명의 접속이 끊깁니다."));
}

#[gpui_kit::test]
fn the_question_of_the_downloads_waits_behind_a_new_link(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.backend.set_jobs(vec![JobView {
        id: 1,
        title: "참나무".into(),
        step: Step::Download,
        done: 1,
        total: Some(2),
        state: JobState::Active,
        server_id: None,
        warnings: Vec::new(),
    }]);
    cx.run_until_parked();
    run.click(cx, "초대 링크 메뉴");
    run.click(cx, "링크 새로 만들기");
    run.model(cx, |model, cx| model.quit_from_tray(cx));
    run.backend.hold_friends_writes();
    run.click(cx, "새로 만들기");

    let cancel = "받는 중인 파일을 취소하고 끝낼까요?";
    assert!(!run.has(cx, cancel));
    run.let_writes_through(cx);
    assert!(run.has(cx, cancel));
}

#[gpui_kit::test]
fn what_is_left_out_says_its_own_reason_and_no_origin(cx: &mut TestAppContext) {
    let backend = draft();
    let own = ["a", "b", "c"].map(|name| {
        let file = format!("{name}.jar");
        demo_added(Place::Mod, &file, name, "1.0", 1, true)
    });
    backend.set_own_for_friends(LAB, own.to_vec());
    backend.set_friends_unsent(LAB, "a.jar", NotSent::NameTaken);
    backend.set_friends_unsent(LAB, "b.jar", NotSent::TooLarge);
    backend.set_friends_unsent(LAB, "c.jar", NotSent::TooMany);
    let run = on_the_page(cx, backend);

    let mut said = |name| run.description(cx, name);
    assert_eq!(said("a"), "1.0, 같은 이름의 파일이 서버에 있습니다");
    assert_eq!(said("b"), "1.0, 너무 커서 보내지 못합니다");
    assert_eq!(said("c"), "1.0, 파일이 너무 많아 보내지 못합니다");
}

#[gpui_kit::test]
fn an_older_answer_on_what_is_sent_does_not_count(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    let before = run.description(cx, "모드");
    run.backend.set_server_files(
        LAB,
        vec![demo_server_file("a.jar", "A", "1", 1, "web")],
        &[],
    );
    // The server starts, and the page reads anew.
    run.backend.hold_friends_lists();
    let since = SystemTime::now();
    run.backend.set_state(LAB, RunState::Running { since });
    cx.run_until_parked();
    run.click(cx, "친구에게 보이기");

    // The older answer comes, and the one after it waits.
    run.backend.release_friends_lists();
    run.backend.hold_friends_lists();
    cx.run_until_parked();
    run.step(cx, |_, _| ());

    assert_eq!(run.description(cx, "모드"), before);
    run.backend.release_friends_lists();
    cx.run_until_parked();
    run.step(cx, |_, _| ());
    assert_ne!(run.description(cx, "모드"), before);
}

#[gpui_kit::test]
fn the_options_that_are_not_sent_stand_in_one_line(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "기본 설정");
    let long = "-javaagent:".to_string() + &"a".repeat(90) + ".jar";

    run.type_in(cx, "추천 JVM 옵션", &format!("{long} -XX:+UseZGC -Xss1M"));

    let said = format!("보내지 않는 옵션: {long}, -Xss1M");
    assert!(run.has(cx, &said), "{said}");
    run.step(cx, |window, cx| {
        let line = window.find("friends-jvm-unsent").bounds();
        assert!(line.size.height < gpui_kit::px(30.), "{line:?}");
        window.hover("friends-jvm-unsent", cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    run.step(cx, |window, _| assert!(window.try_find("tip").is_some()));
}

// Finding

/// What a file of the downloads folder is on its card.
fn downloaded(name: &str) -> WebFile {
    WebFile {
        path: PathBuf::from(r"D:\받은 것").join(name),
        name: name.to_string(),
        size: 3 << 20,
        page: None,
    }
}

/// The finding of mods for friends, with CurseForge chosen.
fn curseforge(cx: &mut TestAppContext) -> Run {
    let run = on_the_page(cx, draft());
    run.click(cx, "모드 찾기");
    run.click(cx, "CurseForge");
    run
}

/// The downloads folder has these now.
fn has_come(run: &Run, cx: &mut TestAppContext, names: &[&str]) {
    let files = names.iter().map(|name| downloaded(name)).collect();
    run.backend.set_came(files);
    cx.run_until_parked();
}

const MODS_AT_CURSEFORGE: &str = "https://www.curseforge.com/minecraft/search?class=mc-mods";
const WAITING: &str = "받은 파일을 기다리는 중";

#[gpui_kit::test]
fn curseforge_is_chosen_in_the_finding_as_in_contents(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "모드 찾기");
    assert!(run.has(cx, "모드 이름으로 찾기"));

    run.click(cx, "CurseForge");

    assert!(run.has(cx, "CurseForge 열기"));
    // Nothing that cannot be used, and nothing opened or watched unasked.
    for gone in ["모드 이름으로 찾기", "모험", "Zoomify 넣기", "4개"] {
        assert!(!run.has(cx, gone), "{gone}");
    }
    assert_eq!(cx.opened_url(), None);
    assert_eq!(run.backend.watching(), 0);

    run.click(cx, "CurseForge 열기");
    assert_eq!(cx.opened_url().as_deref(), Some(MODS_AT_CURSEFORGE));
    assert!(run.has(cx, WAITING));

    run.click(cx, "Modrinth");
    assert!(run.has(cx, "모드 이름으로 찾기"));
    assert!(!run.has(cx, "CurseForge 열기"));
}

#[gpui_kit::test]
fn the_page_of_curseforge_is_that_of_the_tab(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    for (tab, class) in [("리소스팩", "texture-packs"), ("셰이더", "shaders")] {
        run.click(cx, tab);
        run.click(cx, &format!("{tab} 찾기"));
        run.click(cx, "CurseForge");
        run.click(cx, "CurseForge 열기");
        let page = format!("https://www.curseforge.com/minecraft/search?class={class}");
        assert_eq!(cx.opened_url(), Some(page));
        run.click(cx, "목록으로");
    }
}

#[gpui_kit::test]
fn a_file_got_by_hand_goes_in_for_friends_and_can_be_taken_back(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    has_come(&run, cx, &["bossarena.jar"]);
    assert_eq!(own_names(&run).len(), 2, "nothing goes in unasked");

    run.click(cx, "bossarena.jar 넣기");

    assert!(own_names(&run).contains(&("bossarena.jar".to_string(), true)));
    assert!(run.has(cx, "bossarena.jar를 넣었습니다"));
    // Put in, it is not offered again, and CurseForge stays in front.
    assert!(!run.has(cx, "bossarena.jar 넣기"));
    assert!(run.has(cx, "CurseForge 열기"));

    run.click(cx, "되돌리기");
    assert_eq!(own_names(&run).len(), 2);
    assert!(run.has(cx, "bossarena.jar 넣기"));
}

#[gpui_kit::test]
fn the_keyboard_is_kept_when_the_card_of_a_file_that_went_in_is_gone(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    has_come(&run, cx, &["a.jar"]);
    run.tab_to(cx, "a.jar 넣기");

    run.press(cx, "enter");

    assert!(!run.has(cx, "a.jar 넣기"));
    assert!(run.focused(cx, "CurseForge 열기"));
}

#[gpui_kit::test]
fn a_file_that_does_not_go_in_stays_on_offer(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    has_come(&run, cx, &["notamod.zip"]);

    run.click(cx, "notamod.zip 넣기");

    assert!(run.has(cx, "넣지 못했습니다"));
    assert_eq!(own_names(&run).len(), 2);
    // The window that says why, which has the focus.
    run.press(cx, "escape");
    assert!(run.has(cx, "notamod.zip 넣기"));
}

#[gpui_kit::test]
fn a_file_that_is_going_in_is_not_asked_for_twice(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    has_come(&run, cx, &["a.jar", "b.jar"]);
    run.backend.hold_friends_writes();

    run.click(cx, "a.jar 넣기");

    let disabled = |cx: &mut TestAppContext, name: &str| {
        run.step(cx, |window, _| window.find_by_label(name).disabled())
    };
    assert_eq!(disabled(cx, "a.jar 넣기"), Some(true));
    assert_eq!(disabled(cx, "b.jar 넣기"), Some(true));
    run.let_writes_through(cx);
    assert_ne!(disabled(cx, "b.jar 넣기"), Some(true));
    assert!(!run.has(cx, "a.jar 넣기"));
}

// A file that is told not to be for friends

const MAY_NOT_RUN: &str = "이 서버에서 켜지지 않을 수 있습니다.";

/// A file of this name that says it is a mod for this loader.
fn made_for(name: &str, loader: &'static str) -> Looked {
    Looked {
        from: PathBuf::new(),
        name: name.to_string(),
        title: name.to_string(),
        version: None,
        kinds: Vec::new(),
        known: None,
        has: None,
        fits: true,
        page: None,
        curseforge: false,
        sha512: None,
        has_sha512: None,
        facts: Facts {
            loaders: vec![loader],
            ..Facts::default()
        },
        coming: None,
    }
}

/// The page of the launcher, where "old.jar" says it is for Forge.
fn with_a_forge_file(cx: &mut TestAppContext) -> Run {
    let backend = draft();
    backend.set_looked("old.jar", made_for("old.jar", "forge"));
    on_the_page(cx, backend)
}

fn has_own(run: &Run, name: &str) -> bool {
    own_names(run).iter().any(|(title, _)| title == name)
}

#[gpui_kit::test]
fn a_file_that_may_not_run_is_asked_about_before_it_goes_in(cx: &mut TestAppContext) {
    let run = with_a_forge_file(cx);

    run.drop_on(cx, "서버와 함께", &[r"D:\받은 것\old.jar"]);

    assert!(run.has(cx, "old.jar를 넣을까요?"));
    assert!(run.has(cx, MAY_NOT_RUN));
    assert!(!has_own(&run, "old.jar"));
    run.answer(cx, "취소");
    assert!(!run.has(cx, "old.jar를 넣을까요?"));
    assert!(!has_own(&run, "old.jar"));

    run.drop_on(cx, "서버와 함께", &[r"D:\받은 것\old.jar"]);
    run.answer(cx, "넣기");

    assert!(has_own(&run, "old.jar"));
    assert!(run.has(cx, "old.jar를 넣었습니다"));
}

#[gpui_kit::test]
fn what_is_refused_does_not_keep_the_others_out(cx: &mut TestAppContext) {
    let run = with_a_forge_file(cx);

    let files = [r"D:\받은 것\old.jar", r"D:\받은 것\quiet.jar"];
    run.drop_on(cx, "서버와 함께", &files);
    run.answer(cx, "취소");

    // One that says nothing of itself goes in as it is.
    assert!(has_own(&run, "quiet.jar"));
    assert!(!has_own(&run, "old.jar"));
    assert!(run.has(cx, "quiet.jar를 넣었습니다"));
}

#[gpui_kit::test]
fn the_window_for_files_asks_too(cx: &mut TestAppContext) {
    let run = with_a_forge_file(cx);
    run.click(cx, "파일 넣기");

    run.drop_on(cx, "파일을 여기에 놓으세요", &[r"D:\받은 것\old.jar"]);

    assert!(run.has(cx, "old.jar를 넣을까요?"));
    assert!(!run.has(cx, "파일 고르기"));
}

#[gpui_kit::test]
fn a_file_got_from_curseforge_is_asked_about_too(cx: &mut TestAppContext) {
    let backend = draft();
    backend.set_looked("old.jar", made_for("old.jar", "forge"));
    let run = on_the_page(cx, backend);
    run.click(cx, "모드 찾기");
    run.click(cx, "CurseForge");
    run.click(cx, "CurseForge 열기");
    has_come(&run, cx, &["old.jar"]);

    run.click(cx, "old.jar 넣기");
    assert!(run.has(cx, "old.jar를 넣을까요?"));
    run.answer(cx, "취소");

    // It stays on offer.
    assert!(!has_own(&run, "old.jar"));
    run.click(cx, "old.jar 넣기");
    run.answer(cx, "넣기");
    assert!(has_own(&run, "old.jar"));
    assert!(!run.has(cx, "old.jar 넣기"));
}

#[gpui_kit::test]
fn nothing_is_asked_or_put_in_once_the_page_is_left(cx: &mut TestAppContext) {
    let run = with_a_forge_file(cx);
    run.backend.hold_looks();
    run.drop_on(cx, "서버와 함께", &[r"D:\받은 것\old.jar"]);

    run.click(cx, "현황");
    run.backend.release_looks();
    cx.run_until_parked();

    assert!(!run.has(cx, "old.jar를 넣을까요?"));
    assert!(!has_own(&run, "old.jar"));
}

#[gpui_kit::test]
fn the_question_is_closed_when_the_page_is_left(cx: &mut TestAppContext) {
    let run = with_a_forge_file(cx);
    run.drop_on(cx, "서버와 함께", &[r"D:\받은 것\old.jar"]);
    assert!(run.has(cx, "old.jar를 넣을까요?"));

    run.model(cx, |model, cx| model.open(Page::Overview, cx));

    assert!(!run.has(cx, "old.jar를 넣을까요?"));
    assert!(!has_own(&run, "old.jar"));
    // And it can be chosen anew.
    run.model(cx, |model, cx| model.open(Page::Friends, cx));
    run.drop_on(cx, "서버와 함께", &[r"D:\받은 것\old.jar"]);
    assert!(run.has(cx, "old.jar를 넣을까요?"));
}

#[gpui_kit::test]
fn no_other_files_are_taken_while_one_is_looked_at(cx: &mut TestAppContext) {
    let run = with_a_forge_file(cx);
    run.backend.hold_looks();
    run.drop_on(cx, "서버와 함께", &[r"D:\받은 것\old.jar"]);

    run.drop_on(cx, "서버와 함께", &[r"D:\받은 것\quiet.jar"]);

    assert!(run.has(cx, "바꾸는 중입니다"));
    run.backend.release_looks();
    cx.run_until_parked();
    run.answer(cx, "넣기");
    assert!(has_own(&run, "old.jar"));
    assert!(!has_own(&run, "quiet.jar"));
    // And they are taken again once that is done.
    run.drop_on(cx, "서버와 함께", &[r"D:\받은 것\quiet.jar"]);
    assert!(has_own(&run, "quiet.jar"));
}

#[gpui_kit::test]
fn a_put_that_takes_the_place_of_one_says_that_it_was_changed(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());

    run.drop_on(cx, "서버와 함께", &[r"D:\받은 것\sodium.jar"]);
    run.answer(cx, "바꾸기");

    assert!(run.has(cx, "sodium.jar 1.0으로 바꿨습니다"));
    run.click(cx, "되돌리기");
    assert!(has_own(&run, "Sodium"));
    assert!(!has_own(&run, "sodium.jar"));
}

#[gpui_kit::test]
fn a_file_that_takes_the_place_of_one_is_asked_about_first(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    let before = own_names(&run);

    for (file, title, stays) in [
        ("sodium.jar", "Sodium을 바꿀까요?", "계속 필수입니다."),
        (
            "modmenu.jar",
            "Mod Menu를 바꿀까요?",
            "계속 필수가 아닙니다.",
        ),
    ] {
        run.drop_on(cx, "서버와 함께", &[file]);
        assert!(run.has(cx, title), "{title}");
        assert!(run.has(cx, stays), "{stays}");
        assert!(!run.has(cx, MAY_NOT_RUN));
        run.answer(cx, "취소");
        assert_eq!(own_names(&run), before, "nothing without a yes");
    }

    run.drop_on(cx, "서버와 함께", &["sodium.jar"]);
    run.answer(cx, "바꾸기");
    let now = own_names(&run);
    assert!(now.contains(&("sodium.jar".to_string(), true)), "{now:?}");
    assert_eq!(now.len(), 2);
    // What takes nobody's place goes in as before.
    run.drop_on(cx, "서버와 함께", &["quiet.jar"]);
    assert!(has_own(&run, "quiet.jar"));
}

#[gpui_kit::test]
fn one_that_may_not_run_and_takes_a_place_is_asked_about_once(cx: &mut TestAppContext) {
    let backend = draft();
    backend.set_looked("sodium.jar", made_for("sodium.jar", "forge"));
    let run = on_the_page(cx, backend);

    run.drop_on(cx, "서버와 함께", &["sodium.jar"]);

    assert!(run.has(cx, "Sodium을 바꿀까요?"));
    assert!(run.has(cx, MAY_NOT_RUN));
    assert!(run.has(cx, "계속 필수입니다."));
    run.answer(cx, "바꾸기");
    assert!(has_own(&run, "sodium.jar"));
    assert!(!has_own(&run, "Sodium"));
}

#[gpui_kit::test]
fn the_downloads_are_watched_no_longer_once_the_finding_is_left(cx: &mut TestAppContext) {
    let run = curseforge(cx);
    run.click(cx, "CurseForge 열기");
    assert_eq!(run.backend.watching(), 1);
    run.click(cx, "목록으로");
    assert_eq!(run.backend.watching(), 0);

    // And once the page is left for another.
    run.click(cx, "모드 찾기");
    run.click(cx, "CurseForge");
    run.click(cx, "CurseForge 열기");
    assert_eq!(run.backend.watching(), 1);
    run.click(cx, "현황");
    assert_eq!(run.backend.watching(), 0);
}

#[gpui_kit::test]
fn no_room_stands_above_the_first_heading_of_what_narrows(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "모드 찾기");

    run.step(cx, |window, _| {
        let card = window.find("friends-found-filters").bounds();
        let heading = window.find("found-categories").bounds();
        assert_eq!(heading.top(), card.top() + size::FOUND_PAD);
    });
}

#[gpui_kit::test]
fn the_line_of_the_keyboard_around_a_name_keeps_off_the_words_below(cx: &mut TestAppContext) {
    let run = on_the_page(cx, draft());
    run.click(cx, "모드 찾기");

    let name = "Sodium Modrinth에서 보기";
    run.tab_to(cx, name);

    run.step(cx, |window, _| {
        let link = window.find_by_label(name).bounds();
        let line = window.find("found-name-mark").bounds();
        let below = window.find(("found-description", 0usize)).bounds();
        assert!(line.bottom() <= below.top(), "{line:?} {below:?}");
        // And still around the name, not through it.
        assert!(line.top() <= link.top() && line.bottom() >= link.bottom());
        assert!(line.left() < link.left() && line.right() > link.right());
    });
}

/// A window that is minimized reads nothing of its own accord, and has all that came as
/// soon as it is back.
#[gpui_kit::test]
fn who_came_while_the_window_was_minimized_is_there_when_it_is_back(cx: &mut TestAppContext) {
    let run = launch(cx, lab());
    let window = run.window(cx);
    cx.simulate_window_visibility_change(window, gpui_kit::WindowVisibility::Hidden);
    cx.run_until_parked();
    run.backend.set_asked(LAB, vec![came("oli_friend", 1)]);
    let wakes = common::timers_in_a_minute(cx);
    assert!(wakes <= 10, "{wakes} wakes");
    cx.simulate_window_visibility_change(window, gpui_kit::WindowVisibility::Visible);
    cx.run_until_parked();
    assert_eq!(run.description(cx, "유저"), "새 항목 1개");
    // And again and again from then on.
    run.backend
        .set_asked(LAB, vec![came("oli_friend", 1), came("dal_dal", 2)]);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(run.description(cx, "유저"), "새 항목 2개");
}

/// Also when a friend comes meanwhile, and never two at the same time.
#[gpui_kit::test]
fn who_came_is_read_only_while_it_is_seen_and_once_at_a_time(cx: &mut TestAppContext) {
    let run = launch(cx, lab());
    let window = run.window(cx);
    cx.run_until_parked();
    let reads = |run: &Run| run.backend.asked_reads();
    run.backend.hold_asked();
    let before = reads(&run);
    run.backend.set_friends(1);
    cx.run_until_parked();
    assert_eq!(reads(&run), before + 1);
    // While that one is under way others wait, and are one when it is over.
    for friends in 2..5 {
        run.backend.set_friends(friends);
        cx.run_until_parked();
    }
    assert_eq!(reads(&run), before + 1);

    cx.simulate_window_visibility_change(window, gpui_kit::WindowVisibility::Hidden);
    cx.run_until_parked();
    run.backend.release_asked();
    cx.run_until_parked();
    for friends in 5..8 {
        run.backend.set_friends(friends);
        cx.run_until_parked();
    }
    common::timers_in_a_minute(cx);
    assert_eq!(reads(&run), before + 1, "read for a window nobody sees");

    run.backend.set_asked(LAB, vec![came("oli_friend", 1)]);
    cx.simulate_window_visibility_change(window, gpui_kit::WindowVisibility::Visible);
    cx.run_until_parked();
    assert_eq!(reads(&run), before + 2);
    assert_eq!(run.description(cx, "유저"), "새 항목 1개");
}

/// Of the server's own mods and its modpack as of what was chosen for friends.
#[gpui_kit::test]
fn what_friends_lack_of_the_server_says_why_at_its_line(cx: &mut TestAppContext) {
    let backend = draft();
    let lacks = |of, name, title, why| backend.add_friends_lacking(LAB, of, name, title, why);
    lacks(OfWhat::Modpack, "Cobble", "Cobble", NotSent::Gone);
    lacks(OfWhat::Server, "big.jar", "Big", NotSent::TooLarge);
    lacks(OfWhat::Server, "od~1.jar", "Odd", NotSent::BadName);
    lacks(OfWhat::Server, "only.jar", "Only", NotSent::PackGone);
    // Another one of this name is on the list, which is not what this is said of.
    lacks(
        OfWhat::Server,
        "create.jar",
        "Other Create",
        NotSent::NameTaken,
    );
    // It is on the list still, and has one line.
    lacks(
        OfWhat::Server,
        "create.jar",
        "Create",
        NotSent::LeftModrinth,
    );
    let own = demo_added(Place::Mod, "mine.jar", "Mine", "1.0", 1, true);
    backend.set_own_for_friends(LAB, vec![own]);
    backend.set_friends_unsent(LAB, "mine.jar", NotSent::LeftModrinth);
    let run = on_the_page(cx, backend);

    let mut said = |name| run.description(cx, name);
    assert_eq!(said("Cobble"), "파일이 없습니다");
    assert_eq!(said("Big"), "너무 커서 보내지 못합니다");
    assert_eq!(said("Odd"), "파일 이름 때문에 보내지 못합니다");
    assert_eq!(said("Only"), "모드팩 파일이 없습니다");
    assert_eq!(said("Other Create"), "같은 이름의 파일이 서버에 있습니다");
    assert_eq!(said("Create"), "6.2.1, Modrinth에 더 이상 없습니다");
    assert_eq!(said("Mine"), "1.0, Modrinth에 더 이상 없습니다");
}
