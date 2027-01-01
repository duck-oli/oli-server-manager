//! The page of the players of a server: its tabs and lines, what the menu of a
//! line does and how it is taken back, what a running server does not take,
//! late answers, what is blocked, when it is read anew, the search, the
//! keyboard, and the same menu on the players of the overview. Nothing here
//! touches the disk, the network or a server.

mod common;

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window,
    WindowVisibility,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    people::{
        Account, Found, Person,
        lists::{Ban, Edit, IpBan, List},
        offline_uuid,
    },
    run::RunState,
};
use mcsm_manager::{
    AppModel, BrokenWhy, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    open_main_window,
};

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
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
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

/// The mockup, with its page of players in front.
fn players(cx: &mut TestAppContext) -> Run {
    common::stay_within_a_day();
    shown(cx, DemoBackend::users_mockup())
}

fn shown(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    let run = launch(cx, backend);
    run.click(cx, "유저");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Users);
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

    fn open_page(&self, cx: &mut TestAppContext, page: Page) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.open(page, cx)));
        cx.run_until_parked();
    }

    fn set_state(&self, cx: &mut TestAppContext, state: RunState) {
        self.backend.set_state(OAK, state);
        cx.run_until_parked();
    }

    fn off(&self, cx: &mut TestAppContext) {
        self.set_state(cx, RunState::Stopped);
    }

    /// Closes the dialog in front, whose button the window's own is called like.
    fn close_dialog(&self, cx: &mut TestAppContext) {
        self.step(cx, |window, cx| {
            let found = window
                .find_all_by_label("닫기")
                .into_iter()
                .find(|found| format!("{:?}", found.path()).contains("dialog-"))
                .expect("a dialog is open");
            let id = found.path().last().unwrap().clone();
            window.click(id, cx);
        });
    }

    /// How many things on the screen have this name.
    fn named(&self, cx: &mut TestAppContext, name: &str) -> usize {
        self.step(cx, |window, _| window.find_all_by_label(name).len())
    }

    /// Opens the menu of a line.
    fn menu(&self, cx: &mut TestAppContext, name: &str) {
        self.click(cx, &format!("{name} 메뉴"));
    }

    /// What was asked to be changed.
    fn edits(&self) -> Vec<Edit> {
        self.backend
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::EditPeople(_, edit) => Some(edit),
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

    /// Of `names`, the lines the keyboard stands at.
    fn at_cursor(&self, cx: &mut TestAppContext, names: &[&str]) -> Vec<String> {
        self.step(cx, |window, _| {
            names
                .iter()
                .filter(|name| {
                    window
                        .try_find_by_label(name)
                        .is_some_and(|found| found.selected() == Some(true))
                })
                .map(|name| name.to_string())
                .collect()
        })
    }

    fn close_window(&self, cx: &mut TestAppContext) {
        let window = self.open(cx);
        cx.update_window(window, |_, window, cx| {
            self.model
                .update(cx, |model, cx| model.close_requested(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| self.model.read(cx).window()).is_none());
    }

    fn reopen(&self, cx: &mut TestAppContext) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.show_window(cx)));
        cx.run_until_parked();
    }

    /// Who is there on the server, by name.
    fn there(&self, cx: &mut TestAppContext, names: &[&str]) {
        let mut overview = self.backend.overview_now(OAK);
        overview.players.online = names.len() as u32;
        overview.players.names = names.iter().map(|name| name.to_string()).collect();
        self.backend.set_overview(OAK, overview);
        cx.run_until_parked();
    }

    /// Lets the page read the lists anew.
    fn tick(&self, cx: &mut TestAppContext) {
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
    }

    /// The names of the lines, from the top.
    fn lines(&self, cx: &mut TestAppContext, names: &[&str]) -> Vec<String> {
        self.step(cx, |window, _| {
            let mut found: Vec<(f32, String)> = names
                .iter()
                .filter_map(|name| {
                    let found = window.try_find_by_label(name)?;
                    Some((f32::from(found.bounds().top()), name.to_string()))
                })
                .collect();
            found.sort_by(|a, b| a.0.total_cmp(&b.0));
            found.into_iter().map(|(_, name)| name).collect()
        })
    }
}

const ALL: [&str; 8] = [
    "Mindeulle",
    "BamBird",
    "gorani_22",
    "SnowFox",
    "dotori",
    "Haneul7",
    "xX_boom_Xx",
    "203.0.113.50",
];

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

/// The account the mockup has of a name.
fn account(name: &str) -> Account {
    Account {
        name: name.to_string(),
        uuid: offline_uuid(name),
    }
}

fn person(name: &str) -> Person {
    Person {
        name: name.to_string(),
        uuid: Some(offline_uuid(name)),
        trusted: true,
        online: false,
        last: None,
        op: None,
        allowed: false,
        ban: None,
    }
}

fn ban(name: &str, reason: Option<&str>) -> Ban {
    Ban {
        who: account(name),
        reason: reason.map(str::to_string),
        created: None,
    }
}

fn not_running(state: &str) -> RunState {
    let since = SystemTime::now();
    match state {
        "starting" => RunState::Starting { since },
        _ => RunState::Stopping {
            since,
            overdue: false,
        },
    }
}

#[gpui_kit::test]
fn each_tab_shows_its_people_with_their_counts(cx: &mut TestAppContext) {
    let run = players(cx);

    assert_eq!(run.description(cx, "모두"), "7개");
    assert_eq!(run.description(cx, "OP"), "2개");
    assert_eq!(run.description(cx, "화이트리스트"), "4개");
    assert_eq!(run.description(cx, "밴"), "2개");

    // Those who are there go first, and an address is only among the bans.
    assert_eq!(
        run.lines(cx, &ALL),
        [
            "BamBird",
            "gorani_22",
            "Mindeulle",
            "SnowFox",
            "dotori",
            "Haneul7",
            "xX_boom_Xx",
        ]
    );
    assert_eq!(
        run.description(cx, "Mindeulle"),
        "접속 중, OP, 화이트리스트"
    );
    assert_eq!(run.description(cx, "gorani_22"), "접속 중");
    assert_eq!(
        run.description(cx, "dotori"),
        "마지막 접속 어제, OP, 화이트리스트"
    );
    assert!(run.description(cx, "Haneul7").starts_with("마지막 접속 "));

    run.click(cx, "OP");
    assert_eq!(run.lines(cx, &ALL), ["Mindeulle", "dotori"]);
    run.click(cx, "화이트리스트");
    assert_eq!(
        run.lines(cx, &ALL),
        ["BamBird", "Mindeulle", "SnowFox", "dotori"]
    );
    run.click(cx, "밴");
    assert_eq!(run.lines(cx, &ALL), ["xX_boom_Xx", "203.0.113.50"]);
    assert!(run.description(cx, "xX_boom_Xx").starts_with("건물 부숨, "));
    assert!(run.has(cx, "xX_boom_Xx 밴 풀기"));
    assert!(run.has(cx, "203.0.113.50 밴 풀기"));
    assert!(!run.has(cx, "xX_boom_Xx 메뉴"), "the mockup has none there");
}

#[gpui_kit::test]
fn a_day_of_another_year_is_written_with_the_year(cx: &mut TestAppContext) {
    let run = players(cx);
    let mut old = person("Oldie");
    // 20 December 2025, at noon in UTC.
    old.last = Some(at(1_766_232_000));
    let mut banned = person("Banned");
    banned.ban = Some(ban("Banned", None));
    banned.ban.as_mut().unwrap().created = Some("2025-12-20 12:00:00 +0000".to_string());
    run.backend.set_people(OAK, vec![old, banned], Vec::new());
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();

    assert_eq!(run.description(cx, "Oldie"), "마지막 접속 2025년 12월 20일");
    run.click(cx, "밴");
    assert_eq!(run.description(cx, "Banned"), "이유 없음, 2025년 12월 20일");
}

#[gpui_kit::test]
fn the_menu_of_a_line_has_what_fits_it(cx: &mut TestAppContext) {
    let run = players(cx);

    run.menu(cx, "Mindeulle");
    assert!(run.has(cx, "OP 빼기"));
    assert!(run.has(cx, "화이트리스트에서 빼기"));
    assert!(run.has(cx, "내보내기"));
    assert!(!run.has(cx, "밴 풀기"));
    assert!(!run.has(cx, "OP 주기"));
    assert_eq!(run.named(cx, "밴"), 2, "the tab and the entry");
    run.press(cx, "escape");

    run.menu(cx, "Haneul7");
    assert!(run.has(cx, "화이트리스트에 넣기"));
    assert!(run.has(cx, "OP 주기"));
    assert!(!run.has(cx, "OP 빼기"));
    assert!(!run.has(cx, "내보내기"), "they are not there");
    run.press(cx, "escape");

    run.menu(cx, "xX_boom_Xx");
    assert!(run.has(cx, "밴 풀기"));
    assert_eq!(run.named(cx, "밴"), 1, "they are banned already");
    run.press(cx, "escape");

    run.off(cx);
    run.menu(cx, "Mindeulle");
    assert!(!run.has(cx, "내보내기"), "no one is there");
}

#[gpui_kit::test]
fn taking_op_off_is_done_at_once_and_can_be_taken_back(cx: &mut TestAppContext) {
    let run = players(cx);
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");

    assert_eq!(run.edits(), [Edit::Deop(account("Mindeulle"))]);
    assert!(run.has(cx, "Mindeulle: OP를 뺐습니다"));
    assert_eq!(run.description(cx, "OP"), "1개", "read anew");

    run.click(cx, "되돌리기");
    assert_eq!(run.backend.undos(), 1);
    assert_eq!(run.description(cx, "OP"), "2개");
}

#[gpui_kit::test]
fn every_change_says_what_was_done(cx: &mut TestAppContext) {
    let run = players(cx);

    run.menu(cx, "gorani_22");
    run.click(cx, "화이트리스트에 넣기");
    assert!(run.has(cx, "gorani_22: 화이트리스트에 넣었습니다"));

    run.menu(cx, "gorani_22");
    run.click(cx, "화이트리스트에서 빼기");
    assert!(run.has(cx, "gorani_22: 화이트리스트에서 뺐습니다"));

    run.click(cx, "밴");
    run.click(cx, "xX_boom_Xx 밴 풀기");
    assert!(run.has(cx, "xX_boom_Xx 밴을 풀었습니다"));
    run.click(cx, "203.0.113.50 밴 풀기");
    assert!(run.has(cx, "203.0.113.50 밴을 풀었습니다"));
    assert_eq!(
        run.edits().last(),
        Some(&Edit::PardonIp("203.0.113.50".to_string()))
    );
    assert_eq!(run.description(cx, "밴"), "0개");
}

