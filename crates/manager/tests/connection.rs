//! The page of the connection: what it says of each state, that nothing is asked
//! outside before the user agreed, what a late answer does, the ports, the
//! firewall, the domain, the guide and what the button of the header copies.
//! Nothing here touches the disk, the network, the firewall or a server.

use std::{
    cell::{Cell, RefCell},
    net::Ipv4Addr,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, Pixels, TestAppContext, Window, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    reach::{
        Answer, Astray, Held, Holder, News, NotAllowed, OwnPort, Port, PortKey, Proto, Wall, What,
    },
    run::RunState,
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Page, Part,
    demo::{Call, DEMO_OUTSIDE, DemoBackend},
    open_main_window,
};

use mcsm_ui::tokens::size;

mod common;

const OAK: &str = "oak";

#[derive(Default)]
struct FakeDesktop {
    quits: Cell<usize>,
    /// What was said beside the icon.
    told: RefCell<Vec<Notification>>,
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
        true
    }

    fn minimize(&self, _: &mut Window) {}
}

struct Run {
    backend: Rc<DemoBackend>,
    model: Entity<AppModel>,
    desktop: Rc<FakeDesktop>,
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop::default());
    let shown = desktop.clone();
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), shown, cx);
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run {
        backend,
        model,
        desktop,
    };
    let window = run.open(cx);
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    run
}

/// The mockup with its page of the connection in front.
fn page_of(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    let run = launch(cx, backend);
    run.click(cx, "연결");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Connection);
    run
}

fn new_page(cx: &mut TestAppContext) -> Run {
    page_of(cx, DemoBackend::reach_mockup())
}

/// The user has said once that it may be asked outside.
fn agreed() -> DemoBackend {
    let backend = DemoBackend::reach_mockup();
    let mut settings = backend.settings_now();
    settings.asked_outside = true;
    settings.looks_itself = Some(true);
    backend.set_settings(settings);
    backend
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

    fn click_id(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |window, cx| window.click(id, cx));
    }

    /// The button of this name in the dialog in front.
    fn answer(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .find_all_by_label(name)
                .into_iter()
                .find(|found| format!("{:?}", found.path()).contains("dialog-"))
                .unwrap_or_else(|| panic!("no dialog answers {name}"));
            let id = found.path().last().unwrap().clone();
            window.click(id, cx);
        });
    }

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.step(cx, |window, cx| window.press(key, cx));
    }

    fn input(&self, cx: &mut TestAppContext, text: &str) {
        let text = text.to_string();
        self.step(cx, move |window, cx| window.input(&text, cx));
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

    /// What is said below a name, such as of a row of the ports.
    fn description(&self, cx: &mut TestAppContext, name: &str) -> String {
        let window = self.open(cx);
        gpui_kit::VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            window
                .find_by_label(name)
                .description()
                .unwrap_or_default()
                .to_string()
        })
    }

    fn count(&self, matches: impl Fn(&Call) -> bool) -> usize {
        self.backend.calls().iter().filter(|c| matches(c)).count()
    }

    fn checks(&self) -> usize {
        self.count(|call| matches!(call, Call::CheckOutside(_)))
    }

    fn notes(&self) -> usize {
        self.count(|call| matches!(call, Call::NoteCheck(_)))
    }

    fn allows(&self) -> Vec<bool> {
        let calls = self.backend.calls().into_iter();
        calls
            .filter_map(|call| match call {
                Call::Allow(_, over_block) => Some(over_block),
                _ => None,
            })
            .collect()
    }

    fn set_state(&self, cx: &mut TestAppContext, state: RunState) {
        self.backend.set_state(OAK, state);
        cx.run_until_parked();
    }

    fn select(&self, cx: &mut TestAppContext, id: &str) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.select(id, cx)));
        cx.run_until_parked();
    }

    fn wait(&self, cx: &mut TestAppContext, seconds: u64) {
        for _ in 0..seconds {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
    }

    /// What the button of the header copies.
    fn copied(&self, cx: &mut TestAppContext) -> Option<String> {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()));
        self.click_id(cx, "copy-address");
        cx.read_from_clipboard().and_then(|item| item.text())
    }

    /// Where the page says what it knows of the server.
    fn said(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.has(cx, text)
    }
}

// The first look

#[gpui_kit::test]
fn the_page_is_at_the_bottom_of_the_menu_and_says_that_nothing_is_known_yet(
    cx: &mut TestAppContext,
) {
    let run = new_page(cx);
    for text in [
        "친구에게 줄 주소",
        "확인하면 나옵니다",
        "밖에서 접속되는지 아직 확인하지 않았습니다",
        "공유기에서 열 포트",
        "192.168.0.10",
    ] {
        assert!(run.said(cx, text), "{text}");
    }
    assert!(run.has(cx, "확인"));
    assert!(!run.has(cx, "복사"));
    assert_eq!(run.description(cx, "마인크래프트"), "25565, TCP");
    assert_eq!(run.description(cx, "Simple Voice Chat"), "24454, UDP");
    assert_eq!(run.description(cx, "BlueMap"), "8100, TCP, 열지 않음");
    // Of all the pages it is the last of the menu.
    let lowest = run.step(cx, |window, _| {
        let top = |name| window.find_by_label(name).bounds().top();
        (top("연결") > top("예약"), top("연결") > top("백업"))
    });
    assert_eq!(lowest, (true, true));
    assert_eq!((run.checks(), run.notes()), (0, 0));
}

#[gpui_kit::test]
fn nothing_is_asked_outside_before_the_user_agreed_and_cancel_asks_nothing(
    cx: &mut TestAppContext,
) {
    let run = new_page(cx);
    run.click(cx, "확인");
    assert!(run.said(cx, "밖에서 접속되는지 확인할까요?"));
    assert!(run.said(
        cx,
        "ipify.org에서 이 PC의 인터넷 주소를 알아내고, 그 주소와 포트를 mcstatus.io에 보냅니다. 그다음부터는 저절로도 확인합니다."
    ));
    // A stray Enter does not agree for the user.
    assert!(run.focused(cx, "취소"));
    run.press(cx, "enter");
    assert!(!run.said(cx, "밖에서 접속되는지 확인할까요?"));
    assert_eq!(run.checks(), 0);
    assert!(!run.backend.settings_now().asked_outside);

    run.click(cx, "확인");
    run.answer(cx, "취소");
    assert_eq!(run.checks(), 0);
}

#[gpui_kit::test]
fn agreeing_once_is_kept_and_no_question_comes_again(cx: &mut TestAppContext) {
    let run = new_page(cx);
    run.click(cx, "확인");
    run.answer(cx, "확인");
    let settings = run.backend.settings_now();
    assert!(settings.asked_outside && settings.looks_itself == Some(true));
    assert_eq!((run.checks(), run.notes()), (1, 1));
    assert!(run.said(cx, "밖에서 접속됩니다"));

    run.click(cx, "다시 확인");
    assert!(!run.said(cx, "밖에서 접속되는지 확인할까요?"));
    assert_eq!(run.checks(), 2);
}

/// The question of before did not say that the app looks by itself too.
#[gpui_kit::test]
fn who_agreed_to_the_button_alone_has_the_new_question_once(cx: &mut TestAppContext) {
    for agrees in [true, false] {
        let backend = agreed();
        let mut settings = backend.settings_now();
        settings.looks_itself = None;
        backend.set_settings(settings);
        let run = page_of(cx, backend);
        assert_eq!(run.backend.settings_now().looks_itself, None);

        run.click(cx, "확인");
        assert!(run.said(cx, "밖에서 접속되는지 확인할까요?"));
        assert_eq!(run.checks(), 0);
        run.answer(cx, if agrees { "확인" } else { "취소" });
        let settings = run.backend.settings_now();
        assert_eq!(settings.looks_itself, Some(agrees));
        assert!(settings.asked_outside, "the button is as it was");
        assert_eq!(run.checks(), usize::from(agrees));

        run.click(cx, if agrees { "다시 확인" } else { "확인" });
        assert!(!run.said(cx, "밖에서 접속되는지 확인할까요?"));
        assert_eq!(run.checks(), 1 + usize::from(agrees));
        let settings = run.backend.settings_now();
        assert_eq!(settings.looks_itself, Some(agrees));
    }
}

// What a check comes to

#[gpui_kit::test]
fn the_page_says_that_it_is_checking_while_it_is(cx: &mut TestAppContext) {
    let run = page_of(cx, agreed());
    run.backend.hold_checks();
    run.click(cx, "확인");
    assert!(run.said(cx, "확인하는 중"));
    assert!(run.disabled(cx, "확인"));
    run.backend.release_checks();
    cx.run_until_parked();
    assert!(run.said(cx, "밖에서 접속됩니다"));
}

#[gpui_kit::test]
fn an_open_server_is_said_to_be_reachable_with_its_address_and_open_port(cx: &mut TestAppContext) {
    let run = page_of(cx, agreed());
    run.click(cx, "확인");
    let address = DEMO_OUTSIDE.to_string();
    for text in ["밖에서 접속됩니다", "방금 확인", address.as_str()] {
        assert!(run.said(cx, text), "{text}");
    }
    assert!(run.has(cx, "다시 확인"));
    assert_eq!(run.description(cx, "마인크래프트"), "25565, TCP, 열림");
    assert_eq!(
        run.description(cx, "Simple Voice Chat"),
        "24454, UDP, 확인할 수 없음"
    );
    assert_eq!(run.description(cx, "BlueMap"), "8100, TCP, 열지 않음");
    assert!(!run.said(cx, "Windows 방화벽"));
    run.click(cx, "복사");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied, Some(address));
    assert!(run.has(cx, "복사했습니다"));
}

#[gpui_kit::test]
fn a_server_that_cannot_be_reached_shows_what_may_be_in_the_way(cx: &mut TestAppContext) {
    let backend = agreed();
    // Nothing before the router is in the way.
    backend.set_wall(OAK, Wall::Open);
    backend.set_finds(backend.finds(OAK, Answer::Closed));
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    for text in [
        "밖에서 접속되지 않습니다",
        "켜져 있습니다",
        "Windows 방화벽",
        "허용되어 있습니다",
        "TCP 25565가 열려 있지 않은 것 같습니다",
    ] {
        assert!(run.said(cx, text), "{text}");
    }
    assert_eq!(run.description(cx, "마인크래프트"), "25565, TCP, 닫힘");
    assert!(!run.has(cx, "허용하기"));
}

