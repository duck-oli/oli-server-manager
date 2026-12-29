//! The window of the launcher over the demo, which touches no disk, no network and
//! no server.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_launcher::{
    Error,
    app::{Launcher, open_window},
    backend::{Added, Backend, Manager, Reach},
    demo::Demo,
    one::{Answer as Said, Taken},
};
use mcsm_link::{Invite, Secret, Who};
use tokio::sync::watch;

/// How a link that is added is answered.
#[derive(Clone, Copy)]
enum Answer {
    Added,
    Full,
    Unsaved,
    Closing,
}

/// A demo that remembers what it was asked, and can be made to refuse.
struct Asked {
    demo: Demo,
    /// Shown in place of the demo's managers.
    told: Option<watch::Sender<Vec<Manager>>>,
    added: Mutex<Vec<Invite>>,
    answer: Answer,
}

impl Asked {
    fn new(variant: &str, answer: Answer) -> Arc<Asked> {
        Arc::new(Asked {
            demo: Demo::new(variant),
            told: None,
            added: Mutex::default(),
            answer,
        })
    }

    fn telling(managers: Vec<Manager>) -> Arc<Asked> {
        Arc::new(Asked {
            demo: Demo::new("empty"),
            told: Some(watch::Sender::new(managers)),
            added: Mutex::default(),
            answer: Answer::Added,
        })
    }

    fn added(&self) -> Vec<Invite> {
        self.added.lock().unwrap().clone()
    }
}

#[async_trait]
impl Backend for Asked {
    fn managers(&self) -> watch::Receiver<Vec<Manager>> {
        match &self.told {
            Some(told) => told.subscribe(),
            None => self.demo.managers(),
        }
    }

    fn list_set_aside(&self) -> bool {
        self.demo.list_set_aside()
    }

    async fn add(&self, invite: Invite) -> mcsm_launcher::Result<Added> {
        self.added.lock().unwrap().push(invite.clone());
        match self.answer {
            Answer::Added => self.demo.add(invite).await,
            Answer::Full => Err(Error::TooMany),
            Answer::Unsaved => Err(Error::NotWritten),
            Answer::Closing => Err(Error::Closed),
        }
    }

    async fn remove(&self, host: [u8; 32]) -> mcsm_launcher::Result<()> {
        self.demo.remove(host).await
    }

    async fn again(&self, _: [u8; 32]) {}

    fn tell_me(&self, _: Option<mcsm_launcher::account::Player>) {}

    async fn close(&self) {}
}

fn invite(number: u8) -> Invite {
    Invite {
        host: [number; 32],
        secret: Secret::new([number; 32]),
    }
}

struct Run {
    backend: Arc<Asked>,
    launcher: Entity<Launcher>,
}

fn launch(cx: &mut TestAppContext, variant: &str) -> Run {
    launch_on(cx, Asked::new(variant, Answer::Added))
}

fn launch_on(cx: &mut TestAppContext, backend: Arc<Asked>) -> Run {
    cx.update(mcsm_ui::init);
    // Nothing moves, so that a frame shows the end of every change.
    cx.update(|cx| cx.set_reduce_motion(true));
    let shown = backend.clone();
    let launcher = cx.update(|cx| {
        let launcher = cx.new(|cx| Launcher::new(shown, cx));
        open_window(&launcher, cx);
        launcher
    });
    cx.run_until_parked();
    let run = Run { backend, launcher };
    let window = run.window(cx);
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    run
}

impl Run {
    fn window(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.read(|cx| self.launcher.read(cx).window())
            .expect("the window is open")
    }

    /// Runs `f` on a freshly drawn frame, then lets deferred work finish.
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

    fn click_id(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |window, cx| window.click(id, cx));
    }

    fn input(&self, cx: &mut TestAppContext, text: &str) {
        self.step(cx, |window, cx| window.input(text, cx));
    }

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.step(cx, |window, cx| window.press(key, cx));
    }

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    /// Every accessible name on the screen.
    fn names(&self, cx: &mut TestAppContext) -> Vec<String> {
        let window = self.window(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            let tree = serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let mut names = Vec::new();
            collect(&tree, &mut names);
            names
        })
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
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

#[gpui_kit::test]
fn the_rail_has_home_the_servers_and_the_buttons(cx: &mut TestAppContext) {
    let run = launch(cx, "");
    let names = run.names(cx);
    for name in [
        "홈",
        "모드 실험실, 켜짐",
        "참나무 마을, 꺼짐",
        "링크로 추가",
        "다운로드",
        "설정",
    ] {
        assert!(names.iter().any(|one| one == name), "{name}: {names:?}");
    }
    assert!(run.shows(cx, "서버"));
    assert!(!run.shows(cx, "아직 서버가 없습니다"));
}