#[gpui_kit::test]
fn what_cannot_be_taken_back_has_no_way_back(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.set_people_without_way_back();
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");

    assert!(run.has(cx, "Mindeulle: OP를 뺐습니다"));
    assert!(!run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn the_whitelist_gets_only_a_number_that_can_be_trusted(cx: &mut TestAppContext) {
    let run = players(cx);
    let mut stale = person("Haneul7");
    // A number of the other kind, as a list can hold one.
    stale.uuid = Some(offline_uuid("elsewhere"));
    stale.trusted = false;
    run.backend.set_people(OAK, vec![stale], Vec::new());
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    let found = account("Haneul7");
    run.backend
        .set_player_found("Haneul7", Found::Account(found.clone()));

    run.menu(cx, "Haneul7");
    run.click(cx, "화이트리스트에 넣기");
    assert_eq!(
        run.count(&Call::FindPlayer(OAK.into(), "Haneul7".into())),
        1
    );
    assert_eq!(run.edits(), [Edit::Allow(found)]);

    // One whose number is trusted is not looked up.
    run.backend
        .set_people(OAK, vec![person("Haneul7")], Vec::new());
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    run.menu(cx, "Haneul7");
    run.click(cx, "화이트리스트에 넣기");
    assert_eq!(run.edits().last(), Some(&Edit::Allow(account("Haneul7"))));
    assert_eq!(
        run.count(&Call::FindPlayer(OAK.into(), "Haneul7".into())),
        1
    );
}

#[gpui_kit::test]
fn a_name_that_is_not_found_is_told_and_nothing_is_changed(cx: &mut TestAppContext) {
    let run = players(cx);
    let mut stale = person("Haneul7");
    stale.trusted = false;
    run.backend.set_people(OAK, vec![stale], Vec::new());
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();

    for (found, said) in [
        (Found::NoSuchPlayer, "그런 이름의 계정이 없습니다."),
        (
            Found::StartFirst,
            "인터넷 연결을 확인하거나 그 사람이 한 번 접속한 뒤 다시 시도하세요.",
        ),
    ] {
        run.backend.set_player_found("Haneul7", found);
        run.menu(cx, "Haneul7");
        run.click(cx, "화이트리스트에 넣기");
        assert!(run.has(cx, said), "{said}");
        run.close_dialog(cx);
    }
    assert!(run.edits().is_empty());

    run.off(cx);
    run.menu(cx, "Haneul7");
    run.click(cx, "화이트리스트에 넣기");
    assert!(run.has(cx, "서버를 켜고 다시 하세요."));
}

#[gpui_kit::test]
fn a_kick_is_sent_with_no_way_back(cx: &mut TestAppContext) {
    let run = players(cx);
    run.menu(cx, "Mindeulle");
    run.click(cx, "내보내기");

    assert_eq!(run.count(&Call::Kick(OAK.into(), "Mindeulle".into())), 1);
    assert!(!run.has(cx, "되돌리기"));
    assert!(run.description(cx, "Mindeulle").starts_with("마지막 접속"));
}

#[gpui_kit::test]
fn the_words_of_a_server_that_did_not_take_it_are_shown(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.set_people_not_taken(&[
        "Unknown command. Type \"/help\" for help.",
        "[EssentialsX] 그럴 수 없습니다",
    ]);
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");

    assert!(run.has(cx, "서버가 받아들이지 않았습니다"));
    assert!(run.has(cx, "Unknown command. Type \"/help\" for help."));
    assert!(run.has(cx, "[EssentialsX] 그럴 수 없습니다"));
    assert!(!run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn where_nothing_was_sent_it_is_said_to_wait_for_the_server_to_be_off(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.set_people_not_taken(&[]);
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");

    assert!(run.has(cx, "바꾸지 못했습니다"));
    assert!(run.has(cx, "서버가 켜져 있는 동안에는 할 수 없습니다."));
    assert!(run.has(cx, "서버를 끈 뒤 다시 시도하세요."));
    run.close_dialog(cx);

    // A kick cannot be done once the server is off.
    run.backend.set_people_not_taken(&[]);
    run.menu(cx, "Mindeulle");
    run.click(cx, "내보내기");
    assert!(run.has(cx, "내보내지 못했습니다"));
    assert!(run.has(cx, "이미 나갔을 수 있습니다."));
    assert!(!run.has(cx, "서버를 끈 뒤 다시 시도하세요."));
}

#[gpui_kit::test]
fn a_server_that_answers_nothing_to_what_was_sent_is_said_to_be_silent(cx: &mut TestAppContext) {
    let run = players(cx);
    let silent = |run: &Run, cx: &mut TestAppContext, title: &str| {
        assert!(run.has(cx, title), "{title}");
        assert!(run.has(cx, "서버가 답하지 않았습니다."), "{title}");
        assert!(run.has(cx, "잠시 뒤 목록을 확인하세요."), "{title}");
        run.close_dialog(cx);
    };
    run.backend.set_people_unanswered();
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    silent(&run, cx, "바꾸지 못했습니다");

    run.backend.set_people_unanswered();
    run.menu(cx, "Mindeulle");
    run.click(cx, "내보내기");
    silent(&run, cx, "내보내지 못했습니다");

    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    run.backend.set_people_unanswered();
    run.click(cx, "되돌리기");
    silent(&run, cx, "되돌리지 못했습니다");

    // Words that are nothing once they are cleaned are no words.
    run.backend.set_people_not_taken(&["§r", "\u{200b}"]);
    run.menu(cx, "dotori");
    run.click(cx, "OP 빼기");
    silent(&run, cx, "바꾸지 못했습니다");
}

#[gpui_kit::test]
fn a_new_name_that_waits_for_the_server_to_be_off_is_said_in_one_line(cx: &mut TestAppContext) {
    const WHEN_OFF: &str = "처음 들어오는 이름은 서버를 끈 뒤 추가할 수 있습니다";
    let run = players(cx);
    // Given to a typed name, whitelist and OP alike.
    for tab in ["OP", "화이트리스트"] {
        run.backend.set_people_new_name();
        run.click(cx, tab);
        run.click(
            cx,
            if tab == "OP" {
                "OP 추가"
            } else {
                "유저 추가"
            },
        );
        run.fill(cx, NAME, "Nobody");
        run.answer(cx, "추가");
        if tab == "OP" {
            run.answer(cx, "OP 주기");
        }
        assert!(run.has(cx, WHEN_OFF), "{tab}");
        assert!(!run.has(cx, "서버가 받아들이지 않았습니다"), "{tab}");
        assert!(!run.has(cx, "되돌리기"), "{tab}");
        run.close_dialog(cx);
    }

    // A way back that needs the name anew.
    run.click(cx, "모두");
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    run.backend.set_people_new_name();
    run.click(cx, "되돌리기");
    assert!(run.has(cx, "되돌리지 못했습니다"));
    assert!(run.has(cx, WHEN_OFF));
}

#[gpui_kit::test]
fn the_words_of_a_server_are_shown_without_what_colors_or_hides_them(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend
        .set_people_not_taken(&["§c\u{202e}그럴 수 없습니다§r\u{7}"]);
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    assert!(run.has(cx, "그럴 수 없습니다"));
}

#[gpui_kit::test]
fn what_ends_while_no_window_is_open_leaves_nothing_for_the_next_one(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.hold_people_changes();
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    run.close_window(cx);
    run.backend.release_people_changes();
    cx.run_until_parked();
    run.reopen(cx);
    assert!(!run.has(cx, "Mindeulle: OP를 뺐습니다"));
    assert!(!run.has(cx, "되돌리기"));

    run.backend.hold_people_changes();
    run.backend
        .fail_people_change(Error::NotRunning(OAK.to_string()));
    run.menu(cx, "dotori");
    run.click(cx, "OP 빼기");
    run.close_window(cx);
    run.backend.release_people_changes();
    cx.run_until_parked();
    assert!(
        cx.read(|cx| run.model.read(cx).window()).is_none(),
        "a failure brings no window back"
    );
    run.reopen(cx);
    assert!(!run.has(cx, "바꾸지 못했습니다"));
}

#[gpui_kit::test]
fn a_new_change_takes_the_way_back_of_the_one_before_away(cx: &mut TestAppContext) {
    let run = players(cx);
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    assert!(run.has(cx, "되돌리기"));

    run.backend.hold_people_changes();
    run.menu(cx, "dotori");
    run.click(cx, "OP 빼기");
    assert!(!run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn a_server_that_starts_or_stops_takes_the_way_back_away(cx: &mut TestAppContext) {
    let run = players(cx);
    for state in ["starting", "stopping"] {
        run.set_state(cx, RunState::Stopped);
        run.menu(cx, "Mindeulle");
        run.click(cx, "화이트리스트에서 빼기");
        assert!(run.has(cx, "되돌리기"), "{state}");
        run.set_state(cx, not_running(state));
        assert!(!run.has(cx, "되돌리기"), "{state}");
        run.set_state(cx, RunState::Stopped);
        run.menu(cx, "Mindeulle");
        run.click(cx, "화이트리스트에 넣기");
    }

    // What is done by then has no way back to press.
    run.backend.hold_people_changes();
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    run.set_state(cx, not_running("stopping"));
    run.backend.release_people_changes();
    cx.run_until_parked();
    assert!(run.has(cx, "Mindeulle: OP를 뺐습니다"));
    assert!(!run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn a_press_that_comes_too_late_says_why(cx: &mut TestAppContext) {
    let run = players(cx);
    for (state, why, fix) in [
        (
            "starting",
            "서버를 켜는 중입니다.",
            "다 켜진 뒤 다시 하세요.",
        ),
        (
            "stopping",
            "서버를 끄는 중입니다.",
            "다 꺼진 뒤 다시 하세요.",
        ),
    ] {
        run.set_state(cx, RunState::Stopped);
        run.menu(cx, "Mindeulle");
        run.set_state(cx, not_running(state));
        run.click(cx, "OP 빼기");
        assert!(run.has(cx, why), "{why}");
        assert!(run.has(cx, fix), "{fix}");
        run.close_dialog(cx);
    }
    assert!(run.edits().is_empty());
}

#[gpui_kit::test]
fn an_undo_that_is_not_taken_is_told(cx: &mut TestAppContext) {
    let run = players(cx);
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    run.backend.set_people_not_taken(&["no"]);
    run.click(cx, "되돌리기");

    assert!(run.has(cx, "되돌리지 못했습니다"));
    assert!(run.has(cx, "no"));
}

#[gpui_kit::test]
fn a_line_that_is_being_changed_says_so_and_takes_no_second_change(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.hold_people_changes();
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");

    assert_eq!(
        run.description(cx, "Mindeulle"),
        "바꾸는 중입니다, OP, 화이트리스트"
    );
    run.menu(cx, "Mindeulle");
    assert!(run.disabled(cx, "OP 빼기"));
    assert!(run.disabled(cx, "화이트리스트에서 빼기"));
    assert!(run.disabled(cx, "내보내기"));
    run.press(cx, "escape");

    // The rest of the page goes on.
    run.menu(cx, "dotori");
    run.click(cx, "OP 빼기");
    assert_eq!(run.edits().len(), 2);

    run.backend.release_people_changes();
    cx.run_until_parked();
    assert_eq!(run.description(cx, "Mindeulle"), "접속 중, 화이트리스트");
}

#[gpui_kit::test]
fn a_kick_under_way_is_said_on_its_line(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.hold_people_changes();
    run.menu(cx, "gorani_22");
    run.click(cx, "내보내기");

    assert_eq!(run.description(cx, "gorani_22"), "내보내는 중입니다");
}

#[gpui_kit::test]
fn what_is_read_of_a_server_that_was_left_is_not_shown(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::users_mockup());
    run.backend.hold_people_reads();
    run.click(cx, "유저");
    run.select(cx, "lab");
    run.backend
        .set_people("lab", vec![person("Labrat")], Vec::new());
    // The later one first: the answer of the server that was left comes last.
    run.backend.release_people_read(1);
    cx.run_until_parked();
    assert!(run.has(cx, "Labrat"));
    run.backend.release_people_read(0);
    cx.run_until_parked();

    assert!(run.has(cx, "Labrat"));
    assert!(!run.has(cx, "Mindeulle"));
}

#[gpui_kit::test]
fn what_was_done_to_another_server_is_not_said_over_this_one(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.hold_people_changes();
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    run.select(cx, "lab");
    run.backend.release_people_changes();
    cx.run_until_parked();

    assert!(!run.has(cx, "Mindeulle: OP를 뺐습니다"));
    assert!(!run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn a_notice_does_not_stay_over_another_server(cx: &mut TestAppContext) {
    let run = players(cx);
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    assert!(run.has(cx, "되돌리기"));

    run.select(cx, "lab");
    assert!(!run.has(cx, "되돌리기"));
}

#[gpui_kit::test]
fn what_did_not_work_on_another_server_names_it(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.hold_people_changes();
    run.backend
        .fail_people_change(Error::NotRunning(OAK.to_string()));
    run.menu(cx, "Mindeulle");
    run.click(cx, "OP 빼기");
    run.select(cx, "lab");
    run.backend.release_people_changes();
    cx.run_until_parked();

    assert!(run.has(cx, "'참나무 마을'에서 바꾸지 못했습니다"));
}

#[gpui_kit::test]
fn nothing_is_changed_while_a_server_starts_or_stops(cx: &mut TestAppContext) {
    let run = players(cx);
    for state in ["starting", "stopping"] {
        run.set_state(cx, not_running(state));
        run.menu(cx, "Mindeulle");
        assert!(run.disabled(cx, "OP 빼기"), "{state}");
        assert!(run.disabled(cx, "화이트리스트에서 빼기"), "{state}");
        let why = run.description(cx, "OP 빼기");
        assert!(why.contains("중입니다"), "{why}");
        run.press(cx, "escape");
        run.click(cx, "밴");
        assert!(run.disabled(cx, "xX_boom_Xx 밴 풀기"), "{state}");
        run.click(cx, "모두");
    }
    assert!(run.edits().is_empty());
}

#[gpui_kit::test]
fn an_address_of_the_new_kind_is_only_pardoned_while_the_server_is_off(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.set_people(
        OAK,
        Vec::new(),
        vec![IpBan {
            ip: "2001:db8::1".to_string(),
            reason: None,
            created: None,
        }],
    );
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    run.click(cx, "밴");
    assert!(run.disabled(cx, "2001:db8::1 밴 풀기"));
    assert!(
        run.description(cx, "2001:db8::1 밴 풀기")
            .contains("서버를 끈 뒤")
    );

    run.off(cx);
    assert!(!run.disabled(cx, "2001:db8::1 밴 풀기"));
}

#[gpui_kit::test]
fn a_list_that_cannot_be_read_is_said_in_its_tab(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.set_people_unread(OAK, vec![List::Ops]);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();

    assert!(!run.has(cx, "ops.json을 읽을 수 없습니다"), "not on 모두");
    assert_eq!(
        run.description(cx, "OP"),
        "",
        "no number for what is not known"
    );
    run.click(cx, "OP");
    assert!(run.has(cx, "ops.json을 읽을 수 없습니다"));
    assert!(!run.has(cx, "아무도 없습니다"));

    run.click(cx, "모두");
    run.menu(cx, "Haneul7");
    assert!(!run.disabled(cx, "화이트리스트에 넣기"));
    run.press(cx, "escape");

    run.backend.set_people_unread(OAK, vec![List::Whitelist]);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    run.menu(cx, "Haneul7");
    assert!(run.disabled(cx, "화이트리스트에 넣기"));
    assert_eq!(
        run.description(cx, "화이트리스트에 넣기"),
        "whitelist.json을 읽을 수 없습니다"
    );
}

#[gpui_kit::test]
fn a_list_that_cannot_be_read_is_looked_at_again_where_that_is_said(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.set_people_unread(OAK, vec![List::Ops]);
    run.tick(cx);
    run.click(cx, "OP");
    assert!(run.has(cx, "ops.json을 읽을 수 없습니다"));
    // The file was mended meanwhile.
    run.backend.set_people_unread(OAK, Vec::new());
    run.click(cx, "ops.json 다시 확인");
    assert!(!run.has(cx, "ops.json을 읽을 수 없습니다"));
    assert!(run.has(cx, "Mindeulle"));
}

#[gpui_kit::test]
fn a_ban_is_taken_off_where_the_lines_of_the_other_tabs_end(cx: &mut TestAppContext) {
    let run = players(cx);
    let right = |run: &Run, cx: &mut TestAppContext, name: &str| {
        run.step(cx, |window, _| window.find_by_label(name).bounds().right())
    };
    let more = right(&run, cx, "Mindeulle 메뉴");
    run.click(cx, "밴");
    assert_eq!(right(&run, cx, "203.0.113.50 밴 풀기"), more);
}

#[gpui_kit::test]
fn a_tab_with_nobody_says_so(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.set_people(OAK, Vec::new(), Vec::new());
    run.off(cx);
    assert!(run.has(cx, "아무도 없습니다"));
}

#[gpui_kit::test]
fn what_cannot_be_read_at_all_can_be_looked_at_again(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::users_mockup());
    run.backend.fail_people_read(OAK, true);
    run.click(cx, "유저");
    assert!(run.has(cx, "다시 확인"));
    assert!(!run.has(cx, "Mindeulle"));

    run.backend.fail_people_read(OAK, false);
    run.click(cx, "다시 확인");
    assert!(run.has(cx, "Mindeulle"));
}

#[gpui_kit::test]
fn the_page_is_read_anew_while_it_is_shown(cx: &mut TestAppContext) {
    let run = players(cx);
    let reads = run.backend.people_reads();
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(run.backend.people_reads(), reads + 1);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(run.backend.people_reads(), reads + 2);

    run.open_page(cx, Page::Overview);
    let reads = run.backend.people_reads();
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(run.backend.people_reads(), reads);
}

/// A window that is minimized shows nothing, so nothing is read for it. When it
/// is back, what is shown is read anew at once.
#[gpui_kit::test]
fn nothing_is_read_while_the_window_is_not_seen(cx: &mut TestAppContext) {
    let run = players(cx);
    let show = |cx: &mut TestAppContext, visibility| {
        let window = run.open(cx);
        cx.simulate_window_visibility_change(window, visibility);
        cx.run_until_parked();
    };
    show(cx, WindowVisibility::Hidden);
    let reads = run.backend.people_reads();
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    // Nor for someone who joins meanwhile.
    let mut overview = run.backend.overview_now(OAK);
    overview.players.online = 1;
    overview.players.names = vec!["Haneul7".to_string()];
    run.backend.set_overview(OAK, overview);
    cx.run_until_parked();
    assert_eq!(run.backend.people_reads(), reads);

    show(cx, WindowVisibility::Visible);
    let back = run.backend.people_reads();
    assert!(back > reads, "read anew at once");
    assert_eq!(run.description(cx, "Haneul7"), "접속 중");
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(run.backend.people_reads(), back + 1);
}

/// A reading that waited for the one before it does not begin for a page that
/// is not seen any more.
#[gpui_kit::test]
fn a_reading_that_waited_does_not_begin_once_the_page_is_not_seen(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.hold_people_reads();
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    let reads = run.backend.people_reads();
    // Another is wanted while that one is under way.
    let mut overview = run.backend.overview_now(OAK);
    overview.players.online = 1;
    overview.players.names = vec!["Haneul7".to_string()];
    run.backend.set_overview(OAK, overview);
    cx.run_until_parked();
    assert_eq!(run.backend.people_reads(), reads, "one at a time");

    run.open_page(cx, Page::Files);
    run.backend.release_people_read(0);
    cx.run_until_parked();
    assert_eq!(
        run.backend.people_reads(),
        reads,
        "nothing begins for a page that is left"
    );

    // Back, it is read anew.
    run.open_page(cx, Page::Users);
    assert_eq!(run.backend.people_reads(), reads + 1);
    run.backend.release_people_read(1);
    cx.run_until_parked();
    assert_eq!(run.description(cx, "Haneul7"), "접속 중");
}

#[gpui_kit::test]
fn a_change_of_who_is_there_is_read_at_once(cx: &mut TestAppContext) {
    let run = players(cx);
    let reads = run.backend.people_reads();
    let mut overview = run.backend.overview_now(OAK);
    overview.players.online = 1;
    overview.players.names = vec!["Haneul7".to_string()];
    run.backend.set_overview(OAK, overview);
    cx.run_until_parked();

    assert_eq!(run.backend.people_reads(), reads + 1);
    assert_eq!(run.description(cx, "Haneul7"), "접속 중");
}

#[gpui_kit::test]
fn a_search_is_there_for_more_than_twenty(cx: &mut TestAppContext) {
    let run = players(cx);
    assert!(!run.has(cx, "이름 찾기"));
    let many: Vec<Person> = (0..21).map(|n| person(&format!("p{n:02}"))).collect();
    run.backend.set_people(OAK, many, Vec::new());
    run.off(cx);
    assert!(run.has(cx, "이름 찾기"));

    run.click(cx, "이름 찾기");
    run.step(cx, |window, cx| window.input("P1", cx));
    assert!(run.has(cx, "p10"));
    assert!(run.has(cx, "p19"));
    assert!(!run.has(cx, "p01"));
    assert_eq!(
        run.description(cx, "모두"),
        "21개",
        "of the tab, not of the search"
    );

    // A search that finds nobody says so, in every list, with the way out of it.
    run.step(cx, |window, cx| window.input("zz", cx));
    for tab in ["모두", "OP", "화이트리스트", "밴"] {
        run.click(cx, tab);
        assert!(run.has(cx, "찾는 이름이 없습니다"), "{tab}");
        assert!(!run.has(cx, "아무도 없습니다"), "{tab}");
        run.step(cx, |window, _| {
            assert!(window.try_find("found-none-clear").is_some(), "{tab}");
        });
    }
    run.click(cx, "모두");
    run.step(cx, |window, cx| window.click("found-none-clear", cx));
    assert!(run.has(cx, "p01"));
    run.step(cx, |window, cx| window.input("zz", cx));

    // The search of one server is not that of the next.
    run.select(cx, "lab");
    run.select(cx, OAK);
    assert!(run.has(cx, "p01"));
}

#[gpui_kit::test]
fn the_keyboard_goes_through_the_lines_and_opens_their_menu(cx: &mut TestAppContext) {
    let run = players(cx);
    run.tab_to(cx, "유저 목록");
    run.press(cx, "down");
    run.press(cx, "down");
    run.press(cx, "enter");
    assert!(run.has(cx, "OP 빼기"), "the third one is Mindeulle");
    run.press(cx, "escape");
    assert!(run.focused(cx, "유저 목록"));

    run.press(cx, "end");
    run.press(cx, "shift-f10");
    assert!(run.has(cx, "밴 풀기"), "the last one is banned");
    run.press(cx, "escape");

    run.press(cx, "home");
    run.tab_to(cx, "BamBird 메뉴");
}

#[gpui_kit::test]
fn the_keyboard_stays_with_who_it_is_at(cx: &mut TestAppContext) {
    let run = players(cx);
    let names = ["BamBird", "dotori", "Haneul7", "Mindeulle", "SnowFox"];
    run.backend
        .set_people(OAK, names.map(person).into(), Vec::new());
    run.there(cx, &["BamBird"]);
    run.tick(cx);
    run.tab_to(cx, "유저 목록");
    assert_eq!(run.at_cursor(cx, &names), ["BamBird"]);

    // One who comes and sorts above does not take the keyboard over.
    run.there(cx, &["Aaa", "BamBird"]);
    assert_eq!(run.at_cursor(cx, &["Aaa", "BamBird"]), ["BamBird"]);

    run.press(cx, "down");
    run.press(cx, "down");
    assert_eq!(run.at_cursor(cx, &names), ["Haneul7"]);
    // The one it is at is gone: on to the neighbour.
    let rest = ["BamBird", "dotori", "Mindeulle", "SnowFox"];
    run.backend
        .set_people(OAK, rest.map(person).into(), Vec::new());
    run.tick(cx);
    assert_eq!(run.at_cursor(cx, &names), ["Mindeulle"]);
}

#[gpui_kit::test]
fn a_menu_opened_at_the_top_keeps_the_keyboard_with_that_line(cx: &mut TestAppContext) {
    let run = players(cx);
    run.click(cx, "OP");
    run.tab_to(cx, "유저 목록");
    run.press(cx, "enter");
    assert!(run.has(cx, "OP 빼기"));
    // One who sorts above comes while the menu is open.
    let mut ops: Vec<Person> = ["Mindeulle", "dotori", "Aaa"].map(person).into();
    for person in &mut ops {
        person.op = Some(4);
    }
    run.backend.set_people(OAK, ops, Vec::new());
    run.there(cx, &["Aaa", "Mindeulle"]);
    run.press(cx, "escape");
    assert_eq!(run.at_cursor(cx, &["Aaa", "Mindeulle"]), ["Mindeulle"]);
}

#[gpui_kit::test]
fn the_keyboard_on_the_overview_stays_with_who_it_is_at(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::users_mockup());
    let all = ["Mindeulle", "BamBird", "gorani_22", "SnowFox", "Zed"];
    run.there(cx, &all);
    run.tab_to(cx, "접속자 이름");
    run.press(cx, "down");
    run.press(cx, "down");
    assert_eq!(run.at_cursor(cx, &all), ["gorani_22"]);

    run.there(cx, &all[1..]);
    assert_eq!(run.at_cursor(cx, &all), ["gorani_22"]);
    run.there(cx, &["BamBird", "SnowFox", "Zed"]);
    assert_eq!(run.at_cursor(cx, &all), ["SnowFox"]);

    run.press(cx, "end");
    assert_eq!(run.at_cursor(cx, &all), ["Zed"]);
    run.press(cx, "home");
    assert_eq!(run.at_cursor(cx, &all), ["BamBird"]);

    // And with the line the mouse was last on.
    run.click(cx, "SnowFox");
    run.press(cx, "escape");
    assert_eq!(run.at_cursor(cx, &all), ["SnowFox"]);
}

#[gpui_kit::test]
fn a_menu_of_a_server_that_was_left_does_not_open_later(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::users_mockup());
    run.backend.hold_people_reads();
    run.click(cx, "Mindeulle");
    run.select(cx, "lab");
    run.select(cx, OAK);
    run.backend.release_people_read(0);
    cx.run_until_parked();
    assert!(!run.has(cx, "OP 빼기"));
}

#[gpui_kit::test]
fn an_address_among_the_bans_has_a_menu_of_its_own(cx: &mut TestAppContext) {
    let run = players(cx);
    run.click(cx, "밴");
    run.tab_to(cx, "유저 목록");
    run.press(cx, "end");
    run.press(cx, "enter");
    assert!(run.has(cx, "밴 풀기"));
    assert!(!run.has(cx, "내보내기"));
    assert!(!run.has(cx, "화이트리스트에 넣기"));
    run.click(cx, "밴 풀기");
    assert_eq!(run.edits(), [Edit::PardonIp("203.0.113.50".to_string())]);

    // A player there has the menu of the other tabs.
    run.press(cx, "home");
    run.press(cx, "enter");
    assert!(run.has(cx, "화이트리스트에 넣기"));
    assert!(run.has(cx, "밴 풀기"));
}

#[gpui_kit::test]
fn everyone_with_nobody_to_show_says_which_lists_cannot_be_read(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.set_people(OAK, Vec::new(), Vec::new());
    run.backend.set_people_unread(OAK, vec![List::Ops]);
    run.off(cx);

    assert!(run.has(cx, "ops.json을 읽을 수 없습니다"));
    assert!(!run.has(cx, "아무도 없습니다"));
    assert_eq!(run.description(cx, "모두"), "");
}

#[gpui_kit::test]
fn what_is_greyed_while_a_line_is_busy_says_what_goes_on(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.hold_people_changes();
    run.menu(cx, "gorani_22");
    run.click(cx, "내보내기");
    run.menu(cx, "gorani_22");
    assert_eq!(
        run.description(cx, "화이트리스트에 넣기"),
        "내보내는 중입니다"
    );
    run.press(cx, "escape");

    run.click(cx, "밴");
    run.click(cx, "xX_boom_Xx 밴 풀기");
    assert!(run.disabled(cx, "xX_boom_Xx 밴 풀기"));
    assert_eq!(run.description(cx, "xX_boom_Xx 밴 풀기"), "바꾸는 중입니다");
}

#[gpui_kit::test]
fn what_to_do_about_a_number_or_a_value_fits_what_it_is(cx: &mut TestAppContext) {
    let run = players(cx);
    let mut bedrock = person(".Bedrock");
    bedrock.trusted = false;
    let mut java = person("Haneul7");
    java.trusted = false;
    run.backend.set_people(OAK, vec![bedrock, java], Vec::new());
    run.tick(cx);
    for (name, fix) in [
        (
            "Haneul7",
            "인터넷 연결을 확인하거나 그 사람이 한 번 접속한 뒤 다시 시도하세요.",
        ),
        (".Bedrock", "그 사람이 한 번 접속한 뒤 다시 시도하세요."),
    ] {
        run.backend.set_player_found(name, Found::StartFirst);
        run.menu(cx, name);
        run.click(cx, "화이트리스트에 넣기");
        assert!(run.has(cx, fix), "{fix}");
        run.close_dialog(cx);
    }

    run.backend.fail_people_change(Error::BadValue {
        key: "ip".to_string(),
        reason: "",
    });
    run.backend.set_people(
        OAK,
        Vec::new(),
        vec![IpBan {
            ip: "203.0.113.7".to_string(),
            reason: None,
            created: None,
        }],
    );
    run.tick(cx);
    run.click(cx, "밴");
    run.click(cx, "203.0.113.7 밴 풀기");
    assert!(run.has(cx, "이 주소는 바꿀 수 없습니다."));
}

#[gpui_kit::test]
fn a_ban_is_taken_off_by_the_keyboard(cx: &mut TestAppContext) {
    let run = players(cx);
    run.click(cx, "밴");
    run.tab_to(cx, "xX_boom_Xx 밴 풀기");
    run.press(cx, "enter");
    assert_eq!(run.edits().len(), 1);
}

#[gpui_kit::test]
fn the_menu_has_the_players_below_the_performance_without_a_number(cx: &mut TestAppContext) {
    let run = players(cx);
    let order = run.lines(cx, &["현황", "성능", "유저", "파일", "콘텐츠", "설정"]);
    assert_eq!(order, ["현황", "성능", "유저", "파일", "콘텐츠", "설정"]);
    assert!(!run.description(cx, "유저").contains("개"));
}

#[gpui_kit::test]
fn a_line_of_who_is_there_on_the_overview_opens_the_same_menu(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::users_mockup());
    run.click(cx, "Mindeulle");
    assert!(run.has(cx, "OP 빼기"));
    assert!(run.has(cx, "화이트리스트에서 빼기"));
    run.click(cx, "내보내기");
    assert_eq!(run.count(&Call::Kick(OAK.into(), "Mindeulle".into())), 1);

    run.click(cx, "gorani_22");
    run.click(cx, "화이트리스트에 넣기");
    assert!(run.has(cx, "gorani_22: 화이트리스트에 넣었습니다"));
    run.click(cx, "되돌리기");
    assert_eq!(run.backend.undos(), 1);
}

#[gpui_kit::test]
fn who_is_there_on_the_overview_is_reached_by_the_keyboard(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::users_mockup());
    run.tab_to(cx, "접속자 이름");
    run.press(cx, "down");
    run.press(cx, "enter");
    assert!(run.has(cx, "내보내기"));
    run.press(cx, "escape");
    assert!(run.focused(cx, "접속자 이름"));
}

// The windows: to add, to ban and to ask before OP is given.

impl Run {
    /// Presses `name` among what is called so: the one whose path has `of`.
    fn press_in(&self, cx: &mut TestAppContext, name: &str, of: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .find_all_by_label(name)
                .into_iter()
                .find(|found| format!("{:?}", found.path()).contains(of))
                .unwrap_or_else(|| panic!("{of} has nothing called {name}"));
            let id = found.path().last().unwrap().clone();
            window.click(id, cx);
        });
    }

    /// An answer of the window in front.
    fn answer(&self, cx: &mut TestAppContext, name: &str) {
        self.press_in(cx, name, "dialog-");
    }

    /// An entry of the menu that is open, of which a tab can be called the same.
    fn entry(&self, cx: &mut TestAppContext, name: &str) {
        self.press_in(cx, name, "people-");
    }

    /// Whether the answer of the window in front cannot be given.
    fn blocked(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            let found = window
                .find_all_by_label(name)
                .into_iter()
                .find(|found| format!("{:?}", found.path()).contains("dialog-"))
                .unwrap_or_else(|| panic!("the window has nothing called {name}"));
            found.disabled() == Some(true)
        })
    }

    fn value(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            let found = window.find_by_label(name);
            found.value().unwrap_or_default().to_string()
        })
    }

    /// Where the things of this name are in the window.
    fn places(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            let found = window.find_all_by_label(name);
            let paths = found.iter().map(|found| format!("{:?}", found.path()));
            paths.collect::<Vec<_>>().join("\n")
        })
    }

    /// Whether a window of this title is open.
    fn asks(&self, cx: &mut TestAppContext, title: &str) -> bool {
        self.step(cx, |window, _| {
            window
                .find_all_by_label(title)
                .iter()
                .any(|found| format!("{:?}", found.path()).contains("dialog-title"))
        })
    }

    fn open_window(&self, cx: &mut TestAppContext) -> bool {
        self.has(cx, "취소")
    }

    fn type_text(&self, cx: &mut TestAppContext, text: &str) {
        self.step(cx, |window, cx| window.input(text, cx));
    }

    /// Types `text` over what a field of the window holds. The keyboard goes
    /// there: two fields have one id, which a click cannot tell apart.
    fn fill(&self, cx: &mut TestAppContext, field: &str, text: &str) {
        if !self.focused(cx, field) {
            self.tab_to(cx, field);
        }
        self.press(cx, "ctrl-a");
        if text.is_empty() {
            self.press(cx, "backspace");
        } else {
            self.type_text(cx, text);
        }
    }

    fn checked(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).checked() == Some(true)
        })
    }

    /// The tab of the whitelist, and its switch pressed.
    fn switch(&self, cx: &mut TestAppContext) {
        self.click(cx, SWITCH);
    }

    fn searches(&self, name: &str) -> usize {
        self.count(&Call::FindPlayer(OAK.into(), name.into()))
    }
}