#[gpui_kit::test]
fn what_could_not_be_found_out_is_not_said_to_be_unreachable(cx: &mut TestAppContext) {
    let backend = agreed();
    let mut lost = backend.finds(OAK, Answer::Unknown);
    lost.at_home = None;
    backend.set_finds(lost);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, "확인하지 못했습니다"));
    for text in [
        "밖에서 접속되지 않습니다",
        "밖에서 접속됩니다",
        "Windows 방화벽",
    ] {
        assert!(!run.said(cx, text), "{text}");
    }
    assert!(run.said(cx, "확인하면 나옵니다"));
}

#[gpui_kit::test]
fn a_server_that_is_off_cannot_be_checked_and_no_result_is_claimed(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.found_before(OAK, Answer::Open, Duration::from_secs(3600));
    backend.set_state(OAK, RunState::Stopped);
    let run = page_of(cx, backend);
    assert!(run.said(cx, "서버를 켜면 확인할 수 있습니다"));
    assert!(run.disabled(cx, "다시 확인"));
    assert!(!run.said(cx, "밖에서 접속됩니다"));
    // The address to give is still the one known.
    assert!(run.said(cx, &DEMO_OUTSIDE.to_string()));
    assert_eq!(run.description(cx, "마인크래프트"), "25565, TCP");

    run.set_state(
        cx,
        RunState::Running {
            since: SystemTime::now(),
        },
    );
    assert!(run.said(cx, "밖에서 접속됩니다"));
    assert!(run.said(cx, "1시간 전 확인"));
    assert!(!run.disabled(cx, "다시 확인"));
}

#[gpui_kit::test]
fn a_server_that_is_starting_cannot_be_checked(cx: &mut TestAppContext) {
    let backend = agreed();
    let since = SystemTime::now();
    backend.set_state(OAK, RunState::Starting { since });
    let run = page_of(cx, backend);
    assert!(run.disabled(cx, "확인"));
}

// Answers that come late

#[gpui_kit::test]
fn an_answer_that_comes_after_the_server_stopped_is_dropped(cx: &mut TestAppContext) {
    let run = page_of(cx, agreed());
    run.backend.hold_checks();
    run.click(cx, "확인");
    run.set_state(cx, RunState::Stopped);
    run.backend.release_checks();
    cx.run_until_parked();
    assert_eq!(run.notes(), 0);
    assert!(!run.said(cx, "밖에서 접속됩니다"));
}

#[gpui_kit::test]
fn an_answer_that_comes_after_a_restart_is_dropped(cx: &mut TestAppContext) {
    let run = page_of(cx, agreed());
    run.backend.hold_checks();
    run.click(cx, "확인");
    run.set_state(cx, RunState::Stopped);
    run.set_state(
        cx,
        RunState::Running {
            since: SystemTime::now(),
        },
    );
    assert!(!run.said(cx, "확인하는 중"));
    run.backend.release_checks();
    cx.run_until_parked();
    assert_eq!(run.notes(), 0);
}

#[gpui_kit::test]
fn an_answer_that_comes_after_another_server_was_chosen_is_dropped(cx: &mut TestAppContext) {
    let run = page_of(cx, agreed());
    run.backend.hold_checks();
    run.click(cx, "확인");
    run.select(cx, "lab");
    run.select(cx, OAK);
    assert!(!run.said(cx, "확인하는 중"));
    run.backend.release_checks();
    cx.run_until_parked();
    assert_eq!(run.notes(), 0);
    assert!(run.said(cx, "밖에서 접속되는지 아직 확인하지 않았습니다"));
}

#[gpui_kit::test]
fn an_answer_that_comes_after_the_page_was_left_is_dropped(cx: &mut TestAppContext) {
    let run = page_of(cx, agreed());
    run.backend.hold_checks();
    run.click(cx, "확인");
    run.click(cx, "현황");
    run.click(cx, "연결");
    run.backend.release_checks();
    cx.run_until_parked();
    assert_eq!(run.notes(), 0);
    assert!(run.said(cx, "밖에서 접속되는지 아직 확인하지 않았습니다"));
}

#[gpui_kit::test]
fn an_answer_the_site_had_already_is_asked_once_more_after_its_wait(cx: &mut TestAppContext) {
    let backend = agreed();
    let mut old = backend.finds(OAK, Answer::Closed);
    // The age is read off the wall clock: one counted in hours does not change
    // however slow the PC is.
    old.checked.at = SystemTime::now() - Duration::from_secs(2 * 3600);
    old.checked.again_in = Some(Duration::from_secs(40));
    backend.set_finds(old);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, "2시간 전 확인"));
    assert!(run.said(cx, "40초 뒤 다시 확인"));
    assert!(run.disabled(cx, "다시 확인"));
    run.wait(cx, 1);
    assert!(run.said(cx, "39초 뒤 다시 확인"));
    assert_eq!(run.checks(), 1);
    run.wait(cx, 39);
    assert_eq!(run.checks(), 2);
    // Once: what comes then stands, though the site had that too.
    assert!(!run.said(cx, "40초 뒤 다시 확인"));
    assert!(!run.disabled(cx, "다시 확인"));
    run.wait(cx, 120);
    assert_eq!(run.checks(), 2);
}

/// The demo after a check whose answer the site had, `wait` seconds from a new one.
fn held_back(cx: &mut TestAppContext, wait: u64) -> Run {
    let backend = agreed();
    let mut old = backend.finds(OAK, Answer::Closed);
    old.checked.again_in = Some(Duration::from_secs(wait));
    backend.set_finds(old);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    run
}

#[gpui_kit::test]
fn one_press_counts_once_though_it_is_asked_once_more(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_wall(OAK, Wall::Open);
    let mut old = backend.finds(OAK, Answer::Closed);
    old.checked.again_in = Some(Duration::from_secs(5));
    backend.set_finds(old);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    run.wait(cx, 5);
    assert_eq!(run.checks(), 2);
    assert_eq!(run.notes(), 2);
    assert_eq!(run.backend.kept(OAK).fails, 1);
}

#[gpui_kit::test]
fn nothing_is_asked_when_a_wait_ends_after_the_page_was_left(cx: &mut TestAppContext) {
    let run = held_back(cx, 5);
    run.click(cx, "현황");
    run.wait(cx, 10);
    assert_eq!(run.checks(), 1);
    run.click(cx, "연결");
    assert!(!run.disabled(cx, "다시 확인"));
    assert_eq!(run.checks(), 1);
}

#[gpui_kit::test]
fn a_wait_still_holds_when_the_page_is_come_back_to(cx: &mut TestAppContext) {
    let run = held_back(cx, 30);
    run.click(cx, "현황");
    run.wait(cx, 10);
    run.click(cx, "연결");
    assert!(run.said(cx, "20초 뒤 다시 확인"));
    assert!(run.disabled(cx, "다시 확인"));
    run.select(cx, "lab");
    run.select(cx, OAK);
    assert!(run.disabled(cx, "다시 확인"));
    run.wait(cx, 20);
    assert_eq!(run.checks(), 2);
}

#[gpui_kit::test]
fn a_server_that_started_anew_is_held_back_until_the_wait_is_over(cx: &mut TestAppContext) {
    let run = held_back(cx, 30);
    run.set_state(cx, RunState::Stopped);
    assert!(!run.said(cx, "30초 뒤 다시 확인"));
    run.set_state(
        cx,
        RunState::Running {
            since: SystemTime::now(),
        },
    );
    assert!(run.said(cx, "30초 뒤 다시 확인"));
    assert!(run.disabled(cx, "다시 확인"));
}

#[gpui_kit::test]
fn another_address_is_not_held_back_by_the_wait_for_the_one_before(cx: &mut TestAppContext) {
    let run = held_back(cx, 30);
    run.click(cx, "주소 메뉴");
    run.click(cx, "내 도메인 쓰기");
    run.input(cx, "mc.example.com");
    run.answer(cx, "쓰기");
    assert!(!run.disabled(cx, "확인"));
}

// The address

#[gpui_kit::test]
fn the_button_of_the_header_copies_the_address_outside_once_it_was_found_to_work(
    cx: &mut TestAppContext,
) {
    let backend = agreed();
    backend.set_finds(backend.finds(OAK, Answer::Closed));
    let run = page_of(cx, backend);
    assert_eq!(run.copied(cx).as_deref(), Some("192.168.0.12:25565"));
    run.click(cx, "확인");
    assert_eq!(run.copied(cx).as_deref(), Some("192.168.0.12:25565"));
    let open = run.backend.finds(OAK, Answer::Open);
    run.backend.set_finds(open);
    run.click(cx, "다시 확인");
    assert_eq!(run.copied(cx), Some(DEMO_OUTSIDE.to_string()));
}

#[gpui_kit::test]
fn a_domain_of_the_user_is_shown_and_asked_about_in_place_of_the_address(cx: &mut TestAppContext) {
    let run = page_of(cx, agreed());
    run.click(cx, "주소 메뉴");
    run.click(cx, "내 도메인 쓰기");
    run.input(cx, "not a domain");
    assert!(run.disabled(cx, "쓰기"));
    assert!(run.said(cx, "mc.example.com 같은 주소를 적으세요"));
    run.press(cx, "enter");
    assert_eq!(run.count(|c| matches!(c, Call::ChangeConnection(..))), 0);
    for _ in 0.."not a domain".len() {
        run.press(cx, "backspace");
    }
    run.input(cx, "mc.example.com:30000");
    run.answer(cx, "쓰기");
    assert_eq!(
        run.backend.kept(OAK).domain.as_deref(),
        Some("mc.example.com")
    );
    assert!(run.said(cx, "mc.example.com:30000"));
    assert!(run.said(cx, "밖에서 접속되는지 아직 확인하지 않았습니다"));

    let mut astray = run.backend.finds(OAK, Answer::Closed);
    astray.astray = Some(Astray::Elsewhere);
    run.backend.set_finds(astray);
    run.click(cx, "확인");
    assert!(run.said(cx, "도메인이 다른 주소를 가리킵니다"));

    run.click(cx, "주소 메뉴");
    run.click(cx, "인터넷 주소 쓰기");
    assert_eq!(run.backend.kept(OAK).domain, None);
    assert!(!run.said(cx, "도메인이 다른 주소를 가리킵니다"));
}

#[gpui_kit::test]
fn a_domain_that_cannot_be_found_is_not_said_to_point_elsewhere(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.change_kept(OAK, |kept| {
        kept.set_domain(Some(("mc.example.com".to_string(), None)))
    });
    let mut lost = backend.finds(OAK, Answer::Closed);
    lost.astray = Some(Astray::Unfound);
    backend.set_finds(lost);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, "도메인의 주소를 찾지 못했습니다"));
}