#[gpui_kit::test]
fn a_server_whose_manager_is_away_is_shown_as_off(cx: &mut TestAppContext) {
    let run = launch(cx, "away");
    assert!(run.shows(cx, "모드 실험실, 꺼짐"));
}

#[gpui_kit::test]
fn without_a_manager_home_says_so_and_offers_the_link(cx: &mut TestAppContext) {
    let run = launch(cx, "empty");
    assert!(run.shows(cx, "아직 서버가 없습니다"));
    run.click_id(cx, "home-add");
    assert!(run.shows(cx, "초대 링크"));
}

#[gpui_kit::test]
fn a_link_that_is_put_in_adds_its_manager(cx: &mut TestAppContext) {
    let run = launch(cx, "empty");
    run.click_id(cx, "add-server");
    assert!(run.disabled(cx, "추가"));
    run.input(cx, &invite(3).link());
    assert!(!run.disabled(cx, "추가"));
    run.click(cx, "추가");
    assert_eq!(run.backend.added(), [invite(3)]);
    assert!(!run.shows(cx, "초대 링크"), "the window has not closed");
    assert!(run.shows(cx, "연결하는 중입니다"));
}

#[gpui_kit::test]
fn enter_gives_the_link_too(cx: &mut TestAppContext) {
    let run = launch(cx, "empty");
    run.click_id(cx, "add-server");
    run.input(cx, &invite(4).link());
    run.press(cx, "enter");
    assert_eq!(run.backend.added(), [invite(4)]);
}

#[gpui_kit::test]
fn what_is_no_link_is_said_and_nothing_is_added(cx: &mut TestAppContext) {
    let run = launch(cx, "empty");
    run.click_id(cx, "add-server");
    run.input(cx, "hello");
    run.click(cx, "추가");
    assert!(run.shows(cx, "초대 링크가 아닙니다"));
    assert!(run.backend.added().is_empty());
    // What was wrong is not said of what is typed anew.
    run.input(cx, "x");
    assert!(!run.shows(cx, "초대 링크가 아닙니다"));
}

/// Home comes first in the rail, then [+].
#[gpui_kit::test]
fn the_keyboard_alone_opens_the_window_for_a_link(cx: &mut TestAppContext) {
    let run = launch(cx, "empty");
    run.press(cx, "tab");
    run.press(cx, "tab");
    run.press(cx, "enter");
    assert!(run.shows(cx, "초대 링크"));
    run.input(cx, &invite(6).link());
    run.press(cx, "enter");
    assert_eq!(run.backend.added(), [invite(6)]);
}

#[gpui_kit::test]
fn the_window_can_be_left_without_adding(cx: &mut TestAppContext) {
    let run = launch(cx, "");
    run.click_id(cx, "add-server");
    run.press(cx, "escape");
    assert!(!run.shows(cx, "초대 링크"));
    assert!(run.backend.added().is_empty());
}

#[gpui_kit::test]
fn a_link_that_comes_from_outside_is_added(cx: &mut TestAppContext) {
    let run = launch(cx, "empty");
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.add(invite(5), cx));
    });
    cx.run_until_parked();
    assert_eq!(run.backend.added(), [invite(5)]);
    assert!(run.shows(cx, "연결하는 중입니다"));
}

#[gpui_kit::test]
fn a_link_that_cannot_be_added_is_told(cx: &mut TestAppContext) {
    let run = launch_on(cx, Asked::new("empty", Answer::Full));
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.add(invite(5), cx));
    });
    cx.run_until_parked();
    assert!(run.shows(cx, "서버를 더 추가할 수 없습니다"));
}

#[gpui_kit::test]
fn what_the_managers_tell_anew_is_shown(cx: &mut TestAppContext) {
    let run = launch(cx, "");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(run.backend.demo.remove([1; 32])).unwrap();
    cx.run_until_parked();
    assert!(run.shows(cx, "아직 서버가 없습니다"));
    assert!(!run.shows(cx, "모드 실험실"));
}

#[gpui_kit::test]
fn a_list_that_was_put_aside_is_told(cx: &mut TestAppContext) {
    let run = launch(cx, "set-aside");
    assert!(run.shows(cx, "따로 두었습니다"));
    assert!(run.shows(cx, "아직 서버가 없습니다"));
}

/// Managers of which no server is known.
fn bare(reaches: &[Reach]) -> Vec<Manager> {
    let manager = |(at, reach): (usize, &Reach)| Manager {
        host: [at as u8; 32],
        reach: *reach,
        servers: Vec::new(),
        unsaved: false,
    };
    reaches.iter().enumerate().map(manager).collect()
}

const EMPTY: &str = "아직 서버가 없습니다";
const CONNECTING: &str = "연결하는 중입니다";
const AWAY: &str = "서버 주인의 구동기가 꺼져 있거나 인터넷이 안 됩니다";
const REFUSED: &str = "이 링크는 더 쓸 수 없습니다. 새 링크를 받으세요";