const SWITCH: &str = "화이트리스트 사용";
const IN_SETTINGS: &str = "화이트리스트 사용";
const NAME: &str = "마인크래프트 이름";
const NAME_OR_IP: &str = "이름 또는 IP";
const REASON: &str = "이유 (안 적어도 됨)";

#[gpui_kit::test]
fn each_tab_has_its_own_button_to_add(cx: &mut TestAppContext) {
    let run = players(cx);
    for (tab, button, title) in [
        ("모두", "유저 추가", "유저 추가"),
        ("OP", "OP 추가", "OP 추가"),
        ("화이트리스트", "유저 추가", "유저 추가"),
        ("밴", "밴 추가", "밴 추가"),
    ] {
        run.click(cx, tab);
        run.click(cx, button);
        assert!(run.asks(cx, title), "{tab}");
        // Only among everyone is there something to choose.
        assert_eq!(run.has(cx, "OP 주기"), tab == "모두", "{tab}");
        let field = if tab == "밴" { NAME_OR_IP } else { NAME };
        assert!(run.focused(cx, field), "{tab}");
        run.press(cx, "escape");
        assert!(!run.open_window(cx), "{tab}");
    }
}

/// OP is asked about also where a name is typed, with the words the menu
/// of a line asks in: nothing is changed before the answer.
#[gpui_kit::test]
fn a_typed_name_gets_op_only_after_the_question(cx: &mut TestAppContext) {
    const TITLE: &str = "Steve에게 OP를 줄까요?";
    let run = players(cx);
    let found = account("Steve");
    run.backend
        .set_player_found("steve", Found::Account(found.clone()));
    for (tab, button) in [("OP", "OP 추가"), ("모두", "유저 추가")] {
        run.click(cx, tab);
        run.click(cx, button);
        run.fill(cx, NAME, "steve");
        if tab == "모두" {
            run.click(cx, "OP 주기");
        }
        run.answer(cx, "추가");
        assert!(run.asks(cx, TITLE), "{tab}");
        assert!(run.has(cx, "관리자 명령어를 쓸 수 있습니다."), "{tab}");
        assert!(run.focused(cx, "취소"), "{tab}");
        assert!(!run.has(cx, NAME), "the window for the name is gone: {tab}");
        run.press(cx, "enter");
        assert!(!run.open_window(cx), "{tab}");
        assert!(run.edits().is_empty(), "{tab}");
    }
    run.click(cx, "OP");
    run.click(cx, "OP 추가");
    run.fill(cx, NAME, "steve");
    run.answer(cx, "추가");
    run.answer(cx, "OP 주기");
    assert_eq!(run.edits(), [Edit::Op(found)]);
    assert!(!run.open_window(cx));
}