#[gpui_kit::test]
fn a_changed_address_is_told_of_and_copied(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.found_before(OAK, Answer::Open, Duration::from_secs(60));
    backend.change_kept(OAK, |kept| kept.moved = Some(SystemTime::now()));
    let run = page_of(cx, backend);
    assert!(run.said(cx, "접속 주소가 바뀌었습니다"));
    assert!(run.said(cx, "친구에게 새 주소를 알려 주세요"));
    assert!(run.has(cx, "복사"));
    assert!(!run.said(cx, "밖에서 접속됩니다"));
    // What the router let through does not change with the address.
    assert_eq!(run.description(cx, "마인크래프트"), "25565, TCP, 열림");
}

#[gpui_kit::test]
fn an_open_found_after_the_address_changed_is_said_without_the_address_too(
    cx: &mut TestAppContext,
) {
    let backend = agreed();
    backend.change_kept(OAK, |kept| {
        kept.set_domain(Some(("mc.example.com".to_string(), None)));
        kept.moved = Some(SystemTime::now() - Duration::from_secs(60));
    });
    // The service that tells the address does not answer; the other one does.
    let mut found = backend.finds(OAK, Answer::Open);
    found.at_home = None;
    backend.set_finds(found);
    let run = page_of(cx, backend);
    assert!(run.said(cx, "접속 주소가 바뀌었습니다"));
    run.click(cx, "확인");
    assert!(run.said(cx, "밖에서 접속됩니다"));
    assert!(run.said(cx, "접속 주소가 바뀌었습니다"));
    assert_eq!(run.description(cx, "마인크래프트"), "25565, TCP, 열림");
}

#[gpui_kit::test]
fn an_address_found_anew_is_not_copied_as_checked(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.found_before(OAK, Answer::Open, Duration::from_secs(60));
    backend.change_kept(OAK, |kept| kept.moved = Some(SystemTime::now()));
    let run = page_of(cx, backend);
    assert!(run.said(cx, "접속 주소가 바뀌었습니다"));
    assert_ne!(run.copied(cx), Some(DEMO_OUTSIDE.to_string()));
    // Until it was checked.
    run.click(cx, "다시 확인");
    assert_eq!(run.copied(cx), Some(DEMO_OUTSIDE.to_string()));
}

// Minor 2
#[gpui_kit::test]
fn the_button_of_the_header_follows_an_address_at_home_that_changes(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.found_before(OAK, Answer::Open, Duration::from_secs(60));
    let run = page_of(cx, backend);
    assert_eq!(run.copied(cx), Some(DEMO_OUTSIDE.to_string()));
    run.backend.set_lan(OAK, Some([192, 168, 0, 77].into()));
    run.wait(cx, 10);
    assert_eq!(run.copied(cx).as_deref(), Some("192.168.0.12:25565"));
}

// A server for this PC only

#[gpui_kit::test]
fn a_no_of_a_server_for_this_pc_only_says_nothing_of_the_ports(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_wall(OAK, Wall::Open);
    backend.set_says(OAK, |says| says.only_here = true);
    backend.set_finds(backend.finds(OAK, Answer::Closed));
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert_eq!(
        run.description(cx, "마인크래프트"),
        "25565, TCP, 확인할 수 없음"
    );
    assert_eq!(run.backend.kept(OAK).fails, 0);
}

#[gpui_kit::test]
fn an_open_from_before_the_server_was_for_this_pc_only_is_not_claimed(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.found_before(OAK, Answer::Open, Duration::from_secs(60));
    backend.set_says(OAK, |says| {
        says.only_here = true;
        says.whitelist_on = Some(false);
    });
    let run = page_of(cx, backend);
    assert!(run.said(cx, "server-ip 때문에 이 PC에서만 접속됩니다"));
    assert!(!run.said(cx, "밖에서 접속됩니다"));
    assert!(!run.said(cx, ANYONE));
    assert_eq!(run.description(cx, "마인크래프트"), "25565, TCP");
}

#[gpui_kit::test]
fn a_pc_with_another_address_at_home_is_told_that_the_router_has_to_be_told(
    cx: &mut TestAppContext,
) {
    let backend = agreed();
    backend.set_says(OAK, |says| says.whitelist_on = Some(false));
    backend.found_before(OAK, Answer::Open, Duration::from_secs(60));
    backend.set_lan(OAK, Some([192, 168, 0, 77].into()));
    let run = page_of(cx, backend);
    assert!(run.said(cx, HOME_MOVED));
    // The router still leads to the address before, so nothing that was found
    // holds: not the headline, the port, or that anybody can come in.
    assert!(!run.said(cx, "밖에서 접속됩니다"));
    assert!(!run.said(cx, ANYONE));
    assert_eq!(run.description(cx, "마인크래프트"), "25565, TCP");
    assert_eq!(run.copied(cx).as_deref(), Some("192.168.0.12:25565"));
    // The address itself is still shown.
    assert!(run.said(cx, DEMO_OUTSIDE.to_string().as_str()));
}

// I2
#[gpui_kit::test]
fn a_domain_that_does_not_lead_here_is_not_blamed_on_the_router(cx: &mut TestAppContext) {
    for astray in [Astray::Elsewhere, Astray::Unfound] {
        let backend = agreed();
        backend.set_wall(OAK, Wall::Open);
        backend.change_kept(OAK, |kept| {
            kept.set_domain(Some(("mc.example.com".to_string(), None)))
        });
        let mut found = backend.finds(OAK, Answer::Closed);
        found.astray = Some(astray);
        backend.set_finds(found);
        let run = page_of(cx, backend);
        run.click(cx, "확인");
        assert!(run.said(cx, "밖에서 접속되지 않습니다"), "{astray:?}");
        assert!(run.said(cx, "Windows 방화벽"), "{astray:?}");
        assert!(!run.said(cx, ROUTER), "{astray:?}");
        assert_eq!(
            run.description(cx, "마인크래프트"),
            "25565, TCP, 확인할 수 없음"
        );
        assert_eq!(run.backend.kept(OAK).fails, 0, "{astray:?}");
        assert_eq!(run.copied(cx).as_deref(), Some("192.168.0.12:25565"));
    }
}

#[gpui_kit::test]
fn while_the_firewall_blocks_the_router_is_not_blamed(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_finds(backend.finds(OAK, Answer::Closed));
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, "막고 있습니다"));
    assert!(!run.said(cx, ROUTER));
    assert_eq!(
        run.description(cx, "마인크래프트"),
        "25565, TCP, 확인할 수 없음"
    );
    assert_eq!(run.backend.kept(OAK).fails, 0);

    // Allowed: that check was still of a firewall that blocked.
    run.click(cx, "허용하기");
    assert!(run.said(cx, "허용되어 있습니다"));
    assert!(!run.said(cx, ROUTER));
    assert_eq!(
        run.description(cx, "마인크래프트"),
        "25565, TCP, 확인할 수 없음"
    );

    run.click(cx, "다시 확인");
    assert!(run.said(cx, ROUTER));
    assert_eq!(run.description(cx, "마인크래프트"), "25565, TCP, 닫힘");
    assert_eq!(run.backend.kept(OAK).fails, 1);
}

#[gpui_kit::test]
fn an_answer_from_before_the_firewall_was_opened_does_not_blame_the_router(
    cx: &mut TestAppContext,
) {
    // What the automatic repeat then finds.
    for repeat in [Answer::Closed, Answer::Open] {
        let backend = agreed();
        backend.set_finds(backend.finds(OAK, Answer::Closed));
        let run = page_of(cx, backend);
        run.click(cx, "확인");
        run.click(cx, "허용하기");
        let mut old = run.backend.finds(OAK, Answer::Closed);
        old.checked.again_in = Some(Duration::from_secs(5));
        run.backend.set_finds(old);
        run.click(cx, "다시 확인");
        assert!(run.said(cx, "밖에서 접속되지 않습니다"));
        assert!(!run.said(cx, ROUTER), "{repeat:?}");
        assert_eq!(
            run.description(cx, "마인크래프트"),
            "25565, TCP, 확인할 수 없음"
        );
        assert_eq!(run.backend.kept(OAK).fails, 0);

        let found = run.backend.finds(OAK, repeat);
        run.backend.set_finds(found);
        run.wait(cx, 5);
        let open = repeat == Answer::Open;
        assert_eq!(run.said(cx, ROUTER), !open);
        assert_eq!(run.said(cx, "밖에서 접속됩니다"), open);
        let port = match open {
            true => "25565, TCP, 열림",
            false => "25565, TCP, 닫힘",
        };
        assert_eq!(run.description(cx, "마인크래프트"), port);
        assert_eq!(run.backend.kept(OAK).fails, u8::from(!open));
    }
}

#[gpui_kit::test]
fn a_firewall_that_blocks_after_a_check_takes_the_router_row_away(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_wall(OAK, Wall::Open);
    backend.set_finds(backend.finds(OAK, Answer::Closed));
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, ROUTER));
    run.backend.set_wall(OAK, Wall::Blocked { by_rule: false });
    run.wait(cx, 10);
    assert!(run.said(cx, "막고 있습니다"));
    assert!(!run.said(cx, ROUTER));
}

// Anyone can come in

const HOME_MOVED: &str = "이 PC의 주소가 바뀌었습니다. 공유기의 포트포워딩도 고쳐야 합니다";
const ROUTER: &str = "TCP 25565가 열려 있지 않은 것 같습니다";
const ANYONE: &str = "지금은 누구나 접속할 수 있습니다";
const PIRATES: &str = "정품이 아닌 계정도 누구나 접속할 수 있습니다";

#[gpui_kit::test]
fn without_a_whitelist_an_open_server_is_said_to_take_anyone_in(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_says(OAK, |says| says.whitelist_on = Some(false));
    let run = page_of(cx, backend);
    assert!(!run.said(cx, ANYONE));
    run.click(cx, "확인");
    assert!(run.said(cx, ANYONE));
    assert!(!run.said(cx, PIRATES));
    run.click(cx, "화이트리스트");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Users);
    // The tab of the whitelist, with its switch.
    assert!(run.said(cx, "화이트리스트 사용"));
}

#[gpui_kit::test]
fn the_tab_of_the_whitelist_is_chosen_for_the_server_it_was_pressed_of(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_says(OAK, |says| says.whitelist_on = Some(false));
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    run.backend.hold_people_reads();
    run.click(cx, "화이트리스트");
    // Another server is chosen before anything was read of this one.
    run.select(cx, "lab");
    run.backend.release_people_read(1);
    cx.run_until_parked();
    assert!(!run.said(cx, "화이트리스트 사용"));
}

#[gpui_kit::test]
fn without_the_check_of_accounts_it_is_said_that_anyone_is_taken_in(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_says(OAK, |says| {
        says.whitelist_on = Some(false);
        says.online_mode = false;
    });
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, PIRATES));
    assert!(!run.said(cx, ANYONE));
}

