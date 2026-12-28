//! The page of the players of a server: its tabs and lines, what the menu of a
//! line does and how it is taken back, what a running server does not take,
//! late answers, what is blocked, when it is read anew, the search, the
//! keyboard, and the same menu on the players of the overview. Nothing here
//! touches the disk, the network or a server.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window,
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
    AppModel, Desktop, Notification, Page,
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
    assert!(!run.has(cx, "OP 주기"), "which asks, and comes later");
    assert_eq!(run.named(cx, "밴"), 1, "only the tab is called so");
    run.press(cx, "escape");

    run.menu(cx, "Haneul7");
    assert!(run.has(cx, "화이트리스트에 넣기"));
    assert!(!run.has(cx, "OP 빼기"));
    assert!(!run.has(cx, "내보내기"), "they are not there");
    run.press(cx, "escape");

    run.menu(cx, "xX_boom_Xx");
    assert!(run.has(cx, "밴 풀기"));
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
        (Found::NoSuchPlayer, "그런 이름의 유저가 없습니다."),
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

    run.step(cx, |window, cx| window.input("zz", cx));
    assert!(run.has(cx, "아무도 없습니다"));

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