/// Opens the menu of `name` and gives what its entry `entry` gives, with the
/// answer of the window where one asks.
fn grant(run: &Run, cx: &mut TestAppContext, name: &str, entry: &str, answer: Option<&str>) {
    run.menu(cx, name);
    run.entry(cx, entry);
    if let Some(answer) = answer {
        run.answer(cx, answer);
    }
}

const GRANTS: [(&str, Option<&str>); 3] = [
    ("OP 주기", Some("OP 주기")),
    ("화이트리스트에 넣기", None),
    ("밴", Some("밴")),
];

// A name can pass to another account, and the row holds the old number.
#[gpui_kit::test]
fn a_row_gives_nothing_to_a_name_that_is_another_account_now(cx: &mut TestAppContext) {
    const OTHER: &str = "이 이름은 이제 다른 계정입니다. 이름으로 다시 추가하세요";
    let run = players(cx);
    let now = account("someone else");
    run.backend.set_player_found(
        "gorani_22",
        Found::Account(Account {
            name: "gorani_22".to_string(),
            ..now
        }),
    );
    for (entry, answer) in GRANTS {
        grant(&run, cx, "gorani_22", entry, answer);
        assert!(run.has(cx, OTHER), "{entry}");
        assert!(run.edits().is_empty(), "{entry}");
        // The window of a question stays, that of a failure is closed.
        match answer {
            Some(_) => run.answer(cx, "취소"),
            None => run.close_dialog(cx),
        }
    }
}