#[gpui_kit::test]
fn a_server_that_cannot_be_reached_takes_no_one_in(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_says(OAK, |says| says.whitelist_on = Some(false));
    backend.set_finds(backend.finds(OAK, Answer::Closed));
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(!run.said(cx, ANYONE));
}

#[gpui_kit::test]
fn where_the_settings_say_nothing_of_the_whitelist_the_game_decides(cx: &mut TestAppContext) {
    for (game, said) in [("26.4.1", false), ("1.21.11", true)] {
        let backend = agreed();
        backend.set_says(OAK, |says| says.whitelist_on = None);
        backend.set_game(OAK, game);
        let run = page_of(cx, backend);
        run.click(cx, "확인");
        assert_eq!(run.said(cx, ANYONE), said, "{game}");
    }
}

// The ports

#[gpui_kit::test]
fn a_port_of_the_user_is_added_and_taken_away_again(cx: &mut TestAppContext) {
    let run = new_page(cx);
    assert!(!run.has(cx, "마인크래프트 메뉴"));
    run.click(cx, "포트 추가");
    assert!(run.disabled(cx, "추가"));
    run.input(cx, "지도");
    run.press(cx, "tab");
    run.input(cx, "99999");
    assert!(run.disabled(cx, "추가"));
    for _ in 0..5 {
        run.press(cx, "backspace");
    }
    run.input(cx, "8123");
    assert!(!run.disabled(cx, "추가"));
    run.answer(cx, "추가");
    assert_eq!(run.description(cx, "지도"), "8123, TCP");
    let kept = run.backend.kept(OAK);
    assert_eq!((kept.extra.len(), kept.extra[0].proto), (1, Proto::Tcp));

    run.click(cx, "지도 메뉴");
    run.click(cx, "빼기");
    assert!(run.backend.kept(OAK).extra.is_empty());
    assert!(!run.has(cx, "지도"));
}

#[gpui_kit::test]
fn a_port_that_is_there_already_cannot_be_added(cx: &mut TestAppContext) {
    let run = new_page(cx);
    run.click(cx, "포트 추가");
    run.input(cx, "또 하나");
    run.press(cx, "tab");
    run.input(cx, "25565");
    assert!(run.disabled(cx, "추가"));
    assert!(run.said(cx, "이미 있는 포트입니다"));
    // Over the other protocol it is another port.
    run.click(cx, "UDP");
    assert!(!run.disabled(cx, "추가"));
}

#[gpui_kit::test]
fn a_port_that_cannot_be_says_why_below_its_field(cx: &mut TestAppContext) {
    const NUMBER: &str = "1~65535 사이 번호를 적으세요";
    const NAME: &str = "이름은 40자까지 적을 수 있습니다";
    let run = new_page(cx);
    run.click(cx, "포트 추가");
    // Nothing is said of what was not typed yet.
    assert!(!run.said(cx, NUMBER) && !run.said(cx, NAME));
    run.input(cx, &"가".repeat(41));
    assert!(run.said(cx, NAME));
    run.press(cx, "backspace");
    assert!(!run.said(cx, NAME));
    run.press(cx, "tab");
    for wrong in ["0", "70000", "abc"] {
        run.input(cx, wrong);
        assert!(run.said(cx, NUMBER), "{wrong}");
        for _ in 0..wrong.len() {
            run.press(cx, "backspace");
        }
        assert!(!run.said(cx, NUMBER), "{wrong}");
    }
}

#[gpui_kit::test]
fn the_ports_are_the_rows_of_a_list(cx: &mut TestAppContext) {
    let run = new_page(cx);
    let inside = run.step(cx, |window, _| {
        let row = window.find_by_label("마인크래프트");
        format!("{:?}", row.path()).contains("reach-port-list")
    });
    assert!(inside);
}

#[gpui_kit::test]
fn a_port_is_left_out_and_taken_in_and_a_web_map_is_asked_about_first(cx: &mut TestAppContext) {
    let run = new_page(cx);
    run.click(cx, "Simple Voice Chat 메뉴");
    assert!(!run.has(cx, "빼기"));
    run.click(cx, "열지 않기");
    assert_eq!(
        run.description(cx, "Simple Voice Chat"),
        "24454, UDP, 열지 않음"
    );

    run.click(cx, "BlueMap 메뉴");
    run.click(cx, "열기");
    assert!(run.said(cx, "웹 지도를 열까요?"));
    assert!(run.said(cx, "주소를 아는 사람은 누구나 볼 수 있습니다."));
    run.answer(cx, "취소");
    assert_eq!(run.description(cx, "BlueMap"), "8100, TCP, 열지 않음");
    run.click(cx, "BlueMap 메뉴");
    run.click(cx, "열기");
    run.answer(cx, "열기");
    assert_eq!(run.description(cx, "BlueMap"), "8100, TCP");
}

#[gpui_kit::test]
fn a_port_another_running_server_has_is_told_of(cx: &mut TestAppContext) {
    let backend = DemoBackend::reach_mockup();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_taken(OAK, vec![Some("모드 실험실".to_string()), None, None]);
    let run = page_of(cx, backend);
    assert_eq!(
        run.description(cx, "마인크래프트"),
        "25565, TCP, '모드 실험실'이 쓰는 중"
    );
}

#[gpui_kit::test]
fn a_geyser_that_can_be_asked_about_has_the_answer_of_bedrock(cx: &mut TestAppContext) {
    let backend = agreed();
    let port = |what, number, proto| Port {
        what,
        name: "Geyser".to_string(),
        number,
        proto,
        open: true,
    };
    let game = Port {
        what: What::Server,
        name: "마인크래프트".to_string(),
        number: 25565,
        proto: Proto::Tcp,
        open: true,
    };
    backend.set_ports(
        OAK,
        vec![game, port(What::Geyser, 19132, Proto::Udp)],
        Some(19132),
    );
    backend.set_wall(OAK, Wall::Open);
    let mut found = backend.finds(OAK, Answer::Open);
    found.checked.bedrock = Some(Answer::Closed);
    backend.set_finds(found);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert_eq!(run.description(cx, "Geyser"), "19132, UDP, 닫힘");
}

// What is in the way

#[gpui_kit::test]
fn the_server_row_says_what_of_its_settings_keeps_friends_out(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_says(OAK, |says| says.only_here = true);
    backend.set_finds(backend.finds(OAK, Answer::Closed));
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, "server-ip 때문에 이 PC에서만 접속됩니다"));
    // Nothing is known of the router then.
    assert!(!run.said(cx, "TCP 25565가 열려 있지 않은 것 같습니다"));
    run.click(cx, "설정 열기");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Settings);
}

#[gpui_kit::test]
fn a_server_that_does_not_tell_of_itself_cannot_be_checked_and_says_why(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_says(OAK, |says| says.answers = false);
    backend.set_finds(backend.finds(OAK, Answer::Unknown));
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, "확인하지 못했습니다"));
    assert!(run.said(
        cx,
        "서버 상태 응답이 꺼져 있어 접속이 되어도 확인할 수 없습니다"
    ));
    assert!(!run.said(cx, "TCP 25565가 열려 있지 않은 것 같습니다"));
}

fn blocked(by_rule: bool) -> (DemoBackend, Wall) {
    let backend = agreed();
    backend.set_finds(backend.finds(OAK, Answer::Closed));
    let wall = Wall::Blocked { by_rule };
    backend.set_wall(OAK, wall);
    (backend, wall)
}

#[gpui_kit::test]
fn a_new_version_waits_while_windows_asks_about_the_firewall(cx: &mut TestAppContext) {
    let (backend, _) = blocked(false);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    run.backend.hold_allows();
    run.click(cx, "허용하기");
    // Nothing else holds it: no server is on and no page with windows is in front.
    run.set_state(cx, RunState::Stopped);
    run.backend.set_jobs(Vec::new());
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Overview, cx))
    });
    cx.run_until_parked();
    let holds = |cx: &mut TestAppContext| cx.update(|cx| run.model.read(cx).holds_update(cx));
    assert_eq!(holds(cx), Some("하던 일이 끝나면 바꿉니다"));
    run.backend.release_allows();
    cx.run_until_parked();
    assert_eq!(holds(cx), None);
}

#[gpui_kit::test]
fn allowing_asks_windows_once_and_the_page_stays_usable_meanwhile(cx: &mut TestAppContext) {
    let (backend, _) = blocked(false);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    run.backend.hold_allows();
    run.click(cx, "허용하기");
    assert_eq!(run.allows(), [false]);
    assert!(run.said(cx, "허용하는 중"));
    assert!(run.disabled(cx, "허용하는 중"));
    run.click(cx, "허용하는 중");
    assert_eq!(run.allows(), [false]);
    // The rest of the page can be used.
    run.click(cx, "포트 추가");
    assert!(run.said(cx, "이름"));
    run.answer(cx, "취소");

    run.backend.release_allows();
    cx.run_until_parked();
    assert!(run.said(cx, "허용되어 있습니다"));
    assert!(!run.has(cx, "허용하기"));
}

#[gpui_kit::test]
fn a_rule_that_blocks_is_asked_about_and_is_only_switched_off(cx: &mut TestAppContext) {
    let (backend, _) = blocked(true);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    run.click(cx, "허용하기");
    assert!(run.said(cx, "막는 규칙을 끌까요?"));
    assert!(run.said(cx, "규칙은 지우지 않고 끕니다."));
    assert!(run.focused(cx, "취소"));
    run.answer(cx, "취소");
    assert!(run.allows().is_empty());
    run.click(cx, "허용하기");
    run.answer(cx, "끄고 허용하기");
    assert_eq!(run.allows(), [true]);
}

#[gpui_kit::test]
fn a_block_that_was_not_seen_is_asked_about_when_windows_tells_of_it(cx: &mut TestAppContext) {
    let (backend, _) = blocked(false);
    backend.set_wall(OAK, Wall::Unknown);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, "알 수 없습니다"));
    run.backend
        .fail_allow(Error::Firewall(NotAllowed::ThisJava));
    run.click(cx, "허용하기");
    assert!(run.said(cx, "막는 규칙을 끌까요?"));
    run.answer(cx, "끄고 허용하기");
    assert_eq!(run.allows(), [false, true]);
}

fn udp(number: u16) -> PortKey {
    PortKey {
        number,
        proto: Proto::Udp,
    }
}

fn tcp(number: u16) -> PortKey {
    PortKey {
        number,
        proto: Proto::Tcp,
    }
}