/// What home says of managers that are so, and nothing else of the kind.
fn home_says(cx: &mut TestAppContext, reaches: &[Reach], said: &str) -> Run {
    let run = launch_on(cx, Asked::telling(bare(reaches)));
    for text in [EMPTY, CONNECTING, AWAY, REFUSED] {
        assert_eq!(run.shows(cx, text), text == said, "{reaches:?}: {text}");
    }
    run
}

#[gpui_kit::test]
fn a_manager_that_has_not_answered_yet_is_said_to_be_connecting(cx: &mut TestAppContext) {
    home_says(cx, &[Reach::Connecting], CONNECTING);
}

#[gpui_kit::test]
fn a_manager_that_is_not_reached_is_said_to_be_off_or_without_internet(cx: &mut TestAppContext) {
    home_says(cx, &[Reach::Away], AWAY);
}

#[gpui_kit::test]
fn a_manager_whose_list_is_empty_leaves_home_with_the_button(cx: &mut TestAppContext) {
    let run = home_says(cx, &[Reach::There { relayed: false }], EMPTY);
    run.click_id(cx, "home-add");
    assert!(run.shows(cx, "초대 링크"));
}

#[gpui_kit::test]
fn a_link_that_is_no_longer_good_is_said_with_the_button_for_a_new_one(cx: &mut TestAppContext) {
    let run = home_says(cx, &[Reach::Refused], REFUSED);
    run.click_id(cx, "home-add");
    assert!(run.shows(cx, "초대 링크"));
}

#[gpui_kit::test]
fn what_is_to_be_updated_first_is_named(cx: &mut TestAppContext) {
    let run = home_says(cx, &[Reach::Outdated(Who::Launcher)], "");
    assert!(run.shows(cx, "런처를 업데이트해 주세요"));
}

#[gpui_kit::test]
fn one_that_is_still_looked_for_is_waited_for(cx: &mut TestAppContext) {
    home_says(cx, &[Reach::Away, Reach::Connecting], CONNECTING);
}

#[gpui_kit::test]
fn home_follows_what_comes_of_a_manager(cx: &mut TestAppContext) {
    let run = home_says(cx, &[Reach::Connecting], CONNECTING);
    let told = run.backend.told.as_ref().unwrap();
    told.send_replace(bare(&[Reach::Away]));
    cx.run_until_parked();
    assert!(run.shows(cx, AWAY) && !run.shows(cx, CONNECTING));
}

#[gpui_kit::test]
fn a_link_of_a_second_start_is_answered_once_it_is_added(cx: &mut TestAppContext) {
    let run = launch(cx, "empty");
    let (taken, mut answered) = Taken::pair();
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.take(invite(5), taken, cx));
    });
    cx.run_until_parked();
    assert_eq!(run.backend.added(), [invite(5)]);
    assert_eq!(answered.try_recv(), Ok(Said::Added));
}

/// The second start then ends: the user reads why in this window.
#[gpui_kit::test]
fn a_link_of_a_second_start_that_cannot_be_added_is_refused_and_told(cx: &mut TestAppContext) {
    for (answer, said) in [
        (Answer::Full, "서버를 더 추가할 수 없습니다"),
        (Answer::Unsaved, "저장하지 못했습니다"),
    ] {
        let run = launch_on(cx, Asked::new("empty", answer));
        let (taken, mut answered) = Taken::pair();
        cx.update(|cx| {
            run.launcher
                .update(cx, |launcher, cx| launcher.take(invite(5), taken, cx));
        });
        cx.run_until_parked();
        assert_eq!(answered.try_recv(), Ok(Said::Refused), "{said}");
        assert!(run.shows(cx, said), "{said}");
    }
}

#[gpui_kit::test]
fn what_of_a_manager_could_not_be_saved_is_said_as_long_as_it_is_so(cx: &mut TestAppContext) {
    let mut unsaved = bare(&[Reach::There { relayed: false }]);
    unsaved[0].unsaved = true;
    let run = launch_on(cx, Asked::telling(unsaved));
    assert!(run.shows(cx, "저장하지 못했습니다"));
    let told = run.backend.told.as_ref().unwrap();
    told.send_replace(bare(&[Reach::There { relayed: false }]));
    cx.run_until_parked();
    assert!(!run.shows(cx, "저장하지 못했습니다"));
}

/// The second start then tries again, as the first.
#[gpui_kit::test]
fn a_link_that_comes_while_closing_is_not_answered(cx: &mut TestAppContext) {
    let run = launch_on(cx, Asked::new("empty", Answer::Closing));
    let (taken, mut answered) = Taken::pair();
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.take(invite(5), taken, cx));
    });
    cx.run_until_parked();
    assert!(answered.try_recv().is_err());
}