// With no answer it is as for a typed name, and with the same number all is
// as before.
#[gpui_kit::test]
fn a_row_gives_by_the_number_the_name_still_has(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.set_player_found("gorani_22", Found::StartFirst);
    for (entry, answer) in GRANTS {
        grant(&run, cx, "gorani_22", entry, answer);
        assert!(
            run.has(cx, "계정 번호를 알 수 없습니다.") || answer.is_some(),
            "{entry}"
        );
        assert!(run.edits().is_empty(), "{entry}");
        match answer {
            Some(_) => run.answer(cx, "취소"),
            None => run.close_dialog(cx),
        }
    }
    run.backend
        .set_player_found("gorani_22", Found::Account(account("gorani_22")));
    grant(&run, cx, "gorani_22", "OP 주기", Some("OP 주기"));
    assert_eq!(run.edits(), [Edit::Op(account("gorani_22"))]);
    assert!(!run.open_window(cx));
}

// Who is taken out is named by the number that stands there.
#[gpui_kit::test]
fn a_row_takes_away_by_its_own_number_without_asking(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend
        .set_player_found("Mindeulle", Found::Account(account("someone else")));
    run.menu(cx, "Mindeulle");
    run.entry(cx, "OP 빼기");
    assert_eq!(run.edits(), [Edit::Deop(account("Mindeulle"))]);
    assert!(
        run.backend
            .calls()
            .iter()
            .all(|call| !matches!(call, Call::FindPlayer(..) | Call::PlayerAnew(..)))
    );
}

#[gpui_kit::test]
fn a_typed_name_is_looked_up_and_gets_what_was_chosen(cx: &mut TestAppContext) {
    let run = players(cx);
    // The account has its own way of writing the name.
    let found = account("Steve");
    run.backend
        .set_player_found("steve", Found::Account(found.clone()));
    run.click(cx, "유저 추가");
    assert!(run.checked(cx, "화이트리스트에 넣기"));
    assert!(!run.checked(cx, "OP 주기"));
    run.fill(cx, NAME, " steve ");
    run.click(cx, "OP 주기");
    run.answer(cx, "추가");
    run.answer(cx, "OP 주기");

    assert_eq!(run.searches("steve"), 1);
    assert_eq!(
        run.edits(),
        [Edit::Allow(found.clone()), Edit::Op(found.clone())]
    );
    assert!(!run.open_window(cx));
    assert!(run.has(cx, "Steve: 화이트리스트에 넣고 OP를 줬습니다"));
    assert_eq!(run.description(cx, "OP"), "3개");

    // Both are taken back, the later one first.
    run.click(cx, "되돌리기");
    assert_eq!(run.backend.undos(), 2);
    assert_eq!(run.description(cx, "OP"), "2개");
    assert_eq!(run.description(cx, "화이트리스트"), "4개");
}

#[gpui_kit::test]
fn the_tab_of_the_operators_and_that_of_the_whitelist_add_to_their_list(cx: &mut TestAppContext) {
    let run = players(cx);
    run.click(cx, "OP");
    run.click(cx, "OP 추가");
    run.fill(cx, NAME, "Steve");
    // Enter in the field is the answer.
    run.press(cx, "enter");
    run.answer(cx, "OP 주기");
    assert_eq!(run.edits(), [Edit::Op(account("Steve"))]);
    assert!(run.has(cx, "Steve: OP를 줬습니다"));

    run.click(cx, "화이트리스트");
    run.click(cx, "유저 추가");
    run.fill(cx, NAME, "Alex");
    run.answer(cx, "추가");
    assert_eq!(run.edits().last(), Some(&Edit::Allow(account("Alex"))));
}