fn own_port(number: u16) -> OwnPort {
    OwnPort {
        name: "지도".to_string(),
        number,
        proto: Proto::Tcp,
    }
}

#[gpui_kit::test]
fn a_port_that_came_up_since_the_page_was_read_is_not_let_in(cx: &mut TestAppContext) {
    for by_rule in [false, true] {
        let (backend, _) = blocked(by_rule);
        let run = page_of(cx, backend);
        run.click(cx, "확인");
        if by_rule {
            run.click(cx, "허용하기");
        }
        run.backend.change_kept(OAK, |kept| {
            kept.add_port(own_port(8123));
        });
        assert!(!run.has(cx, "지도"));
        let press = |cx: &mut TestAppContext| match by_rule {
            true => run.answer(cx, "끄고 허용하기"),
            false => run.click(cx, "허용하기"),
        };
        press(cx);
        // Windows was not asked, and the page shows what there is now.
        assert!(run.allows().is_empty());
        assert!(run.has(cx, "지도"));
        assert!(run.said(cx, "막고 있습니다"));
        // It can be asked again, about just that.
        if by_rule {
            run.click(cx, "허용하기");
        }
        press(cx);
        assert_eq!(run.allows(), [by_rule]);
        assert!(run.said(cx, "허용되어 있습니다"));
    }
}

const LEFT_OPEN: &str = "Windows 방화벽에는 열려 있습니다";

fn closes(run: &Run) -> usize {
    run.count(|call| matches!(call, Call::Close(..)))
}

#[gpui_kit::test]
fn a_port_that_is_not_to_be_open_can_be_closed_in_windows_too(cx: &mut TestAppContext) {
    let backend = agreed();
    let voice = PortKey {
        number: 24454,
        proto: Proto::Udp,
    };
    backend.set_ours(OAK, vec![tcp(25565), voice]);
    let run = page_of(cx, backend);
    assert!(!run.has(cx, "Simple Voice Chat 닫기"));
    run.click(cx, "Simple Voice Chat 메뉴");
    run.click(cx, "열지 않기");
    let left = format!("24454, UDP, 열지 않음, {LEFT_OPEN}");
    assert_eq!(run.description(cx, "Simple Voice Chat"), left);

    // A no to Windows changes nothing.
    run.backend.fail_allow(Error::Cancelled);
    run.click(cx, "Simple Voice Chat 닫기");
    assert_eq!(closes(&run), 1);
    assert_eq!(run.description(cx, "Simple Voice Chat"), left);

    run.backend.hold_allows();
    run.click(cx, "Simple Voice Chat 닫기");
    assert!(run.disabled(cx, "Simple Voice Chat 닫기"));
    run.click(cx, "Simple Voice Chat 닫기");
    assert_eq!(closes(&run), 2);
    run.backend.release_allows();
    cx.run_until_parked();
    assert_eq!(
        run.description(cx, "Simple Voice Chat"),
        "24454, UDP, 열지 않음"
    );
    assert!(!run.has(cx, "Simple Voice Chat 닫기"));
}

#[gpui_kit::test]
fn a_port_taken_out_of_the_list_is_offered_to_be_closed_at_once(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.change_kept(OAK, |kept| {
        kept.add_port(own_port(8123));
    });
    backend.set_ours(OAK, vec![tcp(25565), tcp(8123)]);
    let run = page_of(cx, backend);
    assert!(!run.has(cx, "포트 8123"));
    run.click(cx, "지도 메뉴");
    run.click(cx, "빼기");
    assert!(!run.has(cx, "지도"));
    assert_eq!(run.description(cx, "포트 8123"), LEFT_OPEN);
    run.click(cx, "포트 8123 닫기");
    assert_eq!(closes(&run), 1);
    assert!(!run.has(cx, "포트 8123"));
}

#[gpui_kit::test]
fn two_lines_left_open_under_one_number_are_told_apart(cx: &mut TestAppContext) {
    let both = [tcp(8123), udp(8123)];
    let backend = agreed();
    backend.change_kept(OAK, |kept| {
        for port in both {
            kept.add_port(OwnPort {
                proto: port.proto,
                ..own_port(port.number)
            });
            kept.remove_port(port);
        }
    });
    backend.set_ours(OAK, vec![tcp(25565), both[0], both[1]]);
    let run = page_of(cx, backend);
    assert!(run.has(cx, "포트 8123 TCP 닫기"));
    assert!(run.has(cx, "포트 8123 UDP 닫기"));
}

/// Where what is called `name` is.
fn place(run: &Run, cx: &mut TestAppContext, name: &'static str) -> Bounds<Pixels> {
    run.step(cx, |window, _| window.find_by_label(name).bounds())
}

#[gpui_kit::test]
fn the_button_that_closes_stands_at_the_right_end_and_moves_no_number(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.change_kept(OAK, |kept| {
        kept.add_port(own_port(8123));
    });
    backend.set_ours(OAK, vec![tcp(25565), udp(24454), tcp(8123)]);
    let run = page_of(cx, backend);
    run.click(cx, "Simple Voice Chat 메뉴");
    run.click(cx, "열지 않기");
    run.click(cx, "지도 메뉴");
    run.click(cx, "빼기");
    let menu = place(&run, cx, "BlueMap 메뉴");
    // Where the other lines have their menu.
    assert_eq!(place(&run, cx, "포트 8123 닫기").right(), menu.right());
    let listed = place(&run, cx, "Simple Voice Chat 닫기");
    let menu_of_it = place(&run, cx, "Simple Voice Chat 메뉴");
    assert!(listed.right() <= menu_of_it.left());
    // Past the number and the kind, so that they keep their places.
    let state_begins = menu.left() - size::PORT_COLUMNS - size::PORT_STATE;
    assert!(listed.left() >= state_begins, "{listed:?}");
    assert!(place(&run, cx, "포트 8123 닫기").left() >= state_begins);
}

#[gpui_kit::test]
fn the_buttons_of_the_three_cards_end_at_one_edge(cx: &mut TestAppContext) {
    let run = page_of(cx, agreed());
    let ends = ["주소 메뉴", "포트 추가", "BlueMap 메뉴", "공유기 설정 열기"]
        .map(|name| place(&run, cx, name).right());
    assert_eq!(ends, [ends[0]; 4]);
}

#[gpui_kit::test]
fn a_port_that_is_listened_at_is_told_of_and_not_offered_to_be_closed(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_ours(OAK, vec![tcp(8100)]);
    backend.set_listens(OAK, vec![tcp(8100)]);
    let run = page_of(cx, backend);
    let left = format!("8100, TCP, 열지 않음, {LEFT_OPEN}");
    assert_eq!(run.description(cx, "BlueMap"), left);
    assert!(!run.has(cx, "BlueMap 닫기"));
    // Once it is let go.
    run.backend.set_listens(OAK, Vec::new());
    run.click(cx, "현황");
    run.click(cx, "연결");
    assert!(run.has(cx, "BlueMap 닫기"));
}

#[gpui_kit::test]
fn a_rule_that_cannot_be_taken_away_is_said(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_ours(OAK, vec![tcp(8100)]);
    let run = page_of(cx, backend);
    run.backend.fail_allow(Error::Firewall(NotAllowed::Managed));
    run.click(cx, "BlueMap 닫기");
    assert!(run.said(cx, "닫지 못했습니다"));
}

#[gpui_kit::test]
fn what_windows_refuses_is_said_and_a_no_to_windows_is_a_cancel(cx: &mut TestAppContext) {
    for (error, said) in [
        (
            Error::Firewall(NotAllowed::OtherRule),
            "Windows 방화벽의 다른 규칙이 이 포트를 막고 있습니다.",
        ),
        (
            Error::Firewall(NotAllowed::Managed),
            "이 PC의 방화벽은 회사나 학교에서 관리해 규칙을 바꿀 수 없습니다.",
        ),
        (Error::Cancelled, "허용을 취소했습니다"),
    ] {
        let (backend, _) = blocked(false);
        let run = page_of(cx, backend);
        run.click(cx, "확인");
        run.backend.fail_allow(error);
        run.click(cx, "허용하기");
        assert!(run.said(cx, said), "{said}");
        assert!(run.said(cx, "막고 있습니다"));
    }
}

#[gpui_kit::test]
fn without_a_java_the_firewall_is_not_offered(cx: &mut TestAppContext) {
    let (backend, _) = blocked(false);
    backend.set_java(OAK, false);
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, "Java를 찾을 수 없습니다"));
    assert!(!run.has(cx, "허용하기"));
}

// How to open a port

#[gpui_kit::test]
fn the_guide_lists_the_ports_to_open_and_opens_the_router(cx: &mut TestAppContext) {
    let run = new_page(cx);
    run.click_id(cx, "reach-guide");
    for text in [
        "공유기에서 포트 열기",
        "[공유기 설정 열기]를 눌러 로그인합니다.",
        "\"포트포워딩\" 메뉴를 찾습니다.",
        "아래 내용대로 추가합니다.",
        "저장한 뒤 여기서 [확인]을 누릅니다.",
        "마인크래프트, 25565, TCP, 192.168.0.10",
        "Simple Voice Chat, 24454, UDP, 192.168.0.10",
    ] {
        assert!(run.said(cx, text), "{text}");
    }
    assert!(!run.said(cx, "BlueMap, 8100, TCP, 192.168.0.10"));
    assert!(!run.said(cx, BEHIND));
    run.answer(cx, "공유기 설정 열기");
    assert_eq!(cx.opened_url().as_deref(), Some("http://192.168.0.1/"));
}

/// The port of the manager is the last of the list, where there is a link.
#[gpui_kit::test]
fn the_port_that_friends_come_to_is_shown_as_one_that_may_be_opened(cx: &mut TestAppContext) {
    let run = new_page(cx);
    assert!(!run.has(cx, "친구 연결"));

    let backend = DemoBackend::reach_mockup();
    backend.set_friends_port(OAK, Some(34567));
    let run = page_of(cx, backend);

    assert_eq!(run.description(cx, "친구 연결"), "34567, UDP, 선택");
    run.click_id(cx, "reach-guide");
    assert!(run.said(cx, "친구 연결 (선택), 34567, UDP, 192.168.0.10"));
}

#[gpui_kit::test]
fn the_last_step_of_the_guide_takes_the_name_the_button_has(cx: &mut TestAppContext) {
    let run = page_of(cx, agreed());
    run.click(cx, "확인");
    run.click_id(cx, "reach-guide");
    assert!(run.said(cx, "저장한 뒤 여기서 [다시 확인]을 누릅니다."));
}

const BEHIND: &str = "공유기의 인터넷 주소(WAN)가 위 주소와 다르면 통신사나 다른 공유기가 하나 \
                      더 있는 것입니다. 이때는 포트를 열어도 접속되지 않습니다.";

