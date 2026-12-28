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
    backend::{Backend, Manager},
    demo::Demo,
};
use mcsm_link::{Invite, Secret};
use tokio::sync::watch;

/// A demo that remembers what it was asked, and can be made to refuse.
struct Asked {
    demo: Demo,
    added: Mutex<Vec<Invite>>,
    refuse: bool,
}

impl Asked {
    fn new(variant: &str, refuse: bool) -> Arc<Asked> {
        Arc::new(Asked {
            demo: Demo::new(variant),
            added: Mutex::default(),
            refuse,
        })
    }

    fn added(&self) -> Vec<Invite> {
        self.added.lock().unwrap().clone()
    }
}

#[async_trait]
impl Backend for Asked {
    fn managers(&self) -> watch::Receiver<Vec<Manager>> {
        self.demo.managers()
    }

    fn list_set_aside(&self) -> bool {
        self.demo.list_set_aside()
    }

    async fn add(&self, invite: Invite) -> mcsm_launcher::Result<()> {
        self.added.lock().unwrap().push(invite.clone());
        if self.refuse {
            return Err(Error::TooMany);
        }
        self.demo.add(invite).await
    }

    async fn remove(&self, host: [u8; 32]) -> mcsm_launcher::Result<()> {
        self.demo.remove(host).await
    }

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
    launch_on(cx, Asked::new(variant, false))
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
    assert!(!run.shows(cx, "아직 서버가 없습니다"));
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
    assert!(!run.shows(cx, "아직 서버가 없습니다"));
}

#[gpui_kit::test]
fn a_link_that_cannot_be_added_is_told(cx: &mut TestAppContext) {
    let run = launch_on(cx, Asked::new("empty", true));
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