#[gpui_kit::test]
fn a_name_that_cannot_be_one_says_why_under_the_field(cx: &mut TestAppContext) {
    const WRONG: &str = "영문자, 숫자, _ 16자까지 적으세요";
    let run = players(cx);
    run.click(cx, "유저 추가");
    assert!(run.blocked(cx, "추가"), "nothing is typed");
    assert!(!run.has(cx, WRONG), "and nothing is wrong yet");

    for wrong in ["a b", "한글", "seventeen_letters"] {
        run.fill(cx, NAME, wrong);
        assert!(run.has(cx, WRONG), "{wrong}");
        assert!(run.blocked(cx, "추가"), "{wrong}");
        run.press(cx, "enter");
    }
    assert!(run.open_window(cx));

    // One of a bridge begins with a dot.
    run.fill(cx, NAME, ".Alex");
    assert!(!run.has(cx, WRONG));
    assert!(!run.blocked(cx, "추가"));

    // With nothing chosen there is nothing to add.
    run.click(cx, "화이트리스트에 넣기");
    assert!(run.blocked(cx, "추가"));
    assert!(
        run.backend
            .calls()
            .iter()
            .all(|call| !matches!(call, Call::FindPlayer(..)))
    );
    assert!(run.edits().is_empty());
}

#[gpui_kit::test]
fn what_the_search_cannot_tell_is_said_in_the_window(cx: &mut TestAppContext) {
    let run = players(cx);
    run.click(cx, "유저 추가");
    for (found, said) in [
        (Found::NoSuchPlayer, "그런 이름의 계정이 없습니다"),
        (
            Found::StartFirst,
            "인터넷 연결을 확인하거나 그 사람이 한 번 접속한 뒤 다시 시도하세요.",
        ),
    ] {
        run.backend.set_player_found("Steve", found);
        run.fill(cx, NAME, "Steve");
        run.answer(cx, "추가");
        assert!(run.has(cx, said), "{said}");
        assert!(run.open_window(cx), "the window stays");
    }
    // What is said of a name goes with it.
    run.fill(cx, NAME, "Steve2");
    assert!(!run.has(
        cx,
        "인터넷 연결을 확인하거나 그 사람이 한 번 접속한 뒤 다시 시도하세요."
    ));

    run.off(cx);
    run.fill(cx, NAME, "Steve");
    run.answer(cx, "추가");
    assert!(run.has(cx, "서버를 켜고 다시 하세요."));
    assert!(run.edits().is_empty());
}

#[gpui_kit::test]
fn the_window_stays_while_a_name_is_looked_up_and_a_cancel_drops_the_answer(
    cx: &mut TestAppContext,
) {
    let run = players(cx);
    run.backend.hold_player_search();
    run.click(cx, "유저 추가");
    run.fill(cx, NAME, "Steve");
    run.answer(cx, "추가");

    assert!(run.blocked(cx, "찾는 중"));
    // Nor is it asked twice.
    run.press(cx, "enter");
    assert_eq!(run.searches("Steve"), 1);

    run.answer(cx, "취소");
    assert!(!run.open_window(cx));
    run.backend.release_player_search();
    cx.run_until_parked();
    assert!(run.edits().is_empty());
    assert!(!run.has(cx, "Steve: 화이트리스트에 넣었습니다"));
}

#[gpui_kit::test]
fn nothing_can_be_added_where_the_list_cannot_be_read_or_the_server_starts(
    cx: &mut TestAppContext,
) {
    let run = players(cx);
    run.backend
        .set_people_unread(OAK, vec![List::Ops, List::BannedIps]);
    run.tick(cx);
    run.click(cx, "OP");
    assert!(run.disabled(cx, "OP 추가"));
    run.click(cx, "모두");
    assert!(!run.disabled(cx, "유저 추가"), "the whitelist can be read");
    run.click(cx, "유저 추가");
    // The one that cannot be read cannot be chosen.
    assert!(run.has(cx, "ops.json을 읽을 수 없습니다"));
    assert!(!run.has(cx, "OP 주기"));
    run.fill(cx, NAME, "Steve");
    run.answer(cx, "추가");
    assert_eq!(run.edits(), [Edit::Allow(account("Steve"))]);

    // Names can still be banned, addresses not.
    run.click(cx, "밴");
    run.click(cx, "밴 추가");
    run.fill(cx, NAME_OR_IP, "203.0.113.9");
    let said = "banned-ips.json을 읽을 수 없습니다";
    assert_eq!(run.named(cx, said), 2, "in the tab and under the field");
    assert!(run.blocked(cx, "밴"));
    run.press(cx, "escape");

    run.backend.set_people_unread(OAK, Vec::new());
    run.set_state(cx, not_running("starting"));
    for (tab, button) in [("모두", "유저 추가"), ("OP", "OP 추가"), ("밴", "밴 추가")] {
        run.click(cx, tab);
        assert!(run.disabled(cx, button), "{tab}");
    }
}

#[gpui_kit::test]
fn a_ban_is_added_by_a_name_or_an_address(cx: &mut TestAppContext) {
    let run = players(cx);
    run.click(cx, "밴");
    run.click(cx, "밴 추가");
    run.fill(cx, NAME_OR_IP, "203.0.113.9");
    run.fill(cx, REASON, "spam");
    run.answer(cx, "밴");
    let ip = "203.0.113.9".parse().unwrap();
    assert_eq!(
        run.edits(),
        [Edit::BanIp {
            ip,
            reason: Some("spam".to_string())
        }]
    );
    assert!(run.has(cx, "203.0.113.9: 밴했습니다"));

    run.click(cx, "밴 추가");
    run.fill(cx, NAME_OR_IP, "Steve");
    run.press(cx, "enter");
    assert_eq!(run.searches("Steve"), 1);
    assert_eq!(
        run.edits().last(),
        Some(&Edit::Ban {
            who: account("Steve"),
            reason: None
        })
    );
    assert_eq!(run.description(cx, "밴"), "4개");

    run.click(cx, "밴 추가");
    run.fill(cx, NAME_OR_IP, "300.1.2.3");
    assert!(run.has(cx, "이름이나 IP를 확인하세요"));
    assert!(run.blocked(cx, "밴"));
    run.fill(cx, NAME_OR_IP, "Alex");
    run.fill(cx, REASON, &"길".repeat(201));
    assert!(run.has(cx, "한 줄로 200자까지 적으세요"));
    assert!(run.blocked(cx, "밴"));
}

#[gpui_kit::test]
fn an_address_of_the_new_kind_is_banned_only_while_the_server_is_off(cx: &mut TestAppContext) {
    const LATER: &str = "서버를 끈 뒤에 밴할 수 있습니다";
    let run = players(cx);
    run.click(cx, "밴");
    run.click(cx, "밴 추가");
    run.fill(cx, NAME_OR_IP, "2001:db8::1");
    assert!(run.has(cx, LATER));
    assert!(run.blocked(cx, "밴"));
    run.press(cx, "enter");
    assert!(run.edits().is_empty());

    // The window goes by what the server does meanwhile.
    run.off(cx);
    assert!(!run.has(cx, LATER));
    run.answer(cx, "밴");
    assert_eq!(run.edits().len(), 1);
}

#[gpui_kit::test]
fn a_ban_asks_for_a_reason_and_can_be_taken_back(cx: &mut TestAppContext) {
    let run = players(cx);
    run.menu(cx, "Haneul7");
    run.entry(cx, "밴");

    assert!(run.has(cx, "Haneul7을 밴할까요?"));
    assert!(!run.has(cx, "IP도 밴"), "they are not there");
    assert!(run.focused(cx, REASON));
    run.type_text(cx, "건물 부숨");
    run.answer(cx, "밴");

    assert_eq!(
        run.edits(),
        [Edit::Ban {
            who: account("Haneul7"),
            reason: Some("건물 부숨".to_string())
        }]
    );
    assert_eq!(run.searches("Haneul7"), 0, "the number can be trusted");
    assert!(run.has(cx, "Haneul7: 밴했습니다"));
    run.click(cx, "되돌리기");
    assert_eq!(run.backend.undos(), 1);
    assert_eq!(run.description(cx, "밴"), "2개");
}

#[gpui_kit::test]
fn the_address_is_banned_too_only_of_who_is_there(cx: &mut TestAppContext) {
    let run = players(cx);
    run.menu(cx, "Mindeulle");
    run.entry(cx, "밴");
    assert!(run.has(cx, "Mindeulle를 밴할까요?"));
    assert!(!run.checked(cx, "IP도 밴"));
    run.click(cx, "IP도 밴");
    run.answer(cx, "밴");
    assert_eq!(
        run.count(&Call::BanWithIp(OAK.into(), "Mindeulle".into(), None)),
        1
    );
    assert!(run.edits().is_empty(), "the core bans both");

    run.menu(cx, "BamBird");
    run.entry(cx, "밴");
    run.answer(cx, "밴");
    assert_eq!(
        run.edits(),
        [Edit::Ban {
            who: account("BamBird"),
            reason: None
        }]
    );

    // One who leaves while the window is open has no address to ban.
    run.menu(cx, "SnowFox");
    run.entry(cx, "밴");
    run.click(cx, "IP도 밴");
    run.there(cx, &["gorani_22"]);
    assert!(!run.has(cx, "IP도 밴"));
    run.answer(cx, "밴");
    assert_eq!(run.edits().len(), 2);
}

#[gpui_kit::test]
fn a_number_that_cannot_be_trusted_is_looked_up_in_the_window(cx: &mut TestAppContext) {
    let run = players(cx);
    let mut stale = person("Haneul7");
    stale.uuid = Some(offline_uuid("elsewhere"));
    stale.trusted = false;
    run.backend.set_people(OAK, vec![stale], Vec::new());
    run.tick(cx);
    let found = account("Haneul7");
    run.backend
        .set_player_found("Haneul7", Found::Account(found.clone()));

    for (entry, answer) in [("밴", "밴"), ("OP 주기", "OP 주기")] {
        run.backend.hold_player_search();
        run.menu(cx, "Haneul7");
        run.entry(cx, entry);
        run.answer(cx, answer);
        assert!(run.blocked(cx, "찾는 중"), "{entry}");
        run.answer(cx, "취소");
        run.backend.release_player_search();
        cx.run_until_parked();
    }
    assert_eq!(run.searches("Haneul7"), 2);
    assert!(run.edits().is_empty(), "a late answer does nothing");

    run.menu(cx, "Haneul7");
    run.entry(cx, "OP 주기");
    run.answer(cx, "OP 주기");
    assert_eq!(run.edits(), [Edit::Op(found)]);
    assert!(!run.open_window(cx));
}