#[gpui_kit::test]
fn after_more_than_two_failed_checks_the_guide_says_what_else_it_can_be(cx: &mut TestAppContext) {
    for (fails, told) in [(2, false), (3, true)] {
        let backend = DemoBackend::reach_mockup();
        backend.change_kept(OAK, |kept| kept.fails = fails);
        let run = page_of(cx, backend);
        run.click_id(cx, "reach-guide");
        assert_eq!(run.said(cx, BEHIND), told, "{fails}");
        run.answer(cx, "닫기");
    }
}

#[gpui_kit::test]
fn the_router_is_opened_from_the_foot_of_the_page_too(cx: &mut TestAppContext) {
    let run = new_page(cx);
    run.click(cx, "공유기 설정 열기");
    assert_eq!(cx.opened_url().as_deref(), Some("http://192.168.0.1/"));
}

// The keyboard

#[gpui_kit::test]
fn the_check_can_be_pressed_with_the_keyboard(cx: &mut TestAppContext) {
    let run = new_page(cx);
    for _ in 0..80 {
        run.press(cx, "tab");
        if run.focused(cx, "확인") {
            break;
        }
    }
    assert!(run.focused(cx, "확인"));
    run.press(cx, "enter");
    assert!(run.said(cx, "밖에서 접속되는지 확인할까요?"));
}

#[gpui_kit::test]
fn a_change_on_the_page_keeps_the_key_of_a_port_of_its_row(cx: &mut TestAppContext) {
    let run = new_page(cx);
    run.click(cx, "Simple Voice Chat 메뉴");
    run.click(cx, "열지 않기");
    let asked = run.backend.calls();
    assert!(asked.iter().any(|call| matches!(
        call,
        Call::ChangeConnection(_, mcsm_manager::ConnectionChange::OpenPort(key, false))
            if *key == PortKey { number: 24454, proto: Proto::Udp }
    )));
}

// The ports another has, asked about before a start by hand

fn held(number: u16, proto: Proto, by: Holder) -> Held {
    Held { number, proto, by }
}

/// Another server, a program and one of which Windows tells no name.
fn taken_ports() -> Vec<Held> {
    let program = |name: Option<&str>| Holder::Program(name.map(str::to_string));
    vec![
        held(25565, Proto::Udp, Holder::Server("야생 서버".to_string())),
        held(8100, Proto::Tcp, program(Some("map.exe"))),
        held(19132, Proto::Udp, program(None)),
    ]
}

/// The server of the mockup off, with ports of it that others have.
fn off_with_taken_ports() -> DemoBackend {
    let backend = agreed();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_held(OAK, taken_ports());
    backend
}

fn starts(run: &Run) -> usize {
    run.count(|call| matches!(call, Call::Start(..)))
}

fn looks_at_ports(run: &Run) -> usize {
    run.count(|call| matches!(call, Call::PortsHeld(_)))
}

const ASKS: &str = "포트가 겹치는데 '참나무 마을'을 켤까요?";

#[gpui_kit::test]
fn a_port_that_another_has_is_asked_about_before_a_start_by_hand(cx: &mut TestAppContext) {
    let run = launch(cx, off_with_taken_ports());
    run.click(cx, "켜기");
    for text in [
        ASKS,
        "25565(UDP) 포트를 '야생 서버'가 쓰고 있습니다.",
        "8100(TCP) 포트를 'map.exe'가 쓰고 있습니다.",
        "19132(UDP) 포트를 다른 프로그램이 쓰고 있습니다.",
    ] {
        assert!(run.said(cx, text), "{text}");
    }
    assert_eq!(starts(&run), 0);
    run.answer(cx, "그래도 켜기");
    assert!(!run.said(cx, ASKS));
    let calls = run.backend.calls();
    assert!(
        calls.contains(&Call::Start(OAK.to_string(), false)),
        "{calls:?}"
    );
    assert_eq!(looks_at_ports(&run), 1, "not asked about once more");
}

#[gpui_kit::test]
fn cancel_starts_nothing_and_the_next_press_asks_again(cx: &mut TestAppContext) {
    let run = launch(cx, off_with_taken_ports());
    run.click(cx, "켜기");
    run.answer(cx, "취소");
    assert!(!run.said(cx, ASKS));
    assert_eq!(starts(&run), 0);
    run.click(cx, "켜기");
    assert!(run.said(cx, ASKS));
    assert_eq!(looks_at_ports(&run), 2);
}

#[gpui_kit::test]
fn a_start_with_nothing_taken_asks_nothing(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_state(OAK, RunState::Stopped);
    let run = launch(cx, backend);
    run.click(cx, "켜기");
    assert!(!run.said(cx, ASKS));
    assert_eq!((looks_at_ports(&run), starts(&run)), (1, 1));
}

#[gpui_kit::test]
fn two_presses_ask_once(cx: &mut TestAppContext) {
    let backend = off_with_taken_ports();
    backend.hold_held();
    let run = launch(cx, backend);
    run.click(cx, "켜기");
    cx.update(|cx| run.model.update(cx, |model, cx| model.press_start(OAK, cx)));
    cx.run_until_parked();
    assert_eq!((looks_at_ports(&run), starts(&run)), (1, 0));
    run.backend.release_held();
    cx.run_until_parked();
    assert!(run.said(cx, ASKS));
    run.answer(cx, "그래도 켜기");
    assert_eq!(starts(&run), 1);
    assert!(!run.said(cx, ASKS), "one window, not two");
}

#[gpui_kit::test]
fn a_look_that_ends_after_the_server_came_on_asks_nothing(cx: &mut TestAppContext) {
    let backend = off_with_taken_ports();
    backend.hold_held();
    let run = launch(cx, backend);
    run.click(cx, "켜기");
    // A schedule was faster.
    let since = SystemTime::now();
    run.set_state(cx, RunState::Running { since });
    run.backend.release_held();
    cx.run_until_parked();
    assert!(!run.said(cx, ASKS));
    assert_eq!(starts(&run), 0);
}

#[gpui_kit::test]
fn a_restart_asks_nothing(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_held(OAK, taken_ports());
    let run = launch(cx, backend);
    cx.update(|cx| run.model.update(cx, |model, cx| model.restart(OAK, cx)));
    cx.run_until_parked();
    assert_eq!(looks_at_ports(&run), 0);
    assert!(!run.said(cx, ASKS));
}

#[gpui_kit::test]
fn the_button_of_the_home_page_asks_too(cx: &mut TestAppContext) {
    let run = launch(cx, off_with_taken_ports());
    cx.update(|cx| run.model.update(cx, |model, cx| model.open(Page::Home, cx)));
    cx.run_until_parked();
    run.click(cx, "참나무 마을 켜기");
    assert!(run.said(cx, ASKS));
    assert_eq!(starts(&run), 0);
}

#[gpui_kit::test]
fn the_entry_of_the_server_menu_asks_too(cx: &mut TestAppContext) {
    let run = launch(cx, off_with_taken_ports());
    run.step(cx, |window, cx| window.right_click("server-oak", cx));
    run.click_id(cx, "menu-start");
    assert!(run.said(cx, ASKS));
    assert_eq!(starts(&run), 0);
}

impl Run {
    /// Whether a window of a question is there or waiting.
    fn asks_anything(&self, cx: &mut TestAppContext) -> bool {
        cx.read(|cx| self.model.read(cx).question().is_some())
    }

    /// The close button of the window.
    fn close_window(&self, cx: &mut TestAppContext) {
        let window = self.open(cx);
        cx.update_window(window, |_, window, cx| {
            self.model
                .update(cx, |model, cx| model.close_requested(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }
}

/// The server of the mockup off, with the look at its ports not yet over.
fn off_and_looking() -> DemoBackend {
    let backend = agreed();
    backend.set_state(OAK, RunState::Stopped);
    backend.hold_held();
    // A download would keep the app on its own.
    backend.set_jobs(Vec::new());
    backend
}

#[gpui_kit::test]
fn closing_the_window_during_the_look_does_not_end_the_app(cx: &mut TestAppContext) {
    let run = launch(cx, off_and_looking());
    run.click(cx, "켜기");
    run.close_window(cx);
    assert_eq!(run.desktop.quits.get(), 0);
    assert!(cx.read(|cx| run.model.read(cx).window()).is_none());
    run.backend.release_held();
    cx.run_until_parked();
    assert_eq!(starts(&run), 1);
    assert_eq!(run.desktop.quits.get(), 0);
}

#[gpui_kit::test]
fn a_stop_during_the_look_calls_the_start_off(cx: &mut TestAppContext) {
    let run = launch(cx, off_and_looking());
    run.click(cx, "켜기");
    run.click(cx, "끄기");
    assert!(run.has(cx, "켜기"));
    run.backend.release_held();
    cx.run_until_parked();
    assert_eq!(starts(&run), 0);
}

#[gpui_kit::test]
fn a_press_after_a_stop_during_the_look_starts_the_server_once(cx: &mut TestAppContext) {
    let run = launch(cx, off_and_looking());
    run.click(cx, "켜기");
    run.click(cx, "끄기");
    run.click(cx, "켜기");
    run.backend.release_held();
    cx.run_until_parked();
    assert_eq!(starts(&run), 1);
}

#[gpui_kit::test]
fn all_the_same_starts_nothing_once_the_server_came_on(cx: &mut TestAppContext) {
    let run = launch(cx, off_with_taken_ports());
    run.click(cx, "켜기");
    // A schedule was faster than the answer.
    let since = SystemTime::now();
    run.set_state(cx, RunState::Running { since });
    run.answer(cx, "그래도 켜기");
    assert!(!run.said(cx, ASKS));
    assert_eq!(starts(&run), 0);
}

// What a start found of the address

const NEW_ADDRESS: &str = "203.0.113.9:25570";
const MOVED_TITLE: &str = "'참나무 마을'의 접속 주소가 바뀌었습니다";
const HOME_TITLE: &str = "이 PC의 주소가 바뀌었습니다";
const HOME_WHAT: &str = "공유기의 포트포워딩도 고쳐야 합니다";

const MOVED_FOR_SEVERAL: &str = "접속 주소가 바뀌었습니다";
const NEW_HOME: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 9);

/// News of the address of `NEW_HOME` that was told for no server yet.
fn moved_news(astray: Option<Astray>) -> News {
    moved_to(NEW_HOME, NEW_ADDRESS, astray, false)
}

/// News of `NEW_HOME` as the start of a second server finds it.
fn moved_again(address: &str) -> News {
    moved_to(NEW_HOME, address, None, true)
}

fn moved_to(home: Ipv4Addr, address: &str, astray: Option<Astray>, again: bool) -> News {
    News::Moved {
        home,
        address: address.to_string(),
        astray,
        again,
    }
}

impl Run {
    fn tell_address(&self, cx: &mut TestAppContext, server: &str, news: News) {
        self.backend.tell_address(server, news);
        cx.run_until_parked();
    }

    fn clipboard(&self, cx: &mut TestAppContext) -> Option<String> {
        cx.read_from_clipboard().and_then(|item| item.text())
    }
}

#[gpui_kit::test]
fn a_new_address_is_told_in_a_window_that_copies_it(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()));
    run.tell_address(cx, OAK, moved_news(None));
    for text in [MOVED_TITLE, NEW_ADDRESS] {
        assert!(run.said(cx, text), "{text}");
    }
    assert!(!run.said(cx, "도메인이 다른 주소를 가리킵니다"));
    run.answer(cx, "복사");
    assert_eq!(run.clipboard(cx).as_deref(), Some(NEW_ADDRESS));
    assert!(!run.said(cx, MOVED_TITLE));
    // In a window that was open, nothing is said beside the icon.
    assert_eq!(*run.desktop.told.borrow(), []);
}

#[gpui_kit::test]
fn closing_the_window_of_a_new_address_copies_nothing(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".to_string()));
    run.tell_address(cx, OAK, moved_news(None));
    run.answer(cx, "닫기");
    assert!(!run.said(cx, MOVED_TITLE));
    assert_eq!(run.clipboard(cx).as_deref(), Some("before"));
}

#[gpui_kit::test]
fn a_domain_that_does_not_lead_to_the_new_address_is_said_so(cx: &mut TestAppContext) {
    for (astray, said) in [
        (Astray::Elsewhere, "도메인이 다른 주소를 가리킵니다"),
        (Astray::Unfound, "도메인의 주소를 찾지 못했습니다"),
    ] {
        let run = launch(cx, agreed());
        run.tell_address(cx, OAK, moved_news(Some(astray)));
        assert!(run.said(cx, said), "{said}");
        assert!(run.said(cx, NEW_ADDRESS));
    }
}

#[gpui_kit::test]
fn a_newer_address_takes_the_place_of_one_that_was_not_answered(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    run.tell_address(cx, OAK, moved_news(None));
    let newer = Ipv4Addr::new(203, 0, 113, 10);
    let newer = moved_to(newer, "203.0.113.10", None, false);
    run.tell_address(cx, OAK, newer);
    assert!(run.said(cx, "203.0.113.10"));
    assert!(!run.said(cx, NEW_ADDRESS));
    run.answer(cx, "닫기");
    assert!(!run.said(cx, MOVED_TITLE), "the old one does not come back");
}

#[gpui_kit::test]
fn one_change_of_the_address_is_one_window_that_names_no_server(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    run.tell_address(cx, OAK, moved_news(None));
    run.tell_address(cx, "lab", moved_again("203.0.113.9"));
    for text in [MOVED_FOR_SEVERAL, NEW_ADDRESS, "203.0.113.9"] {
        assert!(run.said(cx, text), "{text}");
    }
    assert!(!run.said(cx, MOVED_TITLE));
    // Which of the two would be copied cannot be told.
    assert!(!run.has(cx, "복사"));
    run.answer(cx, "닫기");
    assert!(!run.said(cx, MOVED_FOR_SEVERAL), "one window, not two");
}

#[gpui_kit::test]
fn one_address_for_several_servers_can_be_copied(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    run.tell_address(cx, OAK, moved_news(None));
    run.tell_address(cx, "lab", moved_again(NEW_ADDRESS));
    assert!(run.said(cx, MOVED_FOR_SEVERAL));
    run.answer(cx, "복사");
    assert_eq!(run.clipboard(cx).as_deref(), Some(NEW_ADDRESS));
}

#[gpui_kit::test]
fn a_domain_of_another_server_is_said_in_the_window_that_is_open(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    run.tell_address(cx, OAK, moved_news(None));
    run.tell_address(cx, "lab", moved_news(Some(Astray::Elsewhere)));
    for text in [MOVED_FOR_SEVERAL, "도메인이 다른 주소를 가리킵니다"] {
        assert!(run.said(cx, text), "{text}");
    }
    run.answer(cx, "닫기");
    assert!(!run.said(cx, MOVED_FOR_SEVERAL));
}

#[gpui_kit::test]
fn a_change_that_was_told_is_no_window_again(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    run.tell_address(cx, OAK, moved_news(None));
    run.answer(cx, "닫기");
    run.tell_address(cx, "lab", moved_again("203.0.113.9"));
    assert!(!run.asks_anything(cx));
}

#[gpui_kit::test]
fn one_change_is_said_once_beside_the_icon_for_all_servers(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    run.close_window(cx);
    run.desktop.told.borrow_mut().clear();
    run.tell_address(cx, OAK, moved_news(None));
    run.tell_address(cx, "lab", moved_again("203.0.113.9"));
    assert_eq!(*run.desktop.told.borrow(), [Notification::AddressMoved]);
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert!(run.said(cx, MOVED_FOR_SEVERAL));
    run.answer(cx, "닫기");
    assert!(!run.asks_anything(cx));
}

#[gpui_kit::test]
fn another_address_of_this_pc_is_told_once_though_two_servers_find_it(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    run.tell_address(cx, OAK, News::Home);
    run.tell_address(cx, "lab", News::Home);
    for text in [HOME_TITLE, HOME_WHAT] {
        assert!(run.said(cx, text), "{text}");
    }
    assert!(!run.has(cx, "복사"));
    run.answer(cx, "닫기");
    assert!(!run.said(cx, HOME_TITLE));
}

#[gpui_kit::test]
fn with_the_window_closed_the_news_waits_beside_the_icon(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    let window = run.open(cx);
    cx.update_window(window, |_, window, cx| {
        run.model
            .update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| run.model.read(cx).window()).is_none());
    run.desktop.told.borrow_mut().clear();

    run.tell_address(cx, OAK, moved_news(None));
    run.tell_address(cx, OAK, News::Home);
    // Neither holds an address: Windows keeps them after the app.
    assert_eq!(
        *run.desktop.told.borrow(),
        [Notification::AddressMoved, Notification::HomeMoved]
    );
    assert!(
        cx.read(|cx| run.model.read(cx).window()).is_none(),
        "not opened"
    );
    cx.update(|cx| run.model.update(cx, |model, cx| model.show_window(cx)));
    cx.run_until_parked();
    assert!(run.said(cx, NEW_ADDRESS));
    run.answer(cx, "닫기");
    assert!(run.said(cx, HOME_WHAT));
}

#[gpui_kit::test]
fn the_page_and_the_header_show_a_new_address_at_once(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.found_before(OAK, Answer::Open, Duration::from_secs(60));
    let run = page_of(cx, backend);
    assert_eq!(run.copied(cx), Some(DEMO_OUTSIDE.to_string()));
    let reads = run.backend.connection_reads();
    let new = std::net::Ipv4Addr::new(203, 0, 113, 9);
    run.backend.change_kept(OAK, |kept| {
        kept.outside = Some(new);
        kept.moved = Some(SystemTime::now());
    });
    run.tell_address(cx, OAK, moved_news(None));
    assert!(
        run.backend.connection_reads() > reads,
        "read without the wait"
    );
    run.answer(cx, "닫기");
    assert!(run.said(cx, "접속 주소가 바뀌었습니다"));
    assert!(run.said(cx, "203.0.113.9"));
    // Nothing was asked about it from outside: the header goes back to the
    // address at home.
    assert_eq!(run.copied(cx).as_deref(), Some("192.168.0.12:25565"));
    assert_eq!(run.checks(), 0);
}

// The switch of the settings

const LOOK: &str = "켤 때 접속 주소 확인";

#[gpui_kit::test]
fn the_look_at_a_start_is_on_until_its_switch_is_turned_off(cx: &mut TestAppContext) {
    let run = launch(cx, agreed());
    cx.update(|cx| {
        run.model.update(cx, |model, cx| {
            model.open(Page::AppSettings, cx);
            model.show_part(Part::Server, cx);
        })
    });
    cx.run_until_parked();
    let on = |run: &Run, cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            window.find_by_label(LOOK).checked() == Some(true)
        })
    };
    assert!(on(&run, cx));
    run.click(cx, LOOK);
    assert!(!on(&run, cx));
    assert!(!run.backend.settings_now().look_at_address);
    // Opening the page of the connection asks nobody.
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Connection, cx))
    });
    cx.run_until_parked();
    run.wait(cx, 30);
    assert_eq!(run.checks(), 0);
}

// The mends of the design

#[gpui_kit::test]
fn one_button_is_blue_and_that_is_the_one_that_starts_a_server_that_is_off(
    cx: &mut TestAppContext,
) {
    let run = page_of(cx, agreed());
    run.click(cx, "확인");
    let blue = |run: &Run, cx: &mut TestAppContext, names: [&'static str; 3]| {
        run.step(cx, |window, _| {
            names.map(|name| common::is_blue(window, name))
        })
    };
    assert_eq!(
        blue(&run, cx, ["끄기", "복사", "다시 확인"]),
        [false, true, false]
    );
    run.set_state(cx, RunState::Stopped);
    assert_eq!(
        blue(&run, cx, ["켜기", "복사", "다시 확인"]),
        [true, false, false]
    );
}