#[gpui_kit::test]
fn op_is_given_only_after_a_question(cx: &mut TestAppContext) {
    let run = players(cx);
    run.menu(cx, "gorani_22");
    run.entry(cx, "OP 주기");
    assert!(run.has(cx, "gorani_22에게 OP를 줄까요?"));
    assert!(run.has(cx, "관리자 명령어를 쓸 수 있습니다."));
    assert!(run.focused(cx, "취소"));
    // A stray Enter gives nothing.
    run.press(cx, "enter");
    assert!(!run.open_window(cx));
    assert!(run.edits().is_empty());

    run.menu(cx, "gorani_22");
    run.entry(cx, "OP 주기");
    run.answer(cx, "OP 주기");
    assert_eq!(run.edits(), [Edit::Op(account("gorani_22"))]);
    assert!(run.has(cx, "gorani_22: OP를 줬습니다"));
    run.click(cx, "되돌리기");
    assert_eq!(run.backend.undos(), 1);
}

#[gpui_kit::test]
fn the_menu_of_the_overview_gives_op_and_bans(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::users_mockup());
    run.click(cx, "gorani_22");
    run.entry(cx, "OP 주기");
    run.answer(cx, "OP 주기");
    assert_eq!(run.edits(), [Edit::Op(account("gorani_22"))]);
    assert!(run.has(cx, "gorani_22: OP를 줬습니다"));

    run.click(cx, "gorani_22");
    run.entry(cx, "밴");
    run.click(cx, "IP도 밴");
    run.answer(cx, "밴");
    assert_eq!(
        run.count(&Call::BanWithIp(OAK.into(), "gorani_22".into(), None)),
        1
    );
}

#[gpui_kit::test]
fn a_window_goes_with_its_server_and_does_nothing_to_another(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.hold_player_search();
    run.click(cx, "유저 추가");
    run.fill(cx, NAME, "Steve");
    run.answer(cx, "추가");
    run.select(cx, "build");
    assert!(!run.open_window(cx));
    run.backend.release_player_search();
    cx.run_until_parked();
    assert!(run.edits().is_empty());

    run.select(cx, OAK);
    run.click(cx, "유저");
    for (entry, title) in [
        ("밴", "gorani_22를 밴할까요?"),
        ("OP 주기", "gorani_22에게 OP를 줄까요?"),
    ] {
        run.menu(cx, "gorani_22");
        run.entry(cx, entry);
        assert!(run.has(cx, title));
        run.select(cx, "build");
        assert!(!run.has(cx, title), "{entry}");
        run.select(cx, OAK);
    }
    run.click(cx, "화이트리스트");
    run.switch(cx);
    assert!(run.has(cx, "화이트리스트를 켤까요?"));
    run.select(cx, "build");
    assert!(!run.has(cx, "화이트리스트를 켤까요?"));
    assert!(run.edits().is_empty());
}

#[gpui_kit::test]
fn a_window_that_is_open_while_the_server_stops_does_nothing(cx: &mut TestAppContext) {
    let run = players(cx);
    // A window with a field is blocked and says why.
    run.click(cx, "유저 추가");
    run.fill(cx, NAME, "Steve");
    run.set_state(cx, not_running("stopping"));
    assert!(run.has(cx, "서버를 끄는 중입니다"));
    assert!(run.blocked(cx, "추가"));
    // And can be used again once it is off.
    run.off(cx);
    assert!(!run.blocked(cx, "추가"));
    run.press(cx, "escape");

    // So is a question.
    run.menu(cx, "gorani_22");
    run.entry(cx, "OP 주기");
    run.set_state(cx, not_running("starting"));
    assert!(run.has(cx, "서버를 켜는 중입니다"));
    assert!(run.blocked(cx, "OP 주기"));
    run.press(cx, "enter");
    assert!(run.edits().is_empty());
}

#[gpui_kit::test]
fn the_question_of_the_whitelist_is_blocked_while_the_server_stops(cx: &mut TestAppContext) {
    let run = whitelist(cx);
    run.switch(cx);
    run.set_state(cx, not_running("stopping"));
    for answer in ["그냥 켜기", "함께 넣고 켜기"] {
        assert!(run.blocked(cx, answer), "{answer}");
    }
    assert!(run.edits().is_empty());
}

// The switch of the whitelist.

fn whitelist(cx: &mut TestAppContext) -> Run {
    let run = players(cx);
    run.click(cx, "화이트리스트");
    run
}

#[gpui_kit::test]
fn the_card_says_what_the_file_says_or_else_what_the_game_would_do(cx: &mut TestAppContext) {
    let run = players(cx);
    for tab in ["모두", "OP", "밴"] {
        run.click(cx, tab);
        assert!(!run.has(cx, SWITCH), "{tab}");
    }
    run.click(cx, "화이트리스트");
    assert!(!run.checked(cx, SWITCH));
    assert!(run.has(cx, "지금은 누구나 접속할 수 있습니다"));

    run.backend
        .put_file(OAK, "server.properties", "white-list=true\n");
    run.tick(cx);
    assert!(run.checked(cx, SWITCH));
    assert!(run.has(cx, "목록에 있는 사람만 접속할 수 있습니다"));

    // Nothing says it: the game of this version has it on, an older one off.
    run.backend.put_file(OAK, "server.properties", "motd=x\n");
    run.tick(cx);
    assert!(run.checked(cx, SWITCH));
    run.backend
        .change_config(OAK, |config| config.game = "1.21.8".to_string());
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    assert!(!run.checked(cx, SWITCH));
    assert!(run.edits().is_empty(), "nothing is switched unasked");
}

#[gpui_kit::test]
fn turning_it_on_asks_about_who_is_there_and_not_on_it(cx: &mut TestAppContext) {
    let run = whitelist(cx);
    run.switch(cx);
    assert!(run.has(cx, "화이트리스트를 켤까요?"));
    assert!(run.has(cx, "지금 접속한 gorani_22는 목록에 없습니다."));
    assert!(run.focused(cx, "취소"));
    run.answer(cx, "취소");
    assert!(run.edits().is_empty());
    assert!(!run.checked(cx, SWITCH));

    run.switch(cx);
    run.answer(cx, "그냥 켜기");
    assert_eq!(run.edits(), [Edit::WhitelistOn(true)]);
    assert!(run.checked(cx, SWITCH));
    assert!(run.has(cx, "화이트리스트를 켰습니다"));
    run.click(cx, "되돌리기");
    assert!(!run.checked(cx, SWITCH));
}

#[gpui_kit::test]
fn who_is_there_is_put_in_before_it_is_turned_on(cx: &mut TestAppContext) {
    let run = whitelist(cx);
    run.switch(cx);
    run.answer(cx, "함께 넣고 켜기");

    assert_eq!(
        run.edits(),
        [Edit::Allow(account("gorani_22")), Edit::WhitelistOn(true)]
    );
    assert!(run.checked(cx, SWITCH));
    assert_eq!(run.description(cx, "화이트리스트"), "5개");
    assert!(run.has(cx, "화이트리스트를 켰습니다"));

    // All of it is taken back.
    run.click(cx, "되돌리기");
    assert_eq!(run.backend.undos(), 2);
    assert!(!run.checked(cx, SWITCH));
    assert_eq!(run.description(cx, "화이트리스트"), "4개");
}

#[gpui_kit::test]
fn it_is_turned_on_only_once_every_one_of_them_is_seen_on_it(cx: &mut TestAppContext) {
    let run = whitelist(cx);
    run.backend.hold_people_changes();
    run.switch(cx);
    run.answer(cx, "함께 넣고 켜기");

    assert_eq!(run.edits(), [Edit::Allow(account("gorani_22"))]);
    assert!(run.disabled(cx, SWITCH));
    assert!(run.has(cx, "바꾸는 중입니다"));
    run.backend.release_people_changes();
    cx.run_until_parked();
    assert_eq!(run.edits().last(), Some(&Edit::WhitelistOn(true)));
    assert!(!run.disabled(cx, SWITCH));
}

#[gpui_kit::test]
fn where_one_cannot_be_put_in_it_stays_off_and_the_names_are_told(cx: &mut TestAppContext) {
    let run = whitelist(cx);
    // One of a bridge whom no file tells the number of.
    run.there(cx, &["BamBird", "gorani_22", ".Alex"]);
    run.backend.set_player_found(".Alex", Found::StartFirst);
    run.switch(cx);
    assert!(run.has(cx, "지금 접속한 gorani_22, .Alex는 목록에 없습니다."));
    run.answer(cx, "함께 넣고 켜기");

    assert_eq!(run.edits(), [Edit::Allow(account("gorani_22"))]);
    assert!(run.has(cx, "화이트리스트를 켜지 않았습니다"));
    assert!(run.has(cx, ".Alex를 넣지 못했습니다."));
    assert!(!run.checked(cx, SWITCH));
    run.close_dialog(cx);

    // So too where the server does not take it.
    run.there(cx, &["Haneul7"]);
    run.backend.set_people_not_taken(&["nope"]);
    run.switch(cx);
    run.answer(cx, "함께 넣고 켜기");
    assert!(run.has(cx, "Haneul7을 넣지 못했습니다."));
    assert!(!run.edits().contains(&Edit::WhitelistOn(true)));
}

#[gpui_kit::test]
fn only_who_is_there_at_the_press_is_put_in(cx: &mut TestAppContext) {
    let run = whitelist(cx);
    run.there(cx, &["gorani_22", "Haneul7"]);
    run.switch(cx);
    run.there(cx, &["Haneul7"]);
    assert!(run.has(cx, "지금 접속한 Haneul7은 목록에 없습니다."));
    run.answer(cx, "함께 넣고 켜기");
    assert_eq!(
        run.edits(),
        [Edit::Allow(account("Haneul7")), Edit::WhitelistOn(true)]
    );
}

#[gpui_kit::test]
fn where_nobody_would_be_left_out_it_is_switched_at_once(cx: &mut TestAppContext) {
    let run = whitelist(cx);
    run.there(cx, &["BamBird", "Mindeulle"]);
    run.switch(cx);
    assert_eq!(run.edits(), [Edit::WhitelistOn(true)]);
    assert!(run.checked(cx, SWITCH));

    run.switch(cx);
    assert_eq!(run.edits().last(), Some(&Edit::WhitelistOn(false)));
    assert!(run.has(cx, "화이트리스트를 껐습니다"));

    // Nobody is there on a server that is off.
    run.off(cx);
    run.switch(cx);
    assert!(!run.has(cx, "화이트리스트를 켤까요?"));
    assert_eq!(run.edits().last(), Some(&Edit::WhitelistOn(true)));
}

#[gpui_kit::test]
fn the_switch_waits_while_the_server_starts_and_tells_what_was_not_taken(cx: &mut TestAppContext) {
    let run = whitelist(cx);
    run.there(cx, &[]);
    run.backend.set_people_not_taken(&[]);
    run.switch(cx);
    assert!(run.has(cx, "바꾸지 못했습니다"));
    assert!(!run.checked(cx, SWITCH));
    run.close_dialog(cx);

    run.set_state(cx, not_running("starting"));
    assert!(run.disabled(cx, SWITCH));
    assert!(run.has(cx, "서버를 켜는 중입니다"));
}

#[gpui_kit::test]
fn an_open_settings_page_shows_what_was_switched(cx: &mut TestAppContext) {
    let run = players(cx);
    run.open_page(cx, Page::Settings);
    run.click(cx, "자주 쓰는 것");
    assert!(!run.checked(cx, IN_SETTINGS));

    run.open_page(cx, Page::Users);
    run.click(cx, "화이트리스트");
    run.switch(cx);
    run.answer(cx, "그냥 켜기");

    run.open_page(cx, Page::Settings);
    assert!(run.checked(cx, IN_SETTINGS));
    assert!(run.disabled(cx, "저장"));
}

/// The settings page is in front while the switch is still being turned on.
fn switching_behind(cx: &mut TestAppContext) -> Run {
    let run = players(cx);
    run.backend.hold_people_changes();
    run.click(cx, "화이트리스트");
    run.switch(cx);
    run.answer(cx, "그냥 켜기");
    run.open_page(cx, Page::Settings);
    run.click(cx, "자주 쓰는 것");
    assert!(!run.checked(cx, IN_SETTINGS), "not switched yet");
    run
}

fn switched(run: &Run, cx: &mut TestAppContext) {
    run.backend.release_people_changes();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn an_open_settings_page_follows_a_switch_that_ends_while_it_is_open(cx: &mut TestAppContext) {
    let run = switching_behind(cx);
    switched(&run, cx);
    assert!(run.checked(cx, IN_SETTINGS));
    assert!(run.disabled(cx, "저장"));
}

#[gpui_kit::test]
fn what_is_typed_in_the_settings_stays_when_a_switch_ends(cx: &mut TestAppContext) {
    let run = switching_behind(cx);
    run.fill(cx, "최대 인원", "30");
    switched(&run, cx);
    assert!(run.checked(cx, IN_SETTINGS));
    assert_eq!(run.value(cx, "최대 인원"), "30");
    assert!(!run.disabled(cx, "저장"));
}

#[gpui_kit::test]
fn a_switch_chosen_in_the_settings_is_no_change_once_the_file_says_it(cx: &mut TestAppContext) {
    let run = switching_behind(cx);
    run.click(cx, IN_SETTINGS);
    assert!(run.checked(cx, IN_SETTINGS));
    assert!(!run.disabled(cx, "저장"));
    switched(&run, cx);
    assert!(run.checked(cx, IN_SETTINGS));
    assert!(run.disabled(cx, "저장"));
}

#[gpui_kit::test]
fn a_server_without_the_file_is_the_same_on_both_pages(cx: &mut TestAppContext) {
    let backend = DemoBackend::users_mockup();
    backend.remove_file(OAK, "server.properties");
    let run = shown(cx, backend);
    run.click(cx, "화이트리스트");
    assert!(run.checked(cx, SWITCH), "the game has it on since 26.3");

    run.open_page(cx, Page::Settings);
    run.click(cx, "자주 쓰는 것");
    assert!(run.checked(cx, IN_SETTINGS));
    run.fill(cx, "최대 인원", "30");
    run.click(cx, "저장");
    let written = run.backend.file_text(OAK, "server.properties").unwrap();
    assert!(written.contains("max-players=30"), "{written}");
    assert!(written.contains("white-list=true"), "{written}");

    run.open_page(cx, Page::Users);
    assert!(run.checked(cx, SWITCH));
}

#[gpui_kit::test]
fn enter_in_a_question_does_only_what_the_button_with_the_focus_does(cx: &mut TestAppContext) {
    const TITLE: &str = "gorani_22에게 OP를 줄까요?";
    let run = players(cx);
    let ask = |cx: &mut TestAppContext| {
        run.menu(cx, "gorani_22");
        run.entry(cx, "OP 주기");
    };
    ask(cx);
    run.tab_to(cx, "OP 주기");
    run.press(cx, "enter");
    assert!(!run.asks(cx, TITLE));
    assert_eq!(run.edits(), [Edit::Op(account("gorani_22"))]);
}

#[gpui_kit::test]
fn enter_on_one_answer_of_the_whitelist_does_not_give_the_other(cx: &mut TestAppContext) {
    const TITLE: &str = "화이트리스트를 켤까요?";
    let run = whitelist(cx);
    run.switch(cx);
    run.tab_to(cx, "그냥 켜기");
    run.press(cx, "enter");
    assert!(!run.asks(cx, TITLE));
    assert_eq!(run.edits(), [Edit::WhitelistOn(true)]);

    run.switch(cx);
    run.switch(cx);
    run.tab_to(cx, "함께 넣고 켜기");
    run.press(cx, "enter");
    assert!(!run.asks(cx, TITLE));
    let edits = run.edits();
    assert!(edits.len() > 3, "{edits:?}");
    assert_eq!(edits.last(), Some(&Edit::WhitelistOn(true)));
}

#[gpui_kit::test]
fn the_question_of_the_whitelist_goes_when_it_has_nothing_to_ask(cx: &mut TestAppContext) {
    const TITLE: &str = "화이트리스트를 켤까요?";
    let run = whitelist(cx);
    run.switch(cx);
    run.there(cx, &[]);
    assert!(!run.asks(cx, TITLE), "nobody is missing any more");
    assert!(!run.checked(cx, SWITCH));

    run.there(cx, &["gorani_22"]);
    run.switch(cx);
    assert!(run.asks(cx, TITLE));
    run.off(cx);
    assert!(!run.asks(cx, TITLE), "the server is off");
    assert!(!run.checked(cx, SWITCH));
    assert!(run.edits().is_empty());
}

#[gpui_kit::test]
fn a_window_goes_when_its_server_cannot_be_read_any_more(cx: &mut TestAppContext) {
    let run = players(cx);
    // One that runs is kept as it was read; one that is off is not.
    run.off(cx);
    run.menu(cx, "gorani_22");
    run.entry(cx, "OP 주기");
    run.backend.break_server(OAK, BrokenWhy::Unreadable);
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    assert!(!run.asks(cx, "gorani_22에게 OP를 줄까요?"));
    assert!(run.edits().is_empty());
}

#[gpui_kit::test]
fn what_is_chosen_cannot_be_changed_while_a_name_is_looked_up(cx: &mut TestAppContext) {
    let run = players(cx);
    run.backend.set_player_found("Steve", Found::NoSuchPlayer);
    run.backend.hold_player_search();
    run.click(cx, "유저 추가");
    run.fill(cx, NAME, "Steve");
    run.answer(cx, "추가");
    for choice in ["화이트리스트에 넣기", "OP 주기"] {
        assert!(run.disabled(cx, choice), "{choice}");
        run.click(cx, choice);
    }
    run.backend.release_player_search();
    cx.run_until_parked();
    assert!(!run.disabled(cx, "OP 주기"));
    assert!(run.checked(cx, "화이트리스트에 넣기"));
    assert!(!run.checked(cx, "OP 주기"));
    run.answer(cx, "취소");

    let mut stale = person("Haneul7");
    stale.uuid = Some(offline_uuid("elsewhere"));
    stale.trusted = false;
    run.backend.set_people(OAK, vec![stale], Vec::new());
    run.there(cx, &["Haneul7"]);
    run.tick(cx);
    run.backend.hold_player_search();
    run.menu(cx, "Haneul7");
    run.entry(cx, "밴");
    run.answer(cx, "밴");
    assert!(run.disabled(cx, "IP도 밴"));
    run.backend.release_player_search();
}

#[gpui_kit::test]
fn why_no_account_was_found_is_not_said_of_the_reason_of_a_ban(cx: &mut TestAppContext) {
    const SAID: &str = "그런 이름의 계정이 없습니다";
    let run = players(cx);
    let mut stale = person("Haneul7");
    stale.uuid = Some(offline_uuid("elsewhere"));
    stale.trusted = false;
    run.backend.set_people(OAK, vec![stale], Vec::new());
    run.tick(cx);
    run.backend.set_player_found("Haneul7", Found::NoSuchPlayer);
    run.menu(cx, "Haneul7");
    run.entry(cx, "밴");
    run.answer(cx, "밴");
    let places = run.places(cx, SAID);
    assert!(places.contains("people-ban-unfound"), "{places}");
    assert!(!places.contains("input-error"), "{places}");
}

#[gpui_kit::test]
fn the_switch_says_itself_why_it_cannot_be_turned(cx: &mut TestAppContext) {
    let run = whitelist(cx);
    assert_eq!(run.description(cx, SWITCH), "");
    run.set_state(cx, not_running("starting"));
    assert_eq!(run.description(cx, SWITCH), "서버를 켜는 중입니다");
}

#[gpui_kit::test]
fn the_windows_are_used_with_the_keyboard(cx: &mut TestAppContext) {
    let run = players(cx);
    run.tab_to(cx, "유저 추가");
    run.press(cx, "enter");
    assert!(run.focused(cx, NAME));
    run.type_text(cx, "Steve");
    run.press(cx, "enter");
    assert_eq!(run.edits(), [Edit::Allow(account("Steve"))]);

    run.click(cx, "화이트리스트");
    run.tab_to(cx, SWITCH);
    run.press(cx, "space");
    assert!(run.has(cx, "화이트리스트를 켤까요?"));
}

#[gpui_kit::test]
fn the_switch_of_the_whitelist_stands_as_far_from_its_list_as_cards_do(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::users_mockup());
    run.open_page(cx, Page::Users);
    run.click(cx, "화이트리스트");
    let gaps = run.step(cx, |window, _| common::card_gaps(window));
    assert_eq!(gaps, [mcsm_ui::tokens::size::CARD_GAP]);
}

// The mends of the design

#[gpui_kit::test]
fn while_the_server_is_off_the_blue_button_is_that_of_the_page(cx: &mut TestAppContext) {
    let run = shown(cx, DemoBackend::users_mockup());
    run.off(cx);
    let blue = run.step(cx, |window, _| {
        ["켜기", "유저 추가"].map(|name| common::is_blue(window, name))
    });
    assert_eq!(blue, [false, true]);
}