#[gpui_kit::test]
fn a_long_table_of_ports_scrolls_and_the_steps_and_buttons_stay(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.change_kept(OAK, |kept| {
        for number in 8200..8216 {
            kept.add_port(own_port(number));
        }
    });
    let run = page_of(cx, backend);
    // Also with the words about a second router below the steps.
    for (width, height, fails) in [(940., 600., 0), (1100., 720., 0), (940., 600., 3)] {
        run.backend.change_kept(OAK, |kept| kept.fails = fails);
        run.click(cx, "현황");
        run.click(cx, "연결");
        gpui_kit::VisualTestContext::from_window(run.open(cx), cx)
            .simulate_resize(gpui_kit::size(px(width), px(height)));
        cx.run_until_parked();
        // The foot of the page, with the way to the guide, is below the ports.
        run.step(cx, |window, cx| {
            let down = gpui_kit::point(px(0.), px(-2000.));
            window.scroll("reach-cards", gpui_kit::ScrollDelta::Pixels(down), cx);
        });
        run.click_id(cx, "reach-guide");
        let (table, last_step, close, first_row, last_row) = run.step(cx, |window, _| {
            (
                window.find("reach-guide-table").bounds(),
                window
                    .find_by_label("저장한 뒤 여기서 [확인]을 누릅니다.")
                    .bounds(),
                window.find("dialog-cancel").bounds(),
                window.find(("reach-guide-row", 0usize)).bounds(),
                window.find(("reach-guide-row", 17usize)).bounds(),
            )
        });
        // The window keeps clear of the title bar, however many lines the words
        // about a second router take.
        let head = run.step(cx, |window, _| window.find("dialog-title").bounds());
        let top = head.top() - mcsm_ui::tokens::size::DIALOG_PAD;
        assert!(top >= mcsm_ui::tokens::size::TITLE_BAR, "{height}: {top:?}");
        assert!(close.bottom() <= px(height), "{height}: {close:?}");
        assert!(
            last_step.bottom() <= close.top(),
            "{height}: {last_step:?} {close:?}"
        );
        assert!(table.bottom() <= last_step.top(), "{height}: {table:?}");
        // Some rows are seen, and the rest is reached by scrolling.
        assert!(table.size.height >= px(72.), "{height}: {table:?}");
        assert!(first_row.top() >= table.top());
        assert!(last_row.top() > table.bottom(), "{height}: {last_row:?}");
        // By the keyboard the table is a stop, and its keys move it.
        for _ in 0..20 {
            run.press(cx, "tab");
            let at = run.step(cx, |window, _| window.find("reach-guide-table").focused());
            if at == Some(true) {
                break;
            }
        }
        run.press(cx, "end");
        let (table, last_row) = run.step(cx, |window, _| {
            (
                window.find("reach-guide-table").bounds(),
                window.find(("reach-guide-row", 17usize)).bounds(),
            )
        });
        assert!(last_row.bottom() <= table.bottom() + px(1.), "{height}");
        run.answer(cx, "닫기");
    }
}

#[gpui_kit::test]
fn the_guide_shows_the_name_of_voice_chat_whole_and_wraps_a_longer_one(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.change_kept(OAK, |kept| {
        kept.add_port(OwnPort {
            name: "마을 지도를 밖에서 보는 데에 쓰는 포트".to_string(),
            ..own_port(8200)
        });
    });
    let run = page_of(cx, backend);
    run.step(cx, |window, cx| {
        let down = gpui_kit::point(px(0.), px(-2000.));
        window.scroll("reach-cards", gpui_kit::ScrollDelta::Pixels(down), cx);
    });
    run.click_id(cx, "reach-guide");
    run.step(cx, |window, _| {
        // "Simple Voice Chat" is 98px wide in the font of the app; the text
        // system of tests measures otherwise.
        let cell = window.find(("reach-guide-name", 1usize)).bounds();
        assert!(cell.size.width >= px(100.), "{cell:?}");
        // A longer name takes more lines, and is read whole.
        let short = window.find(("reach-guide-row", 0usize)).bounds();
        let long = window.find(("reach-guide-row", 2usize)).bounds();
        assert!(long.size.height > short.size.height, "{long:?} {short:?}");
        assert_eq!(long.size.width, short.size.width);
    });
}

// What is seen, what moves and what is waited for

/// The mockup with so many ports of the user that they do not fit a small window.
fn many_ports() -> DemoBackend {
    let backend = agreed();
    backend.change_kept(OAK, |kept| {
        for number in 0..14 {
            kept.add_port(OwnPort {
                name: format!("포트{number:02}"),
                ..own_port(8200 + number)
            });
        }
    });
    backend
}

/// The button of this name is wholly in the part of the page that is seen.
fn in_sight(run: &Run, cx: &mut TestAppContext, name: &str) -> bool {
    run.step(cx, |window, _| {
        let view = window.find("reach-cards").bounds();
        let at = window.find_by_label(name).bounds();
        at.top() >= view.top() && at.bottom() <= view.bottom()
    })
}

#[gpui_kit::test]
fn the_keyboard_brings_the_port_it_is_on_into_sight(cx: &mut TestAppContext) {
    let run = page_of(cx, many_ports());
    let window = run.open(cx);
    gpui_kit::VisualTestContext::from_window(window, cx)
        .simulate_resize(gpui_kit::size(px(940.), px(600.)));
    cx.run_until_parked();
    let menus: Vec<String> = (0..14).map(|n| format!("포트{n:02} 메뉴")).collect();
    let mut names: Vec<&str> = menus.iter().map(String::as_str).collect();
    names.push("포트 추가");
    let mut reached = 0;
    for key in ["tab", "shift-tab"] {
        for _ in 0..40 {
            run.press(cx, key);
            let at = names.iter().find(|name| run.focused(cx, name)).copied();
            if let Some(at) = at {
                reached += 1;
                assert!(in_sight(&run, cx, at), "{key}: {at}");
            }
        }
    }
    assert!(reached > 20, "{reached}");

    // It is the keyboard that moves the page: scrolled away by the wheel, it
    // stays where it was put.
    for _ in 0..40 {
        run.press(cx, "tab");
        if run.focused(cx, "포트13 메뉴") {
            break;
        }
    }
    assert!(in_sight(&run, cx, "포트13 메뉴"));
    run.step(cx, |window, cx| {
        let up = gpui_kit::point(px(0.), px(4000.));
        window.scroll("reach-cards", gpui_kit::ScrollDelta::Pixels(up), cx);
    });
    run.wait(cx, 10);
    assert!(!in_sight(&run, cx, "포트13 메뉴"));
}

/// Lets `ms` of the movements go by.
fn passes(run: &Run, cx: &mut TestAppContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
    run.step(cx, |window, _| window.refresh());
}

/// Where the card of the ports begins.
fn ports_top(run: &Run, cx: &mut TestAppContext) -> Pixels {
    run.step(cx, |window, _| {
        window.find_by_label("포트 추가").bounds().top()
    })
}

#[gpui_kit::test]
fn what_may_be_in_the_way_closes_and_does_not_jump(cx: &mut TestAppContext) {
    let backend = agreed();
    backend.set_wall(OAK, Wall::Open);
    backend.set_finds(backend.finds(OAK, Answer::Closed));
    let run = page_of(cx, backend);
    run.click(cx, "확인");
    assert!(run.said(cx, ROUTER));
    let closed = ports_top(&run, cx);
    cx.update(|cx| cx.set_reduce_motion(false));

    // The firewall blocks by now: the line of the router goes.
    run.backend.set_wall(OAK, Wall::Blocked { by_rule: false });
    run.wait(cx, 10);
    passes(&run, cx, 40);
    assert!(run.said(cx, ROUTER), "it is seen going");
    let between = ports_top(&run, cx);
    passes(&run, cx, 300);
    assert!(!run.said(cx, ROUTER));
    let without = ports_top(&run, cx);
    assert!(without < closed, "{without:?} {closed:?}");
    assert!(between > without && between < closed, "{between:?}");

    // Reachable now: all of what may be in the way goes.
    run.backend.set_finds(run.backend.finds(OAK, Answer::Open));
    run.click(cx, "다시 확인");
    passes(&run, cx, 40);
    assert!(run.said(cx, "Windows 방화벽"), "it is seen going");
    let between = ports_top(&run, cx);
    passes(&run, cx, 300);
    assert!(!run.said(cx, "Windows 방화벽"));
    let after = ports_top(&run, cx);
    assert!(
        between > after && between < without,
        "{between:?} {after:?}"
    );
}

#[gpui_kit::test]
fn a_ring_is_there_until_the_connection_is_read(cx: &mut TestAppContext) {
    let backend = DemoBackend::reach_mockup();
    backend.hold_reads();
    let run = page_of(cx, backend);
    assert!(run.has(cx, "연결을 확인하는 중"));
    run.backend.release_reads();
    cx.run_until_parked();
    assert!(!run.has(cx, "연결을 확인하는 중"));
    assert!(run.has(cx, "포트 추가"));
}

/// One server can take long to be read. Another that is chosen meanwhile is read after it.
#[gpui_kit::test]
fn one_connection_is_read_at_a_time_also_of_another_server(cx: &mut TestAppContext) {
    let run = page_of(
        cx,
        DemoBackend::reach_mockup().with_server("birch", "자작나무"),
    );
    let reads = |run: &Run| run.backend.connection_reads();
    run.backend.hold_reads();
    let before = reads(&run);
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(reads(&run), before + 1);
    for id in ["birch", OAK, "birch"] {
        run.model.update(cx, |model, cx| model.select(id, cx));
        cx.run_until_parked();
        run.model
            .update(cx, |model, cx| model.open(Page::Connection, cx));
        cx.run_until_parked();
    }
    assert_eq!(reads(&run), before + 1, "two at a time");
    run.backend.release_reads();
    cx.run_until_parked();
    assert_eq!(reads(&run), before + 2, "it is read once the other is over");
    assert!(!run.has(cx, "연결을 확인하는 중"));

    // One that hangs holds up the page of another server for a second, and a third waits.
    run.backend.hold_reads();
    let before = reads(&run);
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(reads(&run), before + 1);
    for (id, more) in [(OAK, 2), ("birch", 2)] {
        run.model.update(cx, |model, cx| model.select(id, cx));
        cx.run_until_parked();
        run.model
            .update(cx, |model, cx| model.open(Page::Connection, cx));
        cx.run_until_parked();
        let so_far = reads(&run);
        cx.executor().advance_clock(Duration::from_millis(900));
        cx.run_until_parked();
        assert_eq!(reads(&run), so_far, "it is waited for");
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        assert_eq!(reads(&run), before + more);
    }
    run.backend.release_reads();
    cx.run_until_parked();
    assert_eq!(reads(&run), before + 3);
    assert!(!run.has(cx, "연결을 확인하는 중"));
}

/// What waits for the reading that is under way does not begin once nobody sees it.
#[gpui_kit::test]
fn nothing_is_read_for_a_minimized_window_also_not_what_waited(cx: &mut TestAppContext) {
    let run = page_of(cx, DemoBackend::reach_mockup());
    let window = cx.read(|cx| run.model.read(cx).window()).unwrap();
    let reads = |run: &Run| run.backend.connection_reads();
    run.backend.hold_reads();
    let before = reads(&run);
    // The look that is taken every so often begins one, and the next waits for it.
    for _ in 0..3 {
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
    }
    assert_eq!(reads(&run), before + 1);
    cx.simulate_window_visibility_change(window, gpui_kit::WindowVisibility::Hidden);
    cx.run_until_parked();
    run.backend.release_reads();
    cx.run_until_parked();
    assert_eq!(reads(&run), before + 1, "read for a window nobody sees");

    cx.simulate_window_visibility_change(window, gpui_kit::WindowVisibility::Visible);
    cx.run_until_parked();
    assert_eq!(reads(&run), before + 2);
}
