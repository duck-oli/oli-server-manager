//! The window of the launcher over the demo, which touches no disk, no network, no account
//! and no server.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ClipboardItem, Entity, ExternalPaths, FileDropEvent,
    InputEvent as _, KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext,
    Window,
    test::{ClickOptions, ElementSnapshot, TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    content::modrinth::{Found, Page as Results, Query, What},
    layout::LayoutChange,
    web_files::WebFile,
};
use mcsm_launcher::{
    Error,
    app::{Desktop, Launcher, Page, open_window},
    backend::Reach,
    demo::Demo,
    desk::{self, Desk, Moved},
    line::{Act, Big},
    one::{Answer as Said, Taken},
    own::At,
    shown::{Consent, Doing, Files, Goto, Id, Shown, Step},
    tray::TrayEvent,
};
use mcsm_link::{Invite, Place, Secret, State};
use mcsm_ui::{
    find::{Finds, Fut},
    tokens::color,
    web::Downloads,
};
use tokio::sync::{oneshot::error::TryRecvError, watch};

#[path = "app/alike.rs"]
mod alike;
#[path = "app/folders.rs"]
mod folders;
#[path = "app/looks.rs"]
mod looks;
#[path = "app/menu.rs"]
mod menu;
#[path = "app/motion.rs"]
mod motion;

/// How a link that is added is answered.
#[derive(Clone, Copy)]
enum Answer {
    Added,
    Full,
    Unsaved,
    Closing,
}

/// A demo that remembers what it was asked, and can be made to refuse a link.
struct Asked {
    demo: Demo,
    added: Mutex<Vec<Invite>>,
    asked: Mutex<Vec<String>>,
    searched: Mutex<Vec<Query>>,
    /// What was put in is not taken back.
    stays: Mutex<bool>,
    answer: Answer,
    /// What comes of another folder.
    moved: Moved,
    /// The record of the last game is still being read.
    reads: watch::Sender<bool>,
    /// The last game left no record.
    silent: Mutex<bool>,
    /// Something has begun that is not shown yet.
    busy: Mutex<bool>,
    /// The folder of a game is there and cannot be read.
    unread: Mutex<bool>,
    /// Whether the disk answers.
    disk: watch::Sender<bool>,
    /// No manager is in the list any more, which is not shown yet.
    forgot: Mutex<bool>,
    /// It is still being looked up whether a manager is there.
    looks_up: watch::Sender<bool>,
}

impl Asked {
    fn note(&self, what: impl Into<String>) {
        self.asked.lock().unwrap().push(what.into());
    }
}

impl Finds for Asked {
    fn search(&self, query: Query) -> Fut<mcsm_core::Result<Results>> {
        self.searched.lock().unwrap().push(query.clone());
        self.demo.search(query)
    }

    fn picture(&self, url: String) -> Fut<mcsm_core::Result<Vec<u8>>> {
        self.demo.picture(url)
    }
}

impl Downloads for Asked {
    fn watch(&self) -> watch::Receiver<Vec<WebFile>> {
        self.demo.watch()
    }

    fn gone(&self, files: Vec<PathBuf>) -> Fut<Vec<PathBuf>> {
        self.demo.gone(files)
    }
}

#[async_trait]
impl Desk for Asked {
    fn shown(&self) -> watch::Receiver<Shown> {
        self.demo.shown()
    }

    fn look(&self, id: &Id) {
        self.note(format!("look {}", id.server));
    }

    fn leave(&self, closed: bool) {
        self.note(format!("leave {closed}"));
    }

    fn press(&self, id: &Id, big: Big, agreed: Option<&Consent>) {
        self.note(format!("press {} {}", id.server, big.word()));
        self.demo.press(id, big, agreed);
    }

    fn act(&self, id: &Id, act: &Act) {
        self.note(format!("act {} {act:?}", id.server));
        self.demo.act(id, act);
    }

    fn act_on_account(&self, act: &Act) {
        self.note(format!("account {act:?}"));
        self.demo.act_on_account(act);
    }

    fn reach_again(&self, host: [u8; 32]) {
        self.note(format!("reach again {}", host[0]));
        self.demo.reach_again(host);
    }

    fn cancel(&self) {
        self.note("cancel");
        self.demo.cancel();
    }

    fn put_in(&self, id: &Id, file: Option<PathBuf>) {
        let file = file.unwrap_or_default().display().to_string();
        self.note(format!("put in {} {file}", id.server));
        self.demo.put_in(id, None);
    }

    fn turn(&self, id: &Id, place: Place, name: &str, on: bool) {
        self.note(format!("turn {} {name} {on}", id.server));
        self.demo.turn(id, place, name, on);
    }

    fn turn_mine(&self, id: &Id, at: &At, on: bool) {
        self.note(format!("turn mine {} {on}", at.name()));
        self.demo.turn_mine(id, at, on);
    }

    fn turn_all(&self, id: &Id, place: Place, on: bool) {
        self.note(format!("turn all {place:?} {on}"));
        self.demo.turn_all(id, place, on);
    }

    async fn put_mine(
        &self,
        id: &Id,
        place: Place,
        files: Vec<PathBuf>,
    ) -> (Vec<PathBuf>, Option<u64>) {
        let names = files.iter().filter_map(|file| file.file_name()?.to_str());
        let names = names.collect::<Vec<_>>().join(", ");
        self.note(format!("put mine {} {place:?} {names}", id.server));
        self.demo.put_mine(id, place, files).await
    }

    fn put_found(&self, id: &Id, place: Place, hit: &Found) {
        self.note(format!("put found {} {place:?} {}", id.server, hit.title));
        self.demo.put_found(id, place, hit);
    }

    fn take_out_mine(&self, id: &Id, at: &At) {
        self.note(format!("take out mine {}", at.name()));
        self.demo.take_out_mine(id, at);
    }

    async fn take_back(&self, number: u64) -> bool {
        self.note("take back");
        !*self.stays.lock().unwrap() && self.demo.take_back(number).await
    }

    fn set_memory(&self, id: &Id, mb: Option<u32>) {
        self.note(format!("memory {} {mb:?}", id.server));
        self.demo.set_memory(id, mb);
    }

    fn set_jvm(&self, id: &Id, options: Option<String>) {
        self.note(format!("jvm {} {options:?}", id.server));
        self.demo.set_jvm(id, options);
    }

    async fn set_folder(&self, id: &Id, folder: PathBuf) -> Moved {
        self.note(format!("folder {} {}", id.server, folder.display()));
        self.moved
    }

    fn open_folder(&self, id: &Id, folder: &Path) {
        self.note(format!("open folder {} {}", id.server, folder.display()));
    }

    fn look_for_folder(&self, id: &Id) {
        self.note(format!("look for {}", id.server));
    }

    async fn see_folder(&self, id: &Id) -> desk::Seen {
        let _ = self.disk.subscribe().wait_for(|answers| *answers).await;
        let mut seen = self.demo.see_folder(id).await;
        if *self.unread.lock().unwrap() {
            seen.there = desk::OnDisk::Unread;
        }
        seen
    }

    fn open_place(&self) {
        self.note("open place");
    }

    fn take_out(&self, id: &Id, bin: Option<desk::Seen>) -> bool {
        if *self.busy.lock().unwrap() {
            return false;
        }
        let folder = bin.as_ref().and_then(|seen| seen.folder.file_name());
        let folder = folder.map_or("alone".into(), |name| name.to_string_lossy());
        self.note(format!("take out {} {folder}", id.server));
        self.demo.take_out(id, bin)
    }

    fn put_back(&self, id: &Id) {
        self.note(format!("put back {}", id.server));
        self.demo.put_back(id);
    }

    async fn add_known(&self, invite: Invite) -> mcsm_launcher::Result<bool> {
        let mut looks_up = self.looks_up.subscribe();
        let _ = looks_up.wait_for(|looks_up| !looks_up).await;
        let is_there = !*self.forgot.lock().unwrap() && self.demo.add_known(invite.clone()).await?;
        if is_there {
            self.add(invite).await?;
        }
        Ok(is_there)
    }

    fn change_order(&self, change: LayoutChange) {
        self.note(match &change {
            LayoutChange::Move { .. } => "order",
            LayoutChange::NewGroup { .. } => "new folder",
            LayoutChange::Rename { .. } => "name of a folder",
            LayoutChange::Open { .. } => "open or close a folder",
            LayoutChange::Ungroup { .. } => "delete a folder",
        });
        self.demo.change_order(change);
    }

    async fn add(&self, invite: Invite) -> mcsm_launcher::Result<()> {
        self.added.lock().unwrap().push(invite.clone());
        match self.answer {
            Answer::Added => self.demo.add(invite).await,
            Answer::Full => Err(Error::TooMany),
            Answer::Unsaved => Err(Error::NotWritten),
            Answer::Closing => Err(Error::Closed),
        }
    }

    async fn log(&self, id: &Id) -> String {
        self.note("log");
        let mut reads = self.reads.subscribe();
        let _ = reads.wait_for(|reads| !reads).await;
        let silent = *self.silent.lock().unwrap();
        match silent {
            true => String::new(),
            false => self.demo.log(id).await,
        }
    }

    async fn log_to_send(&self, id: &Id) -> String {
        match self.log(id).await {
            log if log.is_empty() => log,
            log => format!("to send\n{log}"),
        }
    }

    fn sign_in(&self) {
        self.note("sign in");
        self.demo.sign_in();
    }

    fn stop_sign_in(&self) {
        self.note("stop sign in");
        self.demo.stop_sign_in();
    }

    fn sign_out(&self) {
        self.note("sign out");
        self.demo.sign_out();
    }

    fn look_for_update(&self) {
        self.note("look for update");
    }

    fn update(&self) {
        self.note("update");
        self.demo.update();
    }

    fn stop_update(&self) {
        self.note("stop update");
        self.demo.stop_update();
    }

    fn saw_fetched(&self) {
        self.demo.saw_fetched();
    }

    fn told_tray(&self) {
        self.demo.told_tray();
    }
}

/// A notification area that may take an icon.
#[derive(Default)]
struct Corner {
    takes: std::cell::Cell<bool>,
    there: RefCell<bool>,
    /// How often the window was made small.
    small: std::cell::Cell<u32>,
    notices: RefCell<Vec<String>>,
}

impl Desktop for Corner {
    fn stay(&self) -> bool {
        *self.there.borrow_mut() = self.takes.get();
        self.takes.get()
    }

    fn leave(&self) {
        *self.there.borrow_mut() = false;
    }

    fn notify(&self, text: &str) {
        self.notices.borrow_mut().push(text.into());
    }

    fn make_small(&self, _: &Window) -> bool {
        self.small.set(self.small.get() + 1);
        true
    }
}

fn invite(number: u8) -> Invite {
    Invite {
        host: [number; 32],
        secret: Secret::new([number; 32]),
    }
}

fn id(server: &str) -> Id {
    Id {
        host: [1; 32],
        server: server.into(),
    }
}

struct Run {
    desk: Arc<Asked>,
    corner: Rc<Corner>,
    launcher: Entity<Launcher>,
}

fn launch(cx: &mut TestAppContext, variant: &str) -> Run {
    launch_with(cx, variant, Answer::Added, Moved::Done)
}

fn launch_with(cx: &mut TestAppContext, variant: &str, answer: Answer, moved: Moved) -> Run {
    cx.update(mcsm_ui::init);
    // Nothing moves, so that a frame shows the end of every change.
    cx.update(|cx| cx.set_reduce_motion(true));
    let desk = Arc::new(Asked {
        demo: Demo::new(variant),
        added: Mutex::default(),
        asked: Mutex::default(),
        unread: Mutex::default(),
        disk: watch::channel(true).0,
        searched: Mutex::default(),
        stays: Mutex::default(),
        answer,
        moved,
        reads: watch::Sender::default(),
        silent: Mutex::default(),
        busy: Mutex::default(),
        forgot: Mutex::default(),
        looks_up: watch::Sender::default(),
    });
    let corner = Rc::new(Corner {
        takes: true.into(),
        ..Corner::default()
    });
    let (shown, desktop) = (desk.clone(), corner.clone());
    let launcher = cx.update(|cx| {
        let launcher = cx.new(|cx| Launcher::new(shown.clone(), desktop, cx));
        open_window(&launcher, cx);
        launcher.update(cx, |launcher, cx| shown.demo.stage(launcher, cx));
        launcher
    });
    cx.run_until_parked();
    let run = Run {
        desk,
        corner,
        launcher,
    };
    run.activate(cx);
    // What was there from the start is not guarded any more.
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    run
}

impl Run {
    fn activate(&self, cx: &mut TestAppContext) {
        let window = self.window(cx);
        cx.update_window(window, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
    }

    fn window(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        self.has_window(cx).expect("the window is open")
    }

    fn has_window(&self, cx: &mut TestAppContext) -> Option<AnyWindowHandle> {
        cx.read(|cx| self.launcher.read(cx).window())
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.launcher.read(cx).page().clone())
    }

    fn quits(&self, cx: &mut TestAppContext) -> bool {
        cx.read(|cx| self.launcher.read(cx).quits())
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
        if let Some(window) = self.has_window(cx) {
            let _ = cx.update_window(window, |_, window, cx| window.render_frame(cx));
        }
        result
    }

    fn find(&self, cx: &mut TestAppContext, name: &str) -> ElementSnapshot {
        self.step(cx, |window, _| find(window, name))
    }

    fn click(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let id = find(window, name).path().last().unwrap().clone();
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
        self.find(cx, name).disabled() == Some(true)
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

    /// The name of what has the focus.
    fn has_focus(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.find(cx, name).focused() == Some(true)
    }

    /// What was asked of the desk since the last time, without the looks.
    fn asked(&self) -> Vec<String> {
        let mut asked = std::mem::take(&mut *self.desk.asked.lock().unwrap());
        asked.retain(|one| !one.starts_with("look ") && !one.starts_with("leave "));
        asked
    }

    /// Which pages the desk was told are seen, since the last time.
    fn looked(&self) -> Vec<String> {
        let mut asked = std::mem::take(&mut *self.desk.asked.lock().unwrap());
        asked.retain(|one| one.starts_with("look ") || one.starts_with("leave "));
        asked
    }

    fn added(&self) -> Vec<Invite> {
        self.desk.added.lock().unwrap().clone()
    }

    /// Something comes from outside.
    fn change(&self, cx: &mut TestAppContext, change: impl FnOnce(&mut Shown)) {
        self.desk.demo.change(change);
        cx.run_until_parked();
    }

    fn close(&self, cx: &mut TestAppContext) {
        let window = self.window(cx);
        cx.update_window(window, |_, window, cx| {
            self.launcher
                .update(cx, |launcher, cx| launcher.close_requested(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn resize(&self, cx: &mut TestAppContext, width: f32, height: f32) {
        let window = self.window(cx);
        let to = gpui_kit::size(gpui_kit::px(width), gpui_kit::px(height));
        VisualTestContext::from_window(window, cx).simulate_resize(to);
        cx.run_until_parked();
    }

    fn wait(&self, cx: &mut TestAppContext, millis: u64) {
        cx.executor().advance_clock(Duration::from_millis(millis));
        cx.run_until_parked();
    }
}

fn find(window: &Window, name: &str) -> ElementSnapshot {
    let found = window.try_find_by_label(name);
    found.unwrap_or_else(|| panic!("nothing is called {name}"))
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

// The rail and home

#[gpui_kit::test]
fn the_rail_has_home_the_servers_and_the_buttons(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    let names = run.names(cx);
    for name in [
        "홈",
        "모드 실험실, 켜짐",
        "참나무 마을, 꺼짐",
        "링크로 추가",
        "다운로드",
        "런처 설정",
        "2개, 켜짐 1",
    ] {
        assert!(names.iter().any(|one| one == name), "{name}: {names:?}");
    }
}

#[gpui_kit::test]
fn a_server_is_said_to_be_off_only_while_its_manager_is_there(cx: &mut TestAppContext) {
    let run = launch(cx, "away");
    assert!(run.shows(cx, "모드 실험실, 연결 안 됨"));
    assert!(!run.shows(cx, "꺼짐"));
    let run = launch(cx, "connecting");
    assert!(run.shows(cx, "모드 실험실, 연결하는 중"));
}

#[gpui_kit::test]
fn the_launcher_starts_at_home(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    run.looked();
    assert!(run.desk.shown().borrow().last.is_some());
    let desk = run.desk.clone();
    let launcher = cx.update(|cx| {
        let launcher = cx.new(|cx| Launcher::new(desk, Rc::new(Corner::default()), cx));
        open_window(&launcher, cx);
        launcher
    });
    let first = Run { launcher, ..run };
    cx.run_until_parked();
    assert_eq!(first.page(cx), Page::Home);
    assert_eq!(first.looked(), Vec::<String>::new(), "no page of a server");
    assert!(first.shows(cx, "참나무 마을 열기"));
}

/// As the icon does, or a second start.
fn come_back(run: &Run, cx: &mut TestAppContext) {
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.come_back(cx));
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_window_that_was_closed_opens_again_at_home(cx: &mut TestAppContext) {
    for page in [Page::Server(id("lab")), Page::Settings] {
        let run = launch(cx, "play");
        open(&run, cx, page.clone());
        run.close(cx);
        assert!(run.has_window(cx).is_none());
        run.looked();
        come_back(&run, cx);
        assert!(run.has_window(cx).is_some());
        assert_eq!(run.page(cx), Page::Home, "{page:?}");
        assert_eq!(run.looked(), Vec::<String>::new(), "{page:?}");
        // One that is there is only brought to the front.
        open(&run, cx, page.clone());
        come_back(&run, cx);
        assert_eq!(run.page(cx), page);
    }
}

#[gpui_kit::test]
fn a_window_that_was_only_made_small_is_as_it_was(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.corner.takes.set(false);
    run.close(cx);
    assert_eq!(run.corner.small.get(), 1);
    come_back(&run, cx);
    assert_eq!(run.page(cx), Page::Server(id("lab")));
}

#[gpui_kit::test]
fn a_window_that_comes_back_for_lack_of_an_icon_is_as_it_was(cx: &mut TestAppContext) {
    for page in [Page::Server(id("lab")), Page::Settings] {
        let run = launch(cx, "play");
        let said = |cx: &mut TestAppContext, event| {
            cx.update(|cx| {
                run.launcher
                    .update(cx, |launcher, cx| launcher.tray_said(event, cx));
            });
            cx.run_until_parked();
        };
        open(&run, cx, page.clone());
        run.close(cx);
        said(cx, TrayEvent::Lost);
        assert!(run.has_window(cx).is_some());
        assert_eq!(run.page(cx), page);
        // What the friend does goes home.
        run.close(cx);
        said(cx, TrayEvent::Open);
        assert_eq!(run.page(cx), Page::Home);
    }
}

#[gpui_kit::test]
fn what_is_half_typed_is_there_when_the_window_opens_again(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.click(cx, "설정");
    run.click(cx, "JVM 옵션");
    run.press(cx, "end");
    run.input(cx, " \"-Da=b");
    assert!(run.shows(cx, "따옴표를 닫아 주세요"));
    run.close(cx);
    come_back(&run, cx);
    assert_eq!(run.page(cx), Page::Server(id("lab")));
    assert!(typed(&run, cx).ends_with(" \"-Da=b"));
}

#[gpui_kit::test]
fn a_question_that_waits_has_its_page_behind_it(cx: &mut TestAppContext) {
    // A link that nobody has agreed to yet.
    let run = launch(cx, "play");
    run.close(cx);
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.take(invite(5), None, cx));
    });
    cx.run_until_parked();
    come_back(&run, cx);
    assert!(run.shows(cx, "초대 링크"));
    assert_eq!(run.page(cx), Page::Server(id("lab")));

    // A folder that is another by now.
    let run = launch(cx, "play");
    run.close(cx);
    run.change(cx, |shown| shown.asks_anew = vec![(7, id("oak"))]);
    come_back(&run, cx);
    assert_eq!(run.page(cx), Page::Server(id("lab")));

    // And a window that opens by itself, to ask whether the launcher may end.
    let run = launch(cx, "play");
    run.close(cx);
    ask_to_quit(&run, cx);
    assert!(run.has_window(cx).is_some());
    assert!(run.shows(cx, "서버 접속이 끊깁니다"));
    assert_eq!(run.page(cx), Page::Server(id("lab")));
}

#[gpui_kit::test]
fn what_leads_to_a_server_behind_a_closed_window_is_followed(cx: &mut TestAppContext) {
    // The link of a manager that is there.
    let run = launch(cx, "play");
    run.change(cx, |shown| shown.managers[0].servers.truncate(1));
    open(&run, cx, Page::Settings);
    run.close(cx);
    take(&run, cx, 1);
    assert_eq!(run.page(cx), Page::Server(id("lab")));

    // What was told while nobody looked.
    let run = launch(cx, "play");
    run.close(cx);
    let oak = Goto::Server(id("oak"));
    run.desk.demo.tell("추가했습니다", false, Some(oak));
    cx.run_until_parked();
    assert!(run.has_window(cx).is_none());
    come_back(&run, cx);
    assert_eq!(run.page(cx), Page::Server(id("oak")));
    // Only the next time it is one that was left.
    run.close(cx);
    come_back(&run, cx);
    assert_eq!(run.page(cx), Page::Home);
}

#[gpui_kit::test]
fn a_line_of_home_opens_its_server_and_its_button_plays_where_nothing_is_in_the_way(
    cx: &mut TestAppContext,
) {
    let run = launch(cx, "home");
    assert!(run.shows(cx, "참나무 마을 열기"));
    run.click(cx, "참나무 마을, Paper 26.4.1, 꺼짐");
    assert_eq!(run.page(cx), Page::Server(id("oak")));
    assert!(run.asked().is_empty());
    run.click_id(cx, "home");
    run.click(cx, "모드 실험실 플레이");
    assert_eq!(run.page(cx), Page::Server(id("lab")));
    assert_eq!(run.asked(), ["press lab 플레이"]);
}

#[gpui_kit::test]
fn a_line_of_home_says_what_goes_on_there(cx: &mut TestAppContext) {
    let run = launch(cx, "down");
    run.click_id(cx, "home");
    assert!(run.shows(cx, "모드 실험실 받는 중"));
    run.click(cx, "모드 실험실 받는 중");
    assert_eq!(run.page(cx), Page::Server(id("lab")));
    let run = launch(cx, "crash");
    run.click_id(cx, "home");
    assert!(run.shows(cx, "모드 실험실 열기"));
}

#[gpui_kit::test]
fn from_eight_servers_on_home_can_be_searched(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    assert!(!run.shows(cx, "서버 찾기"));
    let run = launch(cx, "40");
    assert!(run.shows(cx, "40개, 켜짐 9"));
    run.click(cx, "서버 찾기");
    run.input(cx, "neo forge");
    assert!(run.shows(cx, "겨울 서버 1기 열기"));
    assert!(!run.shows(cx, "모드 실험실 플레이"));
    run.input(cx, "zz");
    assert!(run.shows(cx, "찾는 서버가 없습니다"));
    run.press(cx, "escape");
    assert!(run.shows(cx, "모드 실험실 플레이"));
    run.click(cx, "켜짐");
    assert!(run.shows(cx, "모드 실험실 플레이"));
    assert!(!run.shows(cx, "참나무 마을 열기"));
}

#[gpui_kit::test]
fn without_a_manager_home_says_so_and_offers_the_link(cx: &mut TestAppContext) {
    let run = launch(cx, "0");
    assert!(run.shows(cx, "받은 초대 링크를 누르세요"));
    run.click_id(cx, "home-add");
    assert!(run.has_focus(cx, "초대 링크"));
}

#[gpui_kit::test]
fn home_says_why_there_is_no_server_of_a_manager(cx: &mut TestAppContext) {
    let run = launch(cx, "none-visible");
    for (reach, said) in [
        (Reach::There { relayed: false }, "보이는 서버가 없습니다"),
        (Reach::Connecting, "연결하는 중"),
        (Reach::Away, "서버 주인의 PC에 연결할 수 없습니다"),
        (
            Reach::Refused,
            "이 링크는 더 쓸 수 없습니다. 서버 주인에게 새 링크를 받으세요",
        ),
    ] {
        run.change(cx, |shown| shown.managers[0].reach = reach);
        assert!(run.shows(cx, said), "{said}");
    }
    run.change(cx, |shown| {
        shown.managers[0].reach = Reach::Away;
        shown.offline = true;
    });
    assert!(run.shows(cx, "인터넷에 연결되어 있지 않습니다"));
}

/// The first screen of a friend who came at the wrong time.
#[gpui_kit::test]
fn home_without_a_server_has_the_way_on_from_each_failure(cx: &mut TestAppContext) {
    for (variant, said, button, asked) in [
        (
            "none-away",
            "서버 주인의 PC에 연결할 수 없습니다",
            "다시 시도",
            "reach again 1",
        ),
        (
            "none-offline",
            "인터넷에 연결되어 있지 않습니다",
            "다시 시도",
            "reach again 1",
        ),
        (
            "none-oldhost",
            "서버 주인에게 업데이트하라고 알려 주세요",
            "다시 시도",
            "reach again 1",
        ),
        (
            "none-update",
            "런처를 업데이트해야 합니다",
            "업데이트",
            "update",
        ),
        ("none-updating", "업데이트 받는 중", "취소", "stop update"),
    ] {
        let run = launch(cx, variant);
        assert!(run.shows(cx, said), "{variant}");
        run.click(cx, button);
        assert_eq!(run.asked(), [asked], "{variant}");
    }
    let run = launch(cx, "none-updating");
    assert!(run.shows(cx, "22 / 55 MB"));
    let run = launch(cx, "none-cannotupdate");
    assert!(run.shows(cx, "런처를 다시 설치해야 합니다"));
    run.click(cx, "설치 파일 받기");
    assert_eq!(cx.opened_url().as_deref(), Some(SETUP));
}

/// The setup itself, and no page of releases to choose from.
const SETUP: &str =
    "https://github.com/duck-oli/oli-launcher/releases/latest/download/oli-launcher-setup.exe";

#[gpui_kit::test]
fn home_says_why_each_server_is_not_reached(cx: &mut TestAppContext) {
    for (variant, word) in [
        ("away", "연결 안 됨"),
        ("offline", "인터넷 끊김"),
        ("link", "새 링크 필요"),
        ("update", "업데이트 필요"),
        ("connecting", "연결하는 중"),
    ] {
        let run = launch(cx, variant);
        run.click_id(cx, "home");
        let row = format!("모드 실험실, Fabric 26.4.1, {word}");
        assert!(run.shows(cx, &row), "{variant}: {:?}", run.names(cx));
    }
}

#[gpui_kit::test]
fn a_launcher_that_cannot_update_itself_leads_to_its_setup(cx: &mut TestAppContext) {
    let run = launch(cx, "cannotupdate");
    run.click(cx, "설치 파일 받기");
    assert_eq!(cx.opened_url().as_deref(), Some(SETUP));
    run.click_id(cx, "settings");
    assert!(run.shows(cx, "런처를 다시 설치해야 합니다"));
    assert!(run.shows(cx, "설치 파일 받기"));
}

#[gpui_kit::test]
fn another_folder_is_chosen_from_the_line(cx: &mut TestAppContext) {
    let run = launch_with(cx, "foldertaken", Answer::Added, Moved::No);
    assert!(run.disabled(cx, "플레이"));
    run.click(cx, "폴더 바꾸기");
    cx.simulate_path_prompt_response(|_| Some(vec!["D:/full".into()]));
    cx.run_until_parked();
    assert_eq!(run.asked(), ["folder lab D:/full"]);
    // Why that one cannot be it is told in the settings of the server, which are open now.
    assert!(run.shows(cx, "빈 폴더를 고르세요"));
}

#[gpui_kit::test]
fn what_of_a_manager_could_not_be_saved_is_said_as_long_as_it_is_so(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    run.change(cx, |shown| shown.managers[0].unsaved = true);
    assert!(run.shows(cx, "저장하지 못했습니다"));
    run.change(cx, |shown| shown.managers[0].unsaved = false);
    assert!(!run.shows(cx, "저장하지 못했습니다"));
}

#[gpui_kit::test]
fn a_server_that_is_hidden_while_it_is_open_leads_home(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    run.change(cx, |shown| _ = shown.managers[0].servers.remove(0));
    assert_eq!(run.page(cx), Page::Home);
}

// A link

#[gpui_kit::test]
fn a_link_that_is_put_in_adds_its_manager(cx: &mut TestAppContext) {
    let run = launch(cx, "0");
    run.click_id(cx, "add-server");
    assert!(run.disabled(cx, "추가"));
    run.input(cx, &invite(3).link());
    assert!(!run.disabled(cx, "추가"));
    run.click(cx, "추가");
    assert_eq!(run.added(), [invite(3)]);
    assert!(!run.shows(cx, "초대 링크"), "the window has not closed");
    assert!(run.shows(cx, "모드 실험실, 켜짐"));
}

/// The page of the link has copied it with [받기].
#[gpui_kit::test]
fn a_link_that_was_copied_stands_in_the_field_already(cx: &mut TestAppContext) {
    let run = launch(cx, "0");
    let copy = |cx: &mut TestAppContext, text: String| {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    };
    copy(cx, format!("{}\r\n", invite(5).link()));
    run.click_id(cx, "home-add");
    assert!(!run.disabled(cx, "추가"));
    // Another that is typed or pasted takes its place.
    run.input(cx, &invite(7).link());
    run.press(cx, "enter");
    assert_eq!(run.added(), [invite(7)]);
    // Nothing else that was copied is shown, or found fault with.
    copy(cx, "https://example.com/hello".into());
    run.click_id(cx, "add-server");
    assert!(run.disabled(cx, "추가"));
    assert!(!run.shows(cx, "초대 링크가 아닙니다"));
}

#[gpui_kit::test]
fn enter_gives_the_link_too(cx: &mut TestAppContext) {
    let run = launch(cx, "0");
    run.click_id(cx, "add-server");
    run.input(cx, &invite(4).link());
    run.press(cx, "enter");
    assert_eq!(run.added(), [invite(4)]);
}

#[gpui_kit::test]
fn what_is_no_link_is_said_and_nothing_is_added(cx: &mut TestAppContext) {
    let run = launch(cx, "0");
    run.click_id(cx, "add-server");
    run.input(cx, "https://example.com/hello");
    run.click(cx, "추가");
    assert!(run.shows(cx, "초대 링크가 아닙니다"));
    assert!(run.added().is_empty());
    // What was wrong is not said of what is typed anew.
    run.input(cx, "x");
    assert!(!run.shows(cx, "초대 링크가 아닙니다"));
}

/// Home comes first in the rail, then [+].
#[gpui_kit::test]
fn the_keyboard_alone_opens_the_window_for_a_link(cx: &mut TestAppContext) {
    let run = launch(cx, "0");
    run.press(cx, "tab");
    run.press(cx, "tab");
    run.press(cx, "enter");
    assert!(run.shows(cx, "초대 링크"));
    run.input(cx, &invite(6).link());
    run.press(cx, "enter");
    assert_eq!(run.added(), [invite(6)]);
}

#[gpui_kit::test]
fn the_window_can_be_left_without_adding(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    run.click_id(cx, "add-server");
    run.press(cx, "escape");
    assert!(!run.shows(cx, "초대 링크"));
    assert!(run.added().is_empty());
}

/// A link from outside as `main` hands it on.
fn take(run: &Run, cx: &mut TestAppContext, number: u8) -> tokio::sync::oneshot::Receiver<Said> {
    let (taken, answered) = Taken::pair();
    cx.update(|cx| {
        run.launcher.update(cx, |launcher, cx| {
            launcher.take(invite(number), Some(taken), cx);
            launcher.show(cx);
        });
    });
    cx.run_until_parked();
    answered
}

fn key(run: &Run, cx: &mut TestAppContext, key: &'static str, down: bool, is_held: bool) {
    let window = run.window(cx);
    let keystroke = Keystroke::parse(key).unwrap();
    let mut visual = VisualTestContext::from_window(window, cx);
    match down {
        true => visual.simulate_event(KeyDownEvent {
            keystroke,
            is_held,
            prefer_character_input: false,
        }),
        false => visual.simulate_event(KeyUpEvent { keystroke }),
    }
    run.step(cx, |_, _| ());
}

fn ask_to_quit(run: &Run, cx: &mut TestAppContext) {
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.quit_requested(cx));
    });
    cx.run_until_parked();
}

/// Any web page can hand one over.
#[gpui_kit::test]
fn a_link_from_outside_only_fills_in_the_window_until_it_is_agreed_to(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    run.asked();
    let before = run.desk.shown().borrow().clone();
    let mut answered = take(&run, cx, 5);
    assert_eq!(answered.try_recv(), Ok(Said::Done));
    run.wait(cx, 10_000);
    assert!(run.shows(cx, "초대 링크"));
    assert!(run.has_focus(cx, "추가"));
    assert!(run.added().is_empty(), "added without a yes");
    assert!(run.asked().is_empty(), "something was asked for it");
    assert_eq!(run.desk.shown().borrow().managers, before.managers);
    run.press(cx, "enter");
    assert_eq!(run.added(), [invite(5)]);
    assert!(!run.shows(cx, "초대 링크"));
}

#[gpui_kit::test]
fn a_link_from_outside_that_is_turned_down_leaves_nothing(cx: &mut TestAppContext) {
    for by_key in [true, false] {
        let run = launch(cx, "home");
        run.asked();
        take(&run, cx, 5);
        assert!(run.shows(cx, "초대 링크"));
        match by_key {
            true => run.press(cx, "escape"),
            false => run.click(cx, "취소"),
        }
        run.wait(cx, 1000);
        assert!(!run.shows(cx, "초대 링크"));
        assert!(run.added().is_empty() && run.asked().is_empty());
        // Nor does it stand there the next time.
        run.click_id(cx, "add-server");
        assert!(run.disabled(cx, "추가"));
    }
}

#[gpui_kit::test]
fn a_new_link_of_a_manager_that_is_there_is_not_asked_about(cx: &mut TestAppContext) {
    let run = launch(cx, "app");
    assert_eq!(run.page(cx), Page::Settings);
    let mut answered = take(&run, cx, 1);
    assert_eq!(answered.try_recv(), Ok(Said::Done));
    assert_eq!(run.added(), [invite(1)]);
    assert!(!run.shows(cx, "초대 링크"));
    // Both of its servers are there.
    assert_eq!(run.page(cx), Page::Home);
    run.change(cx, |shown| shown.managers[0].servers.truncate(1));
    take(&run, cx, 1);
    assert_eq!(run.page(cx), Page::Server(id("lab")));
}

#[gpui_kit::test]
fn a_second_link_takes_the_place_of_the_first_in_the_one_window(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    for number in [5, 6, 7] {
        let mut answered = take(&run, cx, number);
        assert_eq!(answered.try_recv(), Ok(Said::Done));
    }
    run.wait(cx, 600);
    run.click(cx, "추가");
    assert_eq!(run.added(), [invite(7)]);
    run.wait(cx, 1000);
    assert!(!run.shows(cx, "초대 링크"), "there was another window");
}

/// The friend may be about to press [추가] for the link they typed.
#[gpui_kit::test]
fn a_link_from_outside_waits_behind_a_window_the_friend_has_opened(cx: &mut TestAppContext) {
    for adds in [true, false] {
        let run = launch(cx, "home");
        run.click_id(cx, "add-server");
        run.input(cx, &invite(3).link());
        for number in [5, 6] {
            let mut answered = take(&run, cx, number);
            assert_eq!(answered.try_recv(), Ok(Said::Done));
        }
        run.wait(cx, 1000);
        assert!(run.has_focus(cx, "초대 링크"));
        let mut expected = Vec::new();
        if adds {
            run.press(cx, "enter");
            expected.push(invite(3));
        } else {
            run.press(cx, "escape");
        }
        assert_eq!(run.added(), expected);
        run.wait(cx, 200);
        assert!(run.shows(cx, "초대 링크"), "it did not come");
        run.wait(cx, 600);
        run.press(cx, "enter");
        expected.push(invite(6));
        assert_eq!(run.added(), expected);
        run.wait(cx, 1000);
        assert!(!run.shows(cx, "초대 링크"));
    }
}

/// The friend can have added its manager by hand meanwhile.
#[gpui_kit::test]
fn a_link_that_waited_is_not_asked_about_if_its_manager_is_there_by_then(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    run.click_id(cx, "add-server");
    take(&run, cx, 5);
    run.wait(cx, 1000);
    assert!(run.added().is_empty());
    run.change(cx, |shown| {
        let mut other = shown.managers[0].clone();
        other.host = [5; 32];
        other.servers.truncate(1);
        shown.managers.push(other);
    });
    run.press(cx, "escape");
    run.wait(cx, 1000);
    assert!(!run.shows(cx, "초대 링크"), "it was asked about");
    assert_eq!(run.added(), [invite(5)]);
    let there = Id {
        host: [5; 32],
        server: "lab".into(),
    };
    assert_eq!(run.page(cx), Page::Server(there));
}

#[gpui_kit::test]
fn the_same_link_from_outside_again_changes_nothing(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    take(&run, cx, 5);
    run.wait(cx, 400);
    let mut answered = take(&run, cx, 5);
    assert_eq!(answered.try_recv(), Ok(Said::Done));
    run.click(cx, "초대 링크");
    take(&run, cx, 5);
    assert!(run.has_focus(cx, "초대 링크"));
    run.wait(cx, 200);
    run.click(cx, "추가");
    assert_eq!(run.added(), [invite(5)]);
}

/// What is on the screen can be behind the list itself.
#[gpui_kit::test]
fn a_manager_that_is_gone_by_now_is_asked_about(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    *run.desk.forgot.lock().unwrap() = true;
    take(&run, cx, 1);
    run.wait(cx, 1000);
    assert!(run.added().is_empty());
    assert!(run.shows(cx, "초대 링크"));
    run.press(cx, "enter");
    assert_eq!(run.added(), [invite(1)]);
}

/// The second start would else end, and nobody would see the link.
#[gpui_kit::test]
fn a_second_start_is_answered_only_once_there_is_a_window(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.close(cx);
    let hand_over = |cx: &mut TestAppContext| {
        let (taken, answered) = Taken::pair();
        cx.update(|cx| {
            run.launcher
                .update(cx, |launcher, cx| launcher.take(invite(5), Some(taken), cx));
        });
        cx.run_until_parked();
        answered
    };
    let mut answered = hand_over(cx);
    assert_eq!(answered.try_recv(), Err(TryRecvError::Empty));
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.window_failed(cx))
    });
    cx.run_until_parked();
    assert_eq!(answered.try_recv(), Err(TryRecvError::Closed));
    assert!(!run.quits(cx));

    let mut answered = hand_over(cx);
    // The launcher would end with the game: it stays for the link, and shows it.
    run.change(cx, |shown| shown.playing = None);
    assert!(!run.quits(cx));
    assert!(run.shows(cx, "초대 링크"));
    assert_eq!(answered.try_recv(), Ok(Said::Done));
}

#[gpui_kit::test]
fn a_link_that_is_looked_up_as_the_window_fails_is_let_go(cx: &mut TestAppContext) {
    for tried_again in [false, true] {
        let run = launch(cx, "play");
        run.close(cx);
        run.desk.looks_up.send_replace(true);
        let (taken, mut answered) = Taken::pair();
        cx.update(|cx| {
            run.launcher.update(cx, |launcher, cx| {
                launcher.take(invite(5), Some(taken), cx);
                launcher.window_failed(cx);
            });
        });
        assert_eq!(answered.try_recv(), Err(TryRecvError::Closed));
        let show = |cx: &mut TestAppContext| {
            cx.update(|cx| run.launcher.update(cx, |launcher, cx| launcher.show(cx)));
            cx.run_until_parked();
        };
        if tried_again {
            show(cx);
        }
        run.desk.looks_up.send_replace(false);
        cx.run_until_parked();
        show(cx);
        run.wait(cx, 1000);
        assert_eq!(run.shows(cx, "초대 링크"), tried_again);
        assert!(run.added().is_empty());
    }
}

#[gpui_kit::test]
fn a_link_from_outside_waits_behind_another_question(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    ask_to_quit(&run, cx);
    for number in [5, 6] {
        let mut answered = take(&run, cx, number);
        assert_eq!(answered.try_recv(), Ok(Said::Done));
    }
    run.wait(cx, 1000);
    assert!(run.shows(cx, "서버 접속이 끊깁니다"));
    assert!(!run.shows(cx, "초대 링크"));
    run.press(cx, "escape");
    run.wait(cx, 1000);
    assert!(!run.shows(cx, "서버 접속이 끊깁니다"));
    assert!(run.shows(cx, "초대 링크"));
    // The question comes in front of it, too, and gives way again.
    ask_to_quit(&run, cx);
    assert!(!run.shows(cx, "초대 링크"));
    run.press(cx, "escape");
    run.wait(cx, 1000);
    run.press(cx, "enter");
    assert_eq!(run.added(), [invite(6)]);
    run.wait(cx, 1000);
    assert!(!run.shows(cx, "초대 링크"));
}

/// The friend may be typing, or clicking on something else, as it comes.
#[gpui_kit::test]
fn a_press_that_began_before_the_link_could_be_read_adds_nothing(cx: &mut TestAppContext) {
    for by in ["enter", "space"] {
        let run = launch(cx, "home");
        take(&run, cx, 5);
        // Too early, and let go late.
        key(&run, cx, by, true, false);
        run.wait(cx, 1000);
        key(&run, cx, by, true, true);
        key(&run, cx, by, false, false);
        assert!(run.added().is_empty(), "{by}");
        // Begun on another link than it ends on.
        key(&run, cx, by, true, false);
        take(&run, cx, 6);
        key(&run, cx, by, false, false);
        run.wait(cx, 400);
        run.click(cx, "추가");
        assert!(run.added().is_empty(), "{by}");
        run.wait(cx, 200);
        run.click(cx, "추가");
        assert_eq!(run.added(), [invite(6)], "{by}");
    }
}

/// A key that is held on would else answer for the friend.
#[gpui_kit::test]
fn enter_in_the_field_leads_to_the_button_of_a_link_from_outside(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    take(&run, cx, 5);
    run.wait(cx, 1000);
    run.click(cx, "초대 링크");
    run.press(cx, "enter");
    assert!(run.added().is_empty());
    assert!(run.has_focus(cx, "추가"));
    run.press(cx, "enter");
    assert_eq!(run.added(), [invite(5)]);
}

/// While a game is on and the window is closed, or before the first window is there.
#[gpui_kit::test]
fn a_link_from_outside_waits_for_the_window(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.close(cx);
    assert!(run.has_window(cx).is_none());
    let mut answered = take(&run, cx, 5);
    assert_eq!(answered.try_recv(), Ok(Said::Done));
    run.wait(cx, 1000);
    assert!(run.shows(cx, "초대 링크"));
    assert!(run.added().is_empty());
    assert!(run.desk.shown().borrow().playing.is_some());

    let desk = run.desk.clone();
    let launcher = cx.update(|cx| {
        let launcher = cx.new(|cx| Launcher::new(desk, Rc::new(Corner::default()), cx));
        open_window(&launcher, cx);
        launcher.update(cx, |launcher, cx| launcher.take(invite(6), None, cx));
        launcher
    });
    let first = Run { launcher, ..run };
    cx.run_until_parked();
    assert!(first.shows(cx, "초대 링크"));
    assert!(first.added().is_empty());
}

#[gpui_kit::test]
fn a_link_of_a_second_start_is_answered_once_it_is_added(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    let mut answered = take(&run, cx, 1);
    assert_eq!(run.added(), [invite(1)]);
    assert_eq!(answered.try_recv(), Ok(Said::Done));
}

/// The second start then ends: the user reads why in this window.
#[gpui_kit::test]
fn a_link_of_a_second_start_that_cannot_be_added_is_refused_and_told(cx: &mut TestAppContext) {
    for (answer, said) in [
        (Answer::Full, "서버를 더 추가할 수 없습니다"),
        (Answer::Unsaved, "저장하지 못했습니다"),
    ] {
        let run = launch_with(cx, "home", answer, Moved::Done);
        let mut answered = take(&run, cx, 1);
        assert_eq!(answered.try_recv(), Ok(Said::Refused), "{said}");
        assert!(run.shows(cx, said), "{said}");
    }
}

/// The second start then tries again, as the first.
#[gpui_kit::test]
fn a_link_that_comes_while_closing_is_not_answered(cx: &mut TestAppContext) {
    let run = launch_with(cx, "home", Answer::Closing, Moved::Done);
    assert!(take(&run, cx, 1).try_recv().is_err());
    // One of a manager that is not there neither, which nobody could agree to any more.
    ask_to_quit(&run, cx);
    assert!(run.quits(cx));
    let (taken, mut answered) = Taken::pair();
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.take(invite(5), Some(taken), cx));
    });
    assert!(answered.try_recv().is_err());
}

#[gpui_kit::test]
fn what_came_of_a_link_is_told_and_leads_to_its_servers(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    let demo = &run.desk.demo;
    demo.tell(
        "서버 1개를 추가했습니다",
        false,
        Some(Goto::Server(id("oak"))),
    );
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Server(id("oak")));
    assert!(run.shows(cx, "서버 1개를 추가했습니다"));
    demo.tell("서버 2개를 추가했습니다", false, Some(Goto::Home));
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::Home);
    demo.tell("초대 링크를 바꿨습니다", false, None);
    cx.run_until_parked();
    assert!(run.shows(cx, "초대 링크를 바꿨습니다"));
    assert_eq!(run.page(cx), Page::Home);
}

/// What came of the link is told all the same.
#[gpui_kit::test]
fn the_servers_of_a_link_do_not_open_once_the_friend_went_elsewhere(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    let add = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            run.launcher
                .update(cx, |launcher, cx| launcher.add(invite(5), cx));
        });
        cx.run_until_parked();
    };
    let came = |cx: &mut TestAppContext| {
        let oak = Some(Goto::Server(id("oak")));
        run.desk.demo.tell("서버 1개를 추가했습니다", false, oak);
        cx.run_until_parked();
    };
    add(cx);
    run.click_id(cx, "settings");
    assert_eq!(run.page(cx), Page::Settings);
    came(cx);
    assert_eq!(run.page(cx), Page::Settings);
    assert!(run.shows(cx, "서버 1개를 추가했습니다"));
    // The next link leads to its servers again.
    add(cx);
    came(cx);
    assert_eq!(run.page(cx), Page::Server(id("oak")));
}

// The page of a server: the table

/// A variant, what its line says, what the big button says and whether it can be pressed,
/// and the buttons of the line.
type Seen = (
    &'static str,
    &'static str,
    &'static str,
    bool,
    &'static [&'static str],
);

#[gpui_kit::test]
fn each_row_of_the_table_is_shown_with_its_buttons(cx: &mut TestAppContext) {
    let rows: &[Seen] = &[
        ("ready", "3 / 20, Fabric 26.4.1", "플레이", true, &[]),
        (
            "cannotupdate",
            "런처를 다시 설치해야 합니다",
            "플레이",
            false,
            &["설치 파일 받기"],
        ),
        (
            "update",
            "런처를 업데이트해야 합니다",
            "플레이",
            false,
            &["업데이트"],
        ),
        (
            "updating",
            "22 / 55 MB, 업데이트 받는 중",
            "플레이",
            false,
            &["취소"],
        ),
        ("restarts", "곧 런처가 다시 켜집니다", "플레이", false, &[]),
        (
            "updatewaits",
            "게임이 끝나면 업데이트합니다",
            "플레이",
            false,
            &["취소"],
        ),
        (
            "updatefail",
            "업데이트를 받지 못했습니다",
            "플레이",
            false,
            &["다시 시도"],
        ),
        (
            "oldhost",
            "서버 주인에게 업데이트하라고 알려 주세요",
            "플레이",
            false,
            &["다시 시도"],
        ),
        (
            "link",
            "이 링크는 더 쓸 수 없습니다. 서버 주인에게 새 링크를 받으세요",
            "플레이",
            false,
            &[],
        ),
        (
            "away",
            "서버 주인의 PC에 연결할 수 없습니다",
            "플레이",
            false,
            &["다시 시도"],
        ),
        (
            "offline",
            "인터넷에 연결되어 있지 않습니다",
            "플레이",
            false,
            &["다시 시도"],
        ),
        (
            "connecting",
            "서버 주인의 PC에 연결하는 중",
            "플레이",
            false,
            &[],
        ),
        (
            "login",
            "마인크래프트를 산 계정으로 로그인하세요",
            "로그인",
            true,
            &[],
        ),
        (
            "browser",
            "브라우저에서 로그인하세요",
            "로그인 중",
            false,
            &["다시 열기", "취소"],
        ),
        ("loginfail", "로그인하지 못했습니다", "로그인", true, &[]),
        (
            "notowned",
            "이 계정에는 자바 에디션이 없습니다. 게임을 산 계정으로 로그인하세요",
            "플레이",
            false,
            &["다른 계정으로 로그인", "Game Pass"],
        ),
        (
            "noname",
            "마인크래프트 닉네임을 먼저 정하세요",
            "플레이",
            false,
            &["minecraft.net 열기"],
        ),
        (
            "xbox",
            "Xbox에서 이 계정을 막았습니다",
            "플레이",
            false,
            &["Xbox 열기"],
        ),
        (
            "nonet",
            "인터넷이 안 돼 로그인을 확인할 수 없습니다",
            "플레이",
            false,
            &["다시 시도"],
        ),
        (
            "white",
            "서버 주인이 아직 들여보내지 않았습니다. 닉네임을 알려 주세요",
            "플레이",
            false,
            &["닉네임 복사"],
        ),
        (
            "web",
            "BossArena는 웹 페이지에서 받아야 합니다",
            "플레이",
            false,
            &["CurseForge 열기"],
        ),
        (
            "waiting",
            "CurseForge에서 Download를 누르세요",
            "플레이",
            false,
            &["파일 고르기", "CurseForge 열기"],
        ),
        (
            "came",
            "BossArena-26.4.1-3.2, 방금 받음",
            "플레이",
            false,
            &[],
        ),
        (
            "missing",
            "받은 파일을 찾을 수 없습니다",
            "플레이",
            false,
            &["파일 고르기", "CurseForge 열기"],
        ),
        (
            "wrong",
            "BossArena 파일이 아닙니다",
            "플레이",
            false,
            &["파일 고르기", "CurseForge 열기"],
        ),
        (
            "differs",
            "fabric-loader-0.19.2.jar을 지우고 다시 플레이하세요",
            "플레이",
            true,
            &["폴더 열기"],
        ),
        (
            "foldertaken",
            "이 폴더는 쓸 수 없습니다. 다른 폴더를 고르세요",
            "플레이",
            false,
            &["폴더 바꾸기"],
        ),
        (
            "first",
            "처음 받는 서버입니다, 1개는 서버 주인이 보냄, 모두 612 MB",
            "받고 플레이",
            true,
            &[],
        ),
        (
            "size",
            "처음 받는 서버입니다, 1개는 서버 주인이 보냄, 파일 크기 확인 중",
            "받고 플레이",
            false,
            &[],
        ),
        (
            "unchecked",
            "파일을 확인하지 못했습니다",
            "플레이",
            false,
            &["다시 시도"],
        ),
        (
            "new",
            "새 모드 1개, 서버 주인이 보냄, 모두 3 MB",
            "받고 플레이",
            true,
            &[],
        ),
        (
            "down",
            "228 / 598 MB, 2분 남음",
            "받는 중",
            false,
            &["취소"],
        ),
        (
            "broken",
            "받다가 끊겼습니다, 228 / 598 MB",
            "받고 플레이",
            true,
            &[],
        ),
        (
            "disk",
            "디스크 공간이 1.2 GB 모자랍니다",
            "받고 플레이",
            true,
            &["저장 공간 정리"],
        ),
        (
            "check",
            "바뀐 파일이 있는지 확인하는 중",
            "확인하는 중",
            false,
            &["취소"],
        ),
        ("start", "게임 준비하는 중", "켜는 중", false, &["취소"]),
        ("starts", "게임 켜는 중", "켜는 중", false, &[]),
        ("play", "3 / 20, Fabric 26.4.1", "게임 중", false, &[]),
        ("relayed", "3 / 20, 느릴 수 있습니다", "게임 중", false, &[]),
        (
            "voice",
            "discord.exe 때문에 음성 채팅이 안 될 수 있습니다. 끄고 다시 플레이하세요",
            "게임 중",
            false,
            &[],
        ),
        ("stopped", "서버가 꺼졌습니다", "게임 중", false, &[]),
        (
            "off",
            "서버 주인이 켜면 들어갈 수 있습니다, Fabric 26.4.1",
            "플레이",
            false,
            &[],
        ),
        (
            "early",
            "처음 받는 서버입니다, 1개는 서버 주인이 보냄, 모두 612 MB",
            "미리 받기",
            true,
            &[],
        ),
        (
            "starting",
            "서버가 켜지는 중입니다, Fabric 26.4.1",
            "플레이",
            false,
            &[],
        ),
        (
            "elsewhere-play",
            "'참나무 마을'에서 게임 중",
            "게임 중",
            false,
            &["참나무 마을 서버 열기"],
        ),
        (
            "elsewhere-down",
            "'참나무 마을' 받는 중",
            "받는 중",
            false,
            &["참나무 마을 서버 열기"],
        ),
        (
            "elsewhere-check",
            "'참나무 마을' 확인 중",
            "확인하는 중",
            false,
            &["참나무 마을 서버 열기"],
        ),
        (
            "elsewhere-start",
            "'참나무 마을' 게임 켜는 중",
            "켜는 중",
            false,
            &["참나무 마을 서버 열기"],
        ),
        (
            "crash",
            "게임이 오류로 끝났습니다. 서버 주인에게 기록을 보내 주세요",
            "플레이",
            true,
            &["기록 복사", "기록 보기"],
        ),
        (
            "crash-off",
            "게임이 오류로 끝났습니다. 서버 주인에게 기록을 보내 주세요",
            "플레이",
            false,
            &["기록 복사", "기록 보기"],
        ),
        ("shutout", "서버에 들어가지 못했습니다", "플레이", true, &[]),
        (
            "gamepass",
            "마인크래프트 앱을 한 번 켠 뒤 다시 로그인하세요",
            "로그인",
            true,
            &[],
        ),
        (
            "noxbox",
            "Xbox 프로필을 먼저 만드세요",
            "플레이",
            false,
            &["Xbox 열기"],
        ),
        (
            "child",
            "보호자가 이 계정을 허락해야 합니다",
            "플레이",
            false,
            &["가족 설정 열기"],
        ),
        (
            "age",
            "Xbox에서 나이를 확인해 주세요",
            "플레이",
            false,
            &["Xbox 열기"],
        ),
        (
            "notnow",
            "로그인을 확인할 수 없습니다",
            "플레이",
            false,
            &["다시 시도"],
        ),
        (
            "asking",
            "로그인 확인하는 중",
            "확인하는 중",
            false,
            &["취소"],
        ),
        (
            "blocked",
            "다른 프로그램이 파일을 막았습니다. 백신을 확인하세요",
            "플레이",
            false,
            &["다시 시도"],
        ),
        (
            "badfiles",
            "서버 파일에 문제가 있습니다. 서버 주인에게 알려 주세요",
            "플레이",
            false,
            &["다시 시도"],
        ),
        (
            "oldloader",
            "이 서버는 런처로 들어갈 수 없습니다. 서버 주인에게 알려 주세요",
            "플레이",
            false,
            &[],
        ),
        (
            "slow",
            "게임 켜는 중. 처음에는 몇 분 걸립니다",
            "켜는 중",
            false,
            &[],
        ),
        (
            "graphics",
            "그래픽 드라이버를 업데이트하세요",
            "플레이",
            true,
            &["Windows 업데이트 열기"],
        ),
        (
            "memory",
            "메모리가 모자랍니다. 다른 프로그램을 닫고 다시 플레이하세요",
            "플레이",
            true,
            &[],
        ),
        (
            "gameopen",
            "켜져 있는 게임을 끄고 다시 누르세요",
            "플레이",
            true,
            &[],
        ),
    ];
    for (variant, said, big, pressable, acts) in rows {
        let run = launch(cx, variant);
        let names = run.names(cx);
        let line = |name: &String| name.starts_with(said);
        assert!(names.iter().any(line), "{variant}: {names:?}");
        assert_eq!(run.disabled(cx, big), !pressable, "{variant}: {big}");
        for act in *acts {
            let shown = names.iter().any(|name| name == act);
            assert!(shown, "{variant}: {act}: {names:?}");
        }
    }
}

#[gpui_kit::test]
fn friends_read_nothing_of_the_manager_by_its_own_name(cx: &mut TestAppContext) {
    for variant in mcsm_launcher::demo::VARIANTS {
        let run = launch(cx, variant);
        assert!(!run.shows(cx, "매니저"), "{variant}");
    }
}

#[gpui_kit::test]
fn the_button_changes_by_itself_once_the_server_is_on(cx: &mut TestAppContext) {
    let run = launch(cx, "off");
    assert!(run.disabled(cx, "플레이"));
    run.change(cx, |shown| {
        let card = shown.managers[0].servers[0].card.as_mut().unwrap();
        card.state = State::On;
    });
    assert!(!run.disabled(cx, "플레이"));
}

/// The owner puts the friend on the list: nothing has to be pressed.
#[gpui_kit::test]
fn the_line_goes_on_by_itself_once_the_friend_is_let_in(cx: &mut TestAppContext) {
    let run = launch(cx, "white");
    run.asked();
    run.click(cx, "닉네임 복사");
    assert!(run.shows(cx, "닉네임을 복사했습니다"));
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("oli_friend"));
    // The owner is told the name next: the work asks anew by itself from here.
    assert_eq!(run.asked(), ["act lab CopyName"]);
    run.change(cx, |shown| {
        let card = shown.managers[0].servers[0].card.as_mut().unwrap();
        card.let_in = Some(true);
    });
    assert!(!run.disabled(cx, "받고 플레이"));
}

#[gpui_kit::test]
fn play_can_be_cancelled_from_the_line_of_the_page(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    run.click(cx, "플레이");
    assert!(run.disabled(cx, "확인하는 중"));
    run.click(cx, "취소");
    let asked = run.asked();
    assert_eq!(asked[0], "press lab 플레이");
    assert_eq!(asked[1], "act lab Cancel");
    assert!(!run.disabled(cx, "플레이"));
}

/// It is a yes to what is fetched, so it has to be read first.
#[gpui_kit::test]
fn a_press_right_after_the_button_asks_for_consent_is_no_answer(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    run.click(cx, "플레이");
    run.asked();
    let asks = Demo::new("new").shown().borrow().clone();
    run.change(cx, |shown| *shown = asks);
    run.click(cx, "받고 플레이");
    run.wait(cx, 400);
    run.click(cx, "받고 플레이");
    assert!(run.asked().is_empty(), "it was pressed too early");
    run.wait(cx, 200);
    run.click(cx, "받고 플레이");
    assert_eq!(run.asked(), ["press lab 받고 플레이"]);
}

#[gpui_kit::test]
fn the_second_of_a_double_click_is_no_answer_either(cx: &mut TestAppContext) {
    let run = launch(cx, "first");
    run.step(cx, |window, cx| {
        let id = find(window, "받고 플레이").path().last().unwrap().clone();
        window.click_with_options(id, ClickOptions::new().with_count(2), cx);
    });
    let pressed = run.asked().len();
    assert!(pressed <= 1, "{pressed}");
    let run = launch(cx, "ready");
    run.step(cx, |window, cx| {
        let id = find(window, "플레이").path().last().unwrap().clone();
        window.double_click(id, cx);
    });
    assert_eq!(run.asked(), ["press lab 플레이"]);
}

#[gpui_kit::test]
fn the_keyboard_presses_the_big_button_and_stays_on_it(cx: &mut TestAppContext) {
    let run = launch(cx, "home");
    run.step(cx, |window, cx| {
        let row = find(window, "모드 실험실, Fabric 26.4.1, 켜짐, 3 / 20");
        let id = row.path().last().unwrap().clone();
        window.click(id, cx);
    });
    run.click_id(cx, "home");
    // From home on: the rail, then the first line.
    for _ in 0..10 {
        run.press(cx, "tab");
        if run.has_focus(cx, "모드 실험실, Fabric 26.4.1, 켜짐, 3 / 20") {
            break;
        }
    }
    run.press(cx, "enter");
    assert_eq!(run.page(cx), Page::Server(id("lab")));
    assert!(run.has_focus(cx, "플레이"));
    run.press(cx, "enter");
    assert_eq!(run.asked(), ["press lab 플레이"]);
    assert!(run.disabled(cx, "확인하는 중"));
    run.press(cx, "tab");
    assert!(run.has_focus(cx, "취소"), "the focus was lost");
}

#[gpui_kit::test]
fn what_another_server_does_leads_there(cx: &mut TestAppContext) {
    let run = launch(cx, "elsewhere-down");
    run.click(cx, "참나무 마을 서버 열기");
    assert_eq!(run.page(cx), Page::Server(id("oak")));
    assert!(run.shows(cx, "228 / 598 MB"));
}

/// What comes for the server that was left is written under it, and not under this one.
#[gpui_kit::test]
fn an_answer_that_comes_after_the_friend_went_on_stays_with_its_server(cx: &mut TestAppContext) {
    let run = launch(cx, "waiting");
    run.click(cx, "참나무 마을, 꺼짐");
    let came = Demo::new("came").shown().borrow().clone();
    run.change(cx, |shown| *shown = came);
    assert!(!run.shows(cx, "방금 받음"));
    run.click(cx, "모드 실험실, 켜짐");
    assert!(run.shows(cx, "방금 받음"));
}

#[gpui_kit::test]
fn a_file_that_is_not_found_is_picked(cx: &mut TestAppContext) {
    let run = launch(cx, "missing");
    run.click(cx, "파일 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec!["D:/mods/boss.jar".into()]));
    cx.run_until_parked();
    assert_eq!(run.asked(), ["put in lab D:/mods/boss.jar"]);
}

#[gpui_kit::test]
fn the_link_that_is_no_longer_good_asks_for_another(cx: &mut TestAppContext) {
    let run = launch(cx, "link");
    // The whole number, as two can begin alike.
    let button = format!("act-{}-lab-AddLink", "01".repeat(32));
    run.step(cx, |window, cx| {
        window.click(gpui_kit::SharedString::from(button), cx);
    });
    assert!(run.shows(cx, "초대 링크"));
}

#[gpui_kit::test]
fn what_the_game_said_is_shown_and_copied(cx: &mut TestAppContext) {
    let run = launch(cx, "crash");
    run.click(cx, "기록 보기");
    assert!(run.shows(cx, "게임 기록"));
    run.press(cx, "escape");
    assert!(!run.shows(cx, "게임 기록"));
    run.click(cx, "기록 복사");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    let copied = copied.unwrap();
    assert!(copied.starts_with("to send\n") && copied.contains("NoSuchMethodError"));
    assert!(run.shows(cx, "기록을 복사했습니다. 서버 주인에게 보내 주세요"));
}

#[gpui_kit::test]
fn a_game_that_left_no_record_is_said_to_have_none(cx: &mut TestAppContext) {
    for button in ["기록 복사", "기록 보기"] {
        let run = launch(cx, "crash");
        *run.desk.silent.lock().unwrap() = true;
        cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
        run.click(cx, button);
        assert!(run.shows(cx, "기록이 없습니다"), "{button}");
        assert!(!run.shows(cx, "복사했습니다") && !run.shows(cx, "게임 기록"));
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.unwrap(), "before");
    }
}

/// The disk may take its time.
#[gpui_kit::test]
fn a_record_is_read_once_and_its_button_says_that_it_is(cx: &mut TestAppContext) {
    let run = launch(cx, "crash");
    run.desk.reads.send_replace(true);
    run.click(cx, "기록 보기");
    let reads = "기록을 읽는 중";
    assert!(run.names(cx).iter().any(|name| name == reads));
    assert!(run.disabled(cx, "기록 보기") && run.disabled(cx, "기록 복사"));
    run.click(cx, "기록 보기");
    run.click(cx, "기록 복사");
    assert_eq!(run.asked(), ["log"]);
    run.desk.reads.send_replace(false);
    cx.run_until_parked();
    assert!(run.shows(cx, "게임 기록"));
    run.press(cx, "escape");
    assert!(!run.disabled(cx, "기록 보기") && !run.disabled(cx, "기록 복사"));
}

/// The longest names in the narrowest window.
#[gpui_kit::test]
fn a_long_name_pushes_no_button_out_and_is_shown_whole_with_the_focus(cx: &mut TestAppContext) {
    let run = launch(cx, "long");
    run.resize(cx, 940., 600.);
    let go = run.find(cx, "플레이").bounds();
    assert!(go.right() <= gpui_kit::px(940. - 24. + 0.5), "{go:?}");
    assert!(
        run.step(cx, |window, _| window.try_find("whole-name"))
            .is_none()
    );
    for _ in 0..12 {
        run.press(cx, "tab");
        if run
            .step(cx, |window, _| window.try_find("whole-name"))
            .is_some()
        {
            break;
        }
    }
    let whole = run.step(cx, |window, _| window.find("whole-name"));
    assert!(whole.label().unwrap().starts_with("우리 동네 친구들이"));
    // In the list too.
    for _ in 0..8 {
        run.press(cx, "tab");
        if run.has_focus(cx, "모드 목록") {
            break;
        }
    }
    run.press(cx, "down");
    let whole = run.step(cx, |window, _| window.find("whole-name"));
    assert!(whole.label().unwrap().starts_with("Fabric API and a very"));
}

/// The path of the game's folder is cut at its front where it is long.
#[gpui_kit::test]
fn the_folder_of_the_game_is_shown_whole_with_the_focus_beside_it(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    let folder = format!(
        r"D:\games{}\01010101-lab",
        r"\a folder with a long name".repeat(8)
    );
    let folder = folder.as_str();
    run.change(cx, |shown| {
        // One that the friend chose is shown as it is.
        shown.of.get_mut(&id("lab")).unwrap().own.folder = Some(folder.into());
    });
    run.resize(cx, 940., 600.);
    let whole = |cx: &mut TestAppContext| run.step(cx, |window, _| window.try_find("whole-name"));
    assert!(whole(cx).is_none());
    for name in ["게임 폴더 열기", "게임 폴더 바꾸기"] {
        for _ in 0..40 {
            if run.has_focus(cx, name) {
                break;
            }
            run.press(cx, "tab");
        }
        assert!(run.has_focus(cx, name), "{name}");
        let shown = whole(cx).unwrap_or_else(|| panic!("not shown at {name}"));
        assert_eq!(shown.label(), Some(folder), "{name}");
    }
    run.press(cx, "tab");
    assert!(whole(cx).is_none());
}

// Its contents

#[gpui_kit::test]
fn what_the_owner_sends_comes_first_and_only_the_choices_have_a_switch(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    let names = run.names(cx);
    let at = |name: &str| names.iter().position(|one| one == name).expect(name);
    assert!(at("겨울도우미") < at("Fabric API"));
    assert!(names.iter().any(|one| one == "Mod Menu 켜기"));
    assert!(!names.iter().any(|one| one == "Create 켜기"));
    run.click(cx, "Mod Menu 켜기");
    assert_eq!(run.asked(), ["turn lab Mod Menu.jar false"]);
    run.click(cx, "Mod Menu 켜기");
    assert_eq!(run.asked(), ["turn lab Mod Menu.jar true"]);
}

#[gpui_kit::test]
fn the_keyboard_turns_what_a_line_is_of(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    for _ in 0..12 {
        run.press(cx, "tab");
        if run.has_focus(cx, "모드 목록") {
            break;
        }
    }
    run.press(cx, "space");
    assert!(run.asked().is_empty(), "the first has no switch");
    run.press(cx, "end");
    run.press(cx, "space");
    assert_eq!(run.asked(), ["turn lab Mod Menu.jar false"]);
}

#[gpui_kit::test]
fn a_tab_that_is_empty_says_so_and_a_server_opens_with_one_that_is_not(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    run.click(cx, "참나무 마을, 꺼짐");
    assert!(run.shows(cx, "마을 간판"), "it has no mods, but a pack");
    run.click(cx, "셰이더");
    assert!(run.shows(cx, "셰이더가 없습니다"));
    run.click(cx, "모드");
    assert!(run.shows(cx, "모드가 없습니다"));
}

// What the friend sets for it

#[gpui_kit::test]
fn the_memory_and_the_options_are_those_recommended_until_they_are_set(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    assert!(run.shows(cx, "추천 6 GB") && run.shows(cx, "6 GB"));
    run.click(cx, "JVM 옵션");
    run.press(cx, "end");
    run.input(cx, " \"-Da=b");
    assert!(run.shows(cx, "따옴표를 닫아 주세요"));
    run.press(cx, "enter");
    run.input(cx, "\"");
    assert!(!run.shows(cx, "따옴표를 닫아 주세요"));
    // What works is not written over by a half of the next one.
    assert!(run.asked().is_empty());
    run.press(cx, "enter");
    let saved = r#"jvm lab Some("-XX:+UseZGC \"-Da=b\"")"#;
    assert_eq!(run.asked(), [saved]);
    // It is kept once.
    run.press(cx, "enter");
    run.press(cx, "tab");
    assert!(run.asked().is_empty());
}

/// Each way out of the field keeps what can be used.
#[gpui_kit::test]
fn a_jvm_option_is_kept_however_the_field_is_left(cx: &mut TestAppContext) {
    type Leave = fn(&Run, &mut TestAppContext);
    let ways: [(&str, Leave); 5] = [
        ("the keyboard", |run, cx| run.press(cx, "tab")),
        ("another tab", |run, cx| run.click(cx, "모드")),
        ("another server", |run, cx| {
            run.click(cx, "참나무 마을, 꺼짐")
        }),
        ("playing", |run, cx| run.click(cx, "플레이")),
        ("closing", |run, cx| run.close(cx)),
    ];
    for (way, leave) in ways {
        let run = launch(cx, "set");
        run.click(cx, "JVM 옵션");
        run.press(cx, "end");
        run.input(cx, " -Da=b");
        assert!(run.asked().is_empty(), "{way}");
        leave(&run, cx);
        let asked = run.asked();
        assert_eq!(asked[0], r#"jvm lab Some("-XX:+UseZGC -Da=b")"#, "{way}");
        assert!(
            asked[1..].iter().all(|one| one.starts_with("press ")),
            "{way}: {asked:?}"
        );
    }
}

/// Its owner can switch it off and on again while the friend types.
#[gpui_kit::test]
fn a_server_that_is_hidden_for_a_moment_keeps_what_was_typed(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    run.click(cx, "JVM 옵션");
    run.press(cx, "end");
    run.input(cx, " -Da=b");
    assert!(run.asked().is_empty());

    run.change(cx, |shown| {
        shown.of.remove(&id("lab"));
        shown.managers[0].servers.retain(|one| one.id != "lab");
    });

    let asked = run.asked();
    assert_eq!(
        asked[0], r#"jvm lab Some("-XX:+UseZGC -Da=b")"#,
        "{asked:?}"
    );
}

/// It is not lost, and nothing that works is lost for it.
#[gpui_kit::test]
fn a_jvm_option_that_cannot_be_used_stays_with_its_error(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    run.click(cx, "JVM 옵션");
    run.press(cx, "end");
    run.input(cx, " \"-Da");
    let mine = typed(&run, cx);
    for elsewhere in ["모드", "참나무 마을, 꺼짐"] {
        run.click(cx, elsewhere);
        assert!(!run.shows(cx, "따옴표를 닫아 주세요"));
        if elsewhere != "모드" {
            run.click(cx, "모드 실험실, 켜짐");
        }
        run.click(cx, "설정");
        assert_eq!(typed(&run, cx), mine, "{elsewhere}");
        assert!(run.shows(cx, "따옴표를 닫아 주세요"), "{elsewhere}");
    }
    assert!(run.asked().is_empty());
    run.click(cx, "JVM 옵션");
    run.press(cx, "end");
    run.input(cx, "\"");
    run.press(cx, "enter");
    assert_eq!(run.asked(), [r#"jvm lab Some("-XX:+UseZGC \"-Da\"")"#]);
}

/// Windows keeps its share, also where the manager recommends more than there is.
#[gpui_kit::test]
fn no_more_memory_is_recommended_than_the_pc_can_give(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    run.change(cx, |shown| shown.memory_mb = 4096);
    run.click(cx, "모드");
    run.click(cx, "설정");
    let names = run.names(cx);
    assert!(names.iter().any(|name| name == "추천 2 GB"), "{names:?}");
    assert!(names.iter().any(|name| name == "2 GB"), "{names:?}");
    assert!(run.asked().is_empty());
    recommend(&run, cx, 8192, "-XX:+UseZGC");
    assert!(run.shows(cx, "추천 2 GB"));
}

#[gpui_kit::test]
fn each_server_keeps_its_tab_and_each_list_its_place(cx: &mut TestAppContext) {
    let run = launch(cx, "mine-many");
    run.click_id(cx, "contents-list");
    run.press(cx, "end");
    let last = |run: &Run, cx: &mut TestAppContext| run.shows(cx, "Mod 300");
    assert!(last(&run, cx));
    for elsewhere in ["셰이더", "참나무 마을, 꺼짐"] {
        run.click(cx, elsewhere);
        assert!(!last(&run, cx));
        match elsewhere {
            "셰이더" => run.click(cx, "모드"),
            _ => run.click(cx, "모드 실험실, 켜짐"),
        }
        assert!(last(&run, cx), "{elsewhere}");
    }
    run.click(cx, "설정");
    run.click(cx, "참나무 마을, 꺼짐");
    assert!(!run.shows(cx, "게임 폴더 바꾸기"));
    run.click(cx, "모드 실험실, 켜짐");
    assert!(run.shows(cx, "게임 폴더 바꾸기"));
}

/// Something can begin for it while the question stands there.
#[gpui_kit::test]
fn the_question_says_why_a_server_cannot_be_taken_out_now(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    run.click_id(cx, "take-out");
    run.wait(cx, 600);
    let playing = Demo::new("play").shown().borrow().playing.clone();
    run.change(cx, |shown| shown.playing = playing);
    let answer = ("dialog-action", 0usize);
    let disabled = |run: &Run, cx: &mut TestAppContext| {
        run.step(cx, |window, _| window.find(answer).disabled()) == Some(true)
    };
    assert!(disabled(&run, cx));
    let why = run.step(cx, |window, _| {
        window.find("take-out-not").label().map(str::to_string)
    });
    assert_eq!(why.as_deref(), Some("게임이 끝난 뒤 할 수 있습니다"));
    run.change(cx, |shown| shown.playing = None);
    assert!(!disabled(&run, cx));
    // The desk knows it before the screen does.
    *run.desk.busy.lock().unwrap() = true;
    run.step(cx, |window, cx| window.click(answer, cx));
    assert!(run.shows(cx, "'모드 실험실'을 삭제할까요?"));
    assert_eq!(run.page(cx), Page::Server(id("lab")));
    assert!(!run.shows(cx, "삭제했습니다"));
}

/// Not only under the mouse.
#[gpui_kit::test]
fn why_a_button_is_off_is_written_below_it(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    let why = "게임이 끝난 뒤 할 수 있습니다";
    let written = |run: &Run, cx: &mut TestAppContext, id: &'static str| {
        run.step(cx, |window, _| window.find(id).label().map(str::to_string))
    };
    run.click(cx, "설정");
    assert_eq!(written(&run, cx, "folder-why").as_deref(), Some(why));
    run.click_id(cx, "settings");
    assert_eq!(written(&run, cx, "sign-out-why").as_deref(), Some(why));
}

#[gpui_kit::test]
fn a_list_that_is_not_known_yet_is_said_to_be_so(cx: &mut TestAppContext) {
    let run = launch(cx, "away");
    run.change(cx, |shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        (of.pack, of.files) = (None, Files::Unknown);
    });
    assert!(run.shows(cx, "연결되면 목록이 보입니다"));
}

#[gpui_kit::test]
fn the_keyboard_sets_the_memory(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    for _ in 0..12 {
        run.press(cx, "tab");
        if run.has_focus(cx, "메모리") {
            run.press(cx, "right");
            assert_eq!(run.asked(), ["memory lab Some(6656)"]);
            assert!(run.shows(cx, "6.5 GB"));
            run.press(cx, "left");
            // As recommended again: nothing of the friend's own is kept.
            assert_eq!(run.asked(), ["memory lab None"]);
            return;
        }
    }
    panic!("no press of a key reached the memory");
}

#[gpui_kit::test]
fn another_folder_is_taken_if_it_is_empty_and_what_was_left_is_told(cx: &mut TestAppContext) {
    for (moved, said) in [
        (Moved::No, Some("빈 폴더를 고르세요")),
        (
            Moved::Closed,
            Some("이 폴더는 쓸 수 없습니다. 다른 폴더를 고르세요"),
        ),
        (Moved::Done, None),
        (
            Moved::LeftSome,
            Some("전에 쓰던 폴더의 파일은 그대로 남습니다"),
        ),
    ] {
        let run = launch_with(cx, "set", Answer::Added, moved);
        run.click(cx, "게임 폴더 바꾸기");
        cx.simulate_path_prompt_response(|_| Some(vec!["D:/games/lab".into()]));
        cx.run_until_parked();
        assert_eq!(run.asked(), ["folder lab D:/games/lab"]);
        let lines = ["폴더를 고르세요", "전에 쓰던 폴더의"];
        match said {
            Some(said) => assert!(run.shows(cx, said), "{said}"),
            None => assert!(lines.iter().all(|line| !run.shows(cx, line))),
        }
    }
}

#[gpui_kit::test]
fn a_server_that_is_taken_out_can_be_put_back(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    run.click_id(cx, "take-out");
    assert!(run.shows(cx, "'모드 실험실'을 삭제할까요?"));
    run.press(cx, "enter");
    assert!(run.asked().is_empty(), "Enter goes to [취소]");
    run.click_id(cx, "take-out");
    run.wait(cx, 600);
    run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
    assert_eq!(run.asked(), ["take out lab alone"]);
    assert_eq!(run.page(cx), Page::Home);
    assert!(run.shows(cx, "모드 실험실을 삭제했습니다"));
    run.click(cx, "되돌리기");
    assert_eq!(run.asked(), ["put back lab"]);
    assert!(run.shows(cx, "모드 실험실, 켜짐"));
}

/// The folder does not come back with the server, so that is not offered.
#[gpui_kit::test]
fn a_server_goes_with_its_folder_only_by_a_button_that_says_so(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    run.click_id(cx, "take-out");
    run.click(cx, "게임 폴더도 휴지통으로 보내기");
    run.wait(cx, 600);
    // The one it was asked about, also if it is another by now.
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().folder = "X:/new".into();
    });
    run.click(cx, "삭제하고 휴지통으로 보내기");
    assert_eq!(run.asked(), ["take out lab 01010101-lab"]);
    assert!(run.shows(cx, "게임 폴더를 휴지통으로 보냈습니다"));
    assert!(!run.shows(cx, "되돌리기"));
}

#[gpui_kit::test]
fn the_folder_and_the_server_are_left_alone_while_something_goes_on(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    assert!(!run.disabled(cx, "게임 폴더 바꾸기"));
    for (variant, off) in [("down", true), ("play", true), ("elsewhere-play", false)] {
        let now = Demo::new(variant).shown().borrow().clone();
        run.change(cx, |shown| *shown = now);
        assert_eq!(run.disabled(cx, "게임 폴더 바꾸기"), off, "{variant}");
        let out = run.step(cx, |window, _| window.find("take-out").disabled());
        assert_eq!(out == Some(true), off, "{variant}");
    }
}

fn recommend(run: &Run, cx: &mut TestAppContext, memory_mb: u32, jvm: &str) {
    run.change(cx, |shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        let mut pack = (**of.pack.as_ref().unwrap()).clone();
        pack.memory_mb = memory_mb;
        pack.jvm = vec![jvm.into()];
        of.pack = Some(Arc::new(pack));
    });
}

fn typed(run: &Run, cx: &mut TestAppContext) -> String {
    let field = run.find(cx, "JVM 옵션");
    field.value().unwrap_or_default().to_string()
}

#[gpui_kit::test]
fn what_the_friend_did_not_set_follows_the_manager(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    assert_eq!(typed(&run, cx), "-XX:+UseZGC");
    recommend(&run, cx, 8192, "-XX:+UseSerialGC");
    assert!(run.shows(cx, "추천 8 GB"));
    let now = |run: &Run, cx: &mut TestAppContext, text: &str| {
        run.names(cx).iter().any(|name| name == text)
    };
    assert!(now(&run, cx, "8 GB"));
    assert_eq!(typed(&run, cx), "-XX:+UseSerialGC");
    assert!(run.asked().is_empty(), "nobody has set anything");
    // Asked of what is recommended now.
    for _ in 0..12 {
        run.press(cx, "tab");
        if run.has_focus(cx, "메모리") {
            break;
        }
    }
    run.press(cx, "right");
    run.press(cx, "left");
    assert_eq!(run.asked(), ["memory lab Some(8704)", "memory lab None"]);
    // What was set stays.
    run.press(cx, "right");
    run.click(cx, "JVM 옵션");
    run.input(cx, "-Da=b");
    run.asked();
    let mine = typed(&run, cx);
    recommend(&run, cx, 4096, "-XX:+UseG1GC");
    assert!(now(&run, cx, "8.5 GB"));
    assert_eq!(typed(&run, cx), mine);
    assert!(run.shows(cx, "추천 4 GB"));
}

#[gpui_kit::test]
fn what_is_typed_and_not_taken_yet_stays(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    run.click(cx, "JVM 옵션");
    run.input(cx, " \"-Da");
    let mine = typed(&run, cx);
    recommend(&run, cx, 8192, "-XX:+UseSerialGC");
    assert_eq!(typed(&run, cx), mine);
}

// The downloads

#[gpui_kit::test]
fn the_downloads_open_at_their_cancel_and_give_the_focus_back(cx: &mut TestAppContext) {
    let run = launch(cx, "down");
    for _ in 0..12 {
        run.press(cx, "tab");
        if run.has_focus(cx, "다운로드, 받는 중 38%") {
            break;
        }
    }
    run.press(cx, "enter");
    assert!(run.has_focus(cx, "모드 실험실 받기 취소"));
    run.press(cx, "escape");
    assert!(!run.shows(cx, "받는 파일 목록"));
    assert!(run.has_focus(cx, "다운로드, 받는 중 38%"));
}

/// Its page is gone, which is where it is stopped else, and every other server waits.
#[gpui_kit::test]
fn work_for_a_server_without_a_page_is_stopped_in_the_downloads(cx: &mut TestAppContext) {
    for (variant, said) in [("check", "확인하는 중"), ("start", "켜는 중")] {
        let run = launch(cx, variant);
        // While its page is there that has the button.
        run.click_id(cx, "downloads");
        assert!(run.shows(cx, "받는 파일이 없습니다"), "{variant}");
        run.press(cx, "escape");
        run.change(cx, |shown| {
            shown.doing.as_mut().unwrap().id = id("gone");
        });
        assert!(run.shows(cx, &format!("다운로드, {said}")), "{variant}");
        run.click_id(cx, "downloads");
        assert!(run.has_focus(cx, "취소"), "{variant}");
        run.asked();
        run.click_id(cx, "cancel-download");
        assert_eq!(run.asked(), ["cancel"], "{variant}");
    }
}

#[gpui_kit::test]
fn the_downloads_close_when_the_focus_leaves_them(cx: &mut TestAppContext) {
    let run = launch(cx, "down");
    run.click_id(cx, "downloads");
    assert!(run.shows(cx, "받는 파일 목록"));
    run.press(cx, "tab");
    assert!(!run.shows(cx, "받는 파일 목록"));
}

/// The button that had the focus goes with the download.
#[gpui_kit::test]
fn the_downloads_stay_open_when_one_is_done(cx: &mut TestAppContext) {
    let run = launch(cx, "down");
    run.click_id(cx, "downloads");
    run.change(cx, |shown| {
        shown.doing.as_mut().unwrap().step = Step::Preparing;
        shown.fetched = vec![id("lab")];
    });
    assert!(run.shows(cx, "받는 파일 목록"));
    assert!(run.shows(cx, "다운로드 완료"));
}

#[gpui_kit::test]
fn what_came_is_told_until_it_was_seen(cx: &mut TestAppContext) {
    let run = launch(cx, "fetched");
    assert!(run.shows(cx, "다운로드 완료"));
    run.click_id(cx, "downloads");
    assert!(run.shows(cx, "다운로드 완료"));
    run.press(cx, "escape");
    assert!(!run.shows(cx, "다운로드 완료"));
    run.click_id(cx, "downloads");
    assert!(run.shows(cx, "받는 파일이 없습니다"));
}

#[gpui_kit::test]
fn downloads_that_are_cut_off_have_a_bar(cx: &mut TestAppContext) {
    let broken = Demo::new("broken").shown().borrow().of[&id("lab")].clone();
    for (variant, is_cut) in [("home", false), ("40", true)] {
        let run = launch(cx, variant);
        run.change(cx, |shown| {
            let ids: Vec<Id> = shown.servers().map(|(id, ..)| id).collect();
            for id in ids {
                shown.of.insert(id, broken.clone());
            }
        });
        run.click_id(cx, "downloads");
        let has_bar = run.step(cx, |window, _| {
            let scale = window.scale_factor();
            let list = window.find("download-entries").bounds();
            window.painted_quads().iter().any(|quad| {
                let at = quad.bounds.map(|part| gpui_kit::px(part.0 / scale));
                quad.background == color::MUTE.into()
                    && at.left() >= list.right() - gpui_kit::px(16.)
                    && at.right() <= list.right()
                    && at.top() >= list.top()
                    && at.bottom() <= list.bottom()
            })
        });
        assert_eq!(has_bar, is_cut, "{variant}");
    }
}

#[gpui_kit::test]
fn what_did_not_come_is_told_in_the_downloads(cx: &mut TestAppContext) {
    for (variant, said) in [
        ("broken", "받다가 끊겼습니다"),
        ("disk", "디스크 공간이 모자랍니다"),
    ] {
        let run = launch(cx, variant);
        assert!(run.shows(cx, "다운로드, 받지 못함"));
        run.click_id(cx, "home");
        run.click_id(cx, "downloads");
        assert!(run.shows(cx, said), "{said}");
        // It leads to where the way on is.
        run.click(cx, &format!("모드 실험실, {said}"));
        assert_eq!(run.page(cx), Page::Server(id("lab")));
        assert!(!run.shows(cx, "받는 파일 목록"));
        // By the keyboard it goes on at the big button.
        run.click_id(cx, "home");
        run.click_id(cx, "downloads");
        run.press(cx, "tab");
        run.press(cx, "enter");
        assert_eq!(run.page(cx), Page::Server(id("lab")));
        assert!(run.has_focus(cx, "받고 플레이"));
    }
}

// The settings of the launcher

#[gpui_kit::test]
fn the_account_is_signed_in_and_out_in_the_settings(cx: &mut TestAppContext) {
    let run = launch(cx, "app");
    assert!(run.shows(cx, "oli_friend"));
    assert!(run.shows(cx, "마인크래프트의 공식 제품이 아닙니다"));
    run.click(cx, "로그아웃");
    assert!(run.shows(cx, "로그인하지 않음"));
    run.click(cx, "로그인");
    assert!(run.shows(cx, "브라우저에서 로그인하세요"));
    run.click(cx, "취소");
    assert!(run.shows(cx, "로그인하지 않음"));
    assert_eq!(run.asked(), ["sign out", "sign in", "account StopSignIn"]);
}

/// The same reasons with the same buttons as on the page of a server.
#[gpui_kit::test]
fn the_settings_say_why_nobody_is_signed_in(cx: &mut TestAppContext) {
    for (variant, said, buttons, asked) in [
        (
            "app-browser",
            "브라우저에서 로그인하세요",
            &["다시 열기", "취소"][..],
            "account OpenBrowser",
        ),
        (
            "app-loginfail",
            "로그인하지 못했습니다",
            &["로그인"],
            "sign in",
        ),
        (
            "app-notowned",
            "이 계정에는 자바 에디션이 없습니다. 게임을 산 계정으로 로그인하세요",
            &["다른 계정으로 로그인", "Game Pass"],
            "account OtherAccount",
        ),
        (
            "app-noname",
            "마인크래프트 닉네임을 먼저 정하세요",
            &["minecraft.net 열기"],
            "account OpenProfile",
        ),
        (
            "app-xbox",
            "Xbox에서 이 계정을 막았습니다",
            &["Xbox 열기"],
            "account OpenXbox",
        ),
        (
            "app-nonet",
            "인터넷이 안 돼 로그인을 확인할 수 없습니다",
            &["다시 시도"],
            "account Again",
        ),
    ] {
        let run = launch(cx, variant);
        let names = run.names(cx);
        for name in buttons.iter().chain([&said]) {
            assert!(names.iter().any(|one| one == name), "{variant}: {names:?}");
        }
        run.click(cx, buttons[0]);
        assert_eq!(run.asked(), [asked], "{variant}");
    }
    // Once the page was opened, signing in is next.
    let run = launch(cx, "app-noname");
    assert!(!run.names(cx).iter().any(|name| name == "로그인"));
    run.click(cx, "minecraft.net 열기");
    run.click(cx, "로그인");
    assert_eq!(run.asked(), ["account OpenProfile", "sign in"]);
}

#[gpui_kit::test]
fn nobody_signs_out_in_the_middle_of_a_game(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.click_id(cx, "settings");
    assert!(run.disabled(cx, "로그아웃"));
}

#[gpui_kit::test]
fn the_settings_tell_how_it_stands_with_a_newer_launcher(cx: &mut TestAppContext) {
    use mcsm_launcher::shown::{Bytes, Update};
    let run = launch(cx, "app");
    let far = |total| Bytes {
        done: 22 << 20,
        total,
        left: None,
    };
    let new = || "0.4.0".to_string();
    for (update, said, button) in [
        (Update::Newest, "가장 새 버전입니다", Some("지금 확인")),
        (
            Update::Looking,
            "새 버전이 있는지 확인하는 중",
            Some("지금 확인"),
        ),
        (
            Update::NotFound,
            "새 버전을 확인하지 못했습니다",
            Some("지금 확인"),
        ),
        (
            Update::New(new()),
            "새 버전 0.4.0이 나왔습니다",
            Some("업데이트"),
        ),
        (
            Update::Fetching(new(), far(0)),
            "업데이트 받는 중",
            Some("업데이트 취소"),
        ),
        (
            Update::Fetching(new(), far(55 << 20)),
            "22 / 55 MB",
            Some("업데이트 취소"),
        ),
        (Update::Fetched(new()), "곧 런처가 다시 켜집니다", None),
        (
            Update::Failed(new()),
            "업데이트를 받지 못했습니다",
            Some("다시 시도"),
        ),
        (Update::Done(new()), "버전 0.4.0", None),
    ] {
        run.change(cx, |shown| shown.update = update);
        let names = run.names(cx);
        assert!(names.iter().any(|name| name == said), "{said}: {names:?}");
        if let Some(button) = button {
            assert!(names.iter().any(|name| name == button), "{button}");
        }
    }
    // Nothing is said before anybody has looked.
    run.change(cx, |shown| shown.update = Update::Unknown);
    assert!(run.shows(cx, "지금 확인"));
    assert!(!run.shows(cx, "가장 새 버전입니다"));
    // It is not looked for twice at once.
    run.change(cx, |shown| shown.update = Update::Looking);
    assert!(run.disabled(cx, "지금 확인"));
    let playing = Demo::new("play").shown().borrow().playing.clone();
    run.change(cx, |shown| {
        (shown.update, shown.playing) = (Update::Fetched(new()), playing);
    });
    assert!(run.shows(cx, "게임이 끝나면 업데이트합니다"));
    assert!(!run.shows(cx, "업데이트 받는 중"));
    run.change(cx, |shown| shown.update = Update::Fetching(new(), far(0)));
    run.click(cx, "업데이트 취소");
    assert_eq!(run.asked(), ["stop update"]);
    // One that cannot update itself has the way to its setup. That it has to be is said
    // only where it is too old.
    run.change(cx, |shown| shown.update = Update::Never);
    assert!(run.shows(cx, "설치 파일 받기"));
    assert!(!run.shows(cx, "런처를 다시 설치해야 합니다"));
    for word in ["버전입니다", "업데이트", "지금 확인"] {
        assert!(!run.shows(cx, word), "{word}");
    }
}

// Without a window

const STAYS: &str = "게임하는 동안 런처가 시계 옆에 남습니다";

#[gpui_kit::test]
fn closing_the_window_ends_the_launcher_when_nothing_goes_on(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    // As Windows asks it.
    let window = run.window(cx);
    assert!(!VisualTestContext::from_window(window, cx).simulate_close());
    cx.run_until_parked();
    assert!(run.quits(cx));
    // Not only with the process, which still takes leave of the managers then.
    assert!(cx.read(|cx| cx.windows().is_empty()));
}

#[gpui_kit::test]
fn the_launcher_stays_with_a_game_tells_that_once_and_ends_with_it(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.close(cx);
    assert!(!run.quits(cx) && run.has_window(cx).is_none());
    assert!(*run.corner.there.borrow());
    assert_eq!(*run.corner.notices.borrow(), [STAYS]);
    // Back again, and away once more.
    cx.update(|cx| run.launcher.update(cx, |launcher, cx| launcher.show(cx)));
    cx.run_until_parked();
    assert!(run.has_window(cx).is_some() && !*run.corner.there.borrow());
    run.close(cx);
    assert_eq!(run.corner.notices.borrow().len(), 1);
    run.change(cx, |shown| shown.playing = None);
    assert!(run.quits(cx));
}

#[gpui_kit::test]
fn a_download_goes_on_without_a_window_and_tells_that_once(cx: &mut TestAppContext) {
    let run = launch(cx, "down");
    run.close(cx);
    assert!(!run.quits(cx));
    let said = "받는 동안 런처가 시계 옆에 남습니다";
    assert_eq!(*run.corner.notices.borrow(), [said]);
    // Nor again with the game that follows.
    let playing = Demo::new("play").shown().borrow().playing.clone();
    run.change(cx, |shown| (shown.doing, shown.playing) = (None, playing));
    assert_eq!(run.corner.notices.borrow().len(), 1);
}

/// A file that is taken in by hand, or what a cancelled download still writes.
#[gpui_kit::test]
fn the_launcher_stays_without_a_window_until_all_is_written(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    run.change(cx, |shown| shown.writes = 1);
    run.close(cx);
    assert!(!run.quits(cx) && run.has_window(cx).is_none());
    assert!(run.corner.notices.borrow().is_empty());
    run.change(cx, |shown| shown.writes = 0);
    assert!(run.quits(cx));
}

/// Something else may still go on, or be written, when a hidden game breaks.
#[gpui_kit::test]
fn how_a_hidden_game_ended_is_told_once_nothing_else_goes_on(cx: &mut TestAppContext) {
    for other in ["something written", "a download of another server"] {
        let run = launch(cx, "play");
        run.close(cx);
        let playing = run.desk.demo.shown().borrow().playing.clone();
        let played = playing.and_then(|playing| playing.id);
        let goes_on = |shown: &mut Shown| match other {
            "something written" => shown.writes = 1,
            _ => {
                let mut ids = shown.servers().map(|(id, ..)| id);
                let id = ids.find(|id| Some(id) != played.as_ref()).unwrap();
                drop(ids);
                shown.doing = Some(Doing {
                    id,
                    step: Step::Checking,
                    plays: false,
                    by_door: false,
                    slow: false,
                });
            }
        };
        run.change(cx, goes_on);
        let mut crash = Demo::new("crash").shown().borrow().clone();
        goes_on(&mut crash);
        run.change(cx, |shown| *shown = crash);
        assert!(!run.quits(cx) && run.has_window(cx).is_none(), "{other}");
        run.change(cx, |shown| (shown.writes, shown.doing) = (0, None));
        assert!(!run.quits(cx), "{other}");
        assert!(run.shows(cx, "게임이 오류로 끝났습니다"), "{other}");
    }
}

/// While a game runs every other line leads to it, which says nothing of what ended.
#[gpui_kit::test]
fn what_ended_well_beside_a_game_does_not_bring_the_window_back(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.close(cx);
    run.change(cx, |shown| {
        let played = shown.playing.as_ref().and_then(|one| one.id.clone());
        let mut ids = shown.servers().map(|(id, ..)| id);
        let id = ids.find(|id| Some(id) != played.as_ref()).unwrap();
        drop(ids);
        shown.doing = Some(Doing {
            id,
            step: Step::Checking,
            plays: false,
            by_door: false,
            slow: false,
        });
    });
    run.change(cx, |shown| shown.doing = None);
    run.change(cx, |shown| shown.playing = None);
    assert!(run.quits(cx) && run.has_window(cx).is_none());
}

/// The new version would be lost with the launcher.
#[gpui_kit::test]
fn after_a_game_the_launcher_stays_for_a_fetched_update(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.close(cx);
    // As `updates::attend` has it answered.
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, _| launcher.ask_for_updates(|| true));
    });
    run.change(cx, |shown| shown.playing = None);
    assert!(!run.quits(cx) && run.has_window(cx).is_none());
    assert!(*run.corner.there.borrow());
}

/// What the friend has to read brings the window back.
#[gpui_kit::test]
fn a_game_that_broke_brings_the_window_back(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.close(cx);
    let crash = Demo::new("crash").shown().borrow().clone();
    run.change(cx, |shown| *shown = crash);
    assert!(!run.quits(cx));
    assert!(run.has_window(cx).is_some());
    assert!(run.shows(cx, "게임이 오류로 끝났습니다"));
}

#[gpui_kit::test]
fn ending_the_launcher_in_a_game_is_asked_first(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.close(cx);
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.quit_requested(cx));
    });
    cx.run_until_parked();
    assert!(!run.quits(cx));
    assert!(run.shows(cx, "서버 접속이 끊깁니다. 끝낼까요?"));
    run.press(cx, "enter");
    assert!(!run.quits(cx), "Enter goes to [취소]");
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.quit_requested(cx));
    });
    cx.run_until_parked();
    run.wait(cx, 600);
    run.click(cx, "끝내기");
    assert!(run.quits(cx));
}

/// A game that goes to the address of the server itself loses nothing.
#[gpui_kit::test]
fn a_game_that_does_without_the_launcher_is_not_asked_about(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.change(cx, |shown| shown.playing.as_mut().unwrap().by_door = false);
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.quit_requested(cx));
    });
    cx.run_until_parked();
    assert!(run.quits(cx));
}

#[gpui_kit::test]
fn signing_in_brings_the_window_to_the_front(cx: &mut TestAppContext) {
    let run = launch(cx, "down");
    run.close(cx);
    run.desk
        .demo
        .tell("oli_friend로 로그인했습니다", true, None);
    cx.run_until_parked();
    assert!(run.has_window(cx).is_some());
    assert!(run.shows(cx, "oli_friend로 로그인했습니다"));
}

#[gpui_kit::test]
fn two_that_ask_for_the_window_get_one(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.close(cx);
    assert_eq!(cx.windows().len(), 0);
    // A second start of the launcher with a link asks twice.
    cx.update(|cx| {
        run.launcher.update(cx, |launcher, cx| {
            launcher.show(cx);
            launcher.show(cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
}

#[gpui_kit::test]
fn the_window_comes_back_with_the_server_that_has_something_to_tell(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.click(cx, "참나무 마을, 꺼짐");
    run.close(cx);
    let crash = Demo::new("crash").shown().borrow().clone();
    run.change(cx, |shown| *shown = crash);
    assert!(run.has_window(cx).is_some());
    assert_eq!(run.page(cx), Page::Server(id("lab")));
}

#[gpui_kit::test]
fn a_record_that_comes_late_opens_nothing_elsewhere(cx: &mut TestAppContext) {
    let run = launch(cx, "crash");
    run.desk.reads.send_replace(true);
    run.click(cx, "기록 보기");
    run.click(cx, "참나무 마을, 꺼짐");
    run.desk.reads.send_replace(false);
    cx.run_until_parked();
    assert!(!run.shows(cx, "게임 기록"));
}

#[gpui_kit::test]
fn a_list_that_could_not_be_read_is_told_above_home(cx: &mut TestAppContext) {
    let said = "서버 목록이 망가졌습니다. 초대 링크를 다시 눌러 주세요.";
    let run = launch(cx, "set-aside");
    assert!(run.shows(cx, said));
    assert!(run.shows(cx, "받은 초대 링크를 누르세요"));
    run.click_id(cx, "home-add");
    assert!(run.shows(cx, "초대 링크"));
    run.press(cx, "escape");
    // Also once there is a server again.
    run.change(cx, |shown| {
        *shown = Demo::new("home").shown().borrow().clone();
        shown.set_aside = true;
    });
    let top = |run: &Run, cx: &mut TestAppContext, name: &str| run.find(cx, name).bounds().top();
    assert!(top(&run, cx, said) < top(&run, cx, "서버"));
}

/// The words of the button are the same, and what it agrees to is not.
#[gpui_kit::test]
fn a_press_that_began_on_another_offer_is_no_answer(cx: &mut TestAppContext) {
    let run = launch(cx, "first");
    let at = run.find(cx, "받고 플레이").bounds().center();
    let window = run.window(cx);
    let none = gpui_kit::Modifiers::default();
    let left = gpui_kit::MouseButton::Left;
    let press = |run: &Run, cx: &mut TestAppContext, changes: bool| {
        VisualTestContext::from_window(window, cx).simulate_mouse_down(at, left, none);
        if changes {
            run.change(cx, |shown| {
                let of = shown.of.get_mut(&id("lab")).unwrap();
                let Files::Known(known) = &mut of.files else {
                    unreachable!()
                };
                Arc::make_mut(&mut known.plan).from_host = vec![[9; 64]];
            });
            run.wait(cx, 600);
        }
        run.step(cx, |_, _| ());
        VisualTestContext::from_window(window, cx).simulate_mouse_up(at, left, none);
        cx.run_until_parked();
    };
    press(&run, cx, true);
    assert!(run.shows(cx, "받고 플레이"));
    assert!(run.asked().is_empty());
    press(&run, cx, false);
    assert_eq!(run.asked(), ["press lab 받고 플레이"]);
}

/// Some have the same word at the same place: what is done is that of the press.
#[gpui_kit::test]
fn a_press_on_a_button_that_becomes_another_does_nothing(cx: &mut TestAppContext) {
    for (from, to, button) in [
        ("away", "updatefail", "다시 시도"),
        ("away", "blocked", "다시 시도"),
        ("browser", "check", "취소"),
        ("none-away", "none-updatefail", "다시 시도"),
    ] {
        let run = launch(cx, from);
        let at = run.find(cx, button).bounds().center();
        let window = run.window(cx);
        let none = gpui_kit::Modifiers::default();
        let left = gpui_kit::MouseButton::Left;
        VisualTestContext::from_window(window, cx).simulate_mouse_down(at, left, none);
        let then = Demo::new(to).shown().borrow().clone();
        run.change(cx, |shown| *shown = then);
        run.step(cx, |_, _| ());
        let now = run.find(cx, button).bounds();
        assert!(now.contains(&at), "{from}, {to}: it is at another place");
        VisualTestContext::from_window(window, cx).simulate_mouse_up(at, left, none);
        cx.run_until_parked();
        let asked = run.asked();
        assert!(asked.is_empty(), "{from}, {to}: {asked:?}");
    }
}

/// A manager that shows nothing hides no other that has something to say.
#[gpui_kit::test]
fn home_tells_the_failure_that_has_a_way_on_first(cx: &mut TestAppContext) {
    let run = launch(cx, "none-visible");
    run.change(cx, |shown| {
        let mut other = shown.managers[0].clone();
        (other.host, other.reach) = ([2; 32], Reach::Away);
        shown.managers.push(other);
    });
    assert!(run.shows(cx, "서버 주인의 PC에 연결할 수 없습니다"));
    run.click(cx, "다시 시도");
    assert_eq!(run.asked(), ["reach again 2"]);
}

#[gpui_kit::test]
fn a_window_that_could_not_be_made_can_be_asked_for_again(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    run.close(cx);
    cx.update(|cx| {
        run.launcher.update(cx, |launcher, cx| {
            launcher.window_failed(cx);
            launcher.show(cx);
        });
    });
    cx.run_until_parked();
    assert!(!run.quits(cx) && run.has_window(cx).is_some());
    // With nothing to stay for the launcher ends, as nobody could see it.
    run.change(cx, |shown| shown.playing = None);
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.window_failed(cx));
    });
    assert!(run.quits(cx));
}

#[gpui_kit::test]
fn without_an_icon_the_window_is_made_small_and_not_closed(cx: &mut TestAppContext) {
    for variant in ["down", "play"] {
        let run = launch(cx, variant);
        run.corner.takes.set(false);
        run.close(cx);
        assert!(!run.quits(cx) && run.has_window(cx).is_some(), "{variant}");
        assert_eq!(run.corner.small.get(), 1);
        // Once nothing goes on it is closed as ever.
        run.change(cx, |shown| (shown.doing, shown.playing) = (None, None));
        run.close(cx);
        assert!(run.quits(cx));
    }
}

#[gpui_kit::test]
fn the_downloads_say_whether_they_are_open(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    let expanded = |run: &Run, cx: &mut TestAppContext| {
        run.names(cx);
        run.step(cx, |window, _| {
            let tree = window.debug_a11y_tree_json().unwrap();
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            told_of(&tree, "다운로드").map(|aria| aria["expanded"].clone())
        })
    };
    assert_eq!(expanded(&run, cx), Some(false.into()));
    run.click_id(cx, "downloads");
    assert_eq!(expanded(&run, cx), Some(true.into()));
}

/// What is told of the part of this name.
fn told_of(value: &serde_json::Value, name: &str) -> Option<serde_json::Value> {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let own = map.get("aria").filter(|aria| aria["label"] == name);
            own.cloned()
                .or_else(|| map.values().find_map(|value| told_of(value, name)))
        }
        Value::Array(list) => list.iter().find_map(|value| told_of(value, name)),
        _ => None,
    }
}

/// The name is cut, and not what is said of it.
#[gpui_kit::test]
fn a_long_name_in_the_line_leaves_the_sentence_its_end(cx: &mut TestAppContext) {
    let run = launch(cx, "elsewhere-play");
    run.resize(cx, 940., 600.);
    run.change(cx, |shown| {
        shown.managers[0].servers[1].name = "참나무 마을 ".repeat(20);
    });
    let (line, end) = run.step(cx, |window, _| {
        let of = |id: &'static str| window.find(id).bounds();
        (of("line"), of("line-end"))
    });
    assert!(end.size.width > gpui_kit::px(40.));
    assert!(
        end.right() <= line.right() + gpui_kit::px(1.),
        "{end:?} {line:?}"
    );
}

/// The game was started, and nothing was drawn since.
#[gpui_kit::test]
fn the_question_at_the_end_knows_of_a_game_the_screen_does_not_show_yet(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    let playing = Demo::new("play").shown().borrow().playing.clone();
    run.desk.demo.change(|shown| shown.playing = playing);
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.quit_requested(cx));
    });
    assert!(!run.quits(cx));
    cx.run_until_parked();
    assert!(run.shows(cx, "서버 접속이 끊깁니다. 끝낼까요?"));
}

#[gpui_kit::test]
fn a_field_that_is_typed_in_is_filled_only_once_it_is_left(cx: &mut TestAppContext) {
    let run = launch(cx, "set");
    run.click(cx, "JVM 옵션");
    recommend(&run, cx, 4096, "-XX:+UseSerialGC");
    assert_eq!(typed(&run, cx), "-XX:+UseZGC");
    // The beginning of another option, and nothing of the friend's own yet.
    run.input(cx, " ");
    assert_eq!(typed(&run, cx), "-XX:+UseZGC ");
    run.press(cx, "tab");
    assert_eq!(typed(&run, cx), "-XX:+UseSerialGC");
    assert!(run.asked().is_empty());
    // What is their own stays.
    run.click(cx, "JVM 옵션");
    run.input(cx, " -Da=b");
    let mine = typed(&run, cx);
    recommend(&run, cx, 4096, "-XX:+UseG1GC");
    run.press(cx, "tab");
    assert_eq!(typed(&run, cx), mine);
}

// The friend's own

/// Files are dragged from Explorer onto what has this id, and let go there.
fn drop_on(run: &Run, cx: &mut TestAppContext, on: &'static str, names: &[&str]) {
    let paths = names.iter().map(|name| format!("X:/from/{name}").into());
    let paths = ExternalPaths(paths.collect());
    let position = run.step(cx, |window, cx| {
        let position = window.find(on).bounds().center();
        let entered = FileDropEvent::Entered { position, paths };
        window.dispatch_event(entered.to_platform_input(), cx);
        position
    });
    run.step(cx, |window, cx| {
        let submit = FileDropEvent::Submit { position };
        window.dispatch_event(submit.to_platform_input(), cx);
    });
}

/// How something is described to who does not see it.
fn describes(run: &Run, cx: &mut TestAppContext, text: &str) -> bool {
    run.names(cx);
    let tree = run.step(cx, |window, _| window.debug_a11y_tree_json().unwrap());
    tree.contains(text)
}

#[gpui_kit::test]
fn ones_own_stands_above_what_the_server_has_and_says_why_it_is_off(cx: &mut TestAppContext) {
    let run = launch(cx, "mine");
    run.resize(cx, 1100., 1400.);
    let names = run.names(cx);
    let at = |name: &str| names.iter().position(|one| one == name).expect(name);
    assert!(at("미니맵") < at("Mod Menu"));
    assert!(at("내가 넣은 것") < at("서버"));
    for reason in [
        "Forge용이라 쓸 수 없습니다",
        "서버에 이미 있습니다",
        "1.21.4용이라 켜지지 않을 수 있습니다",
        "25.2, 직접 넣음, 켜짐",
        "3.0.6, Modrinth, 꺼짐",
    ] {
        assert!(describes(&run, cx, reason), "{reason}");
    }
    assert!(run.disabled(cx, "옛날 지도 켜기"));
    run.click(cx, "미니맵 켜기");
    assert_eq!(run.asked(), ["turn mine 미니맵.jar false"]);
}

#[gpui_kit::test]
fn one_switch_turns_all_of_ones_own_off_and_none_of_the_servers(cx: &mut TestAppContext) {
    let run = launch(cx, "mine");
    run.resize(cx, 1100., 1400.);
    run.click(cx, "내가 넣은 것 모두 켜기");
    assert_eq!(run.asked(), ["turn all Mod false"]);
    assert!(run.disabled(cx, "미니맵 켜기"));
    assert!(!run.disabled(cx, "Mod Menu 켜기"));
    assert!(describes(&run, cx, "25.2, 직접 넣음, 꺼짐"));
    run.click(cx, "내가 넣은 것 모두 켜기");
    assert_eq!(run.asked(), ["turn all Mod true"]);
    assert!(!run.disabled(cx, "미니맵 켜기"));
}

#[gpui_kit::test]
fn a_file_is_taken_out_by_its_menu_and_comes_back(cx: &mut TestAppContext) {
    let run = launch(cx, "mine");
    run.resize(cx, 1100., 1400.);
    run.click(cx, "AppleSkin 메뉴");
    assert!(run.shows(cx, "Modrinth에서 보기"));
    run.click(cx, "빼기");
    assert_eq!(run.asked(), ["take out mine AppleSkin.jar"]);
    assert!(run.shows(cx, "AppleSkin을 뺐습니다"));
    assert!(!run.names(cx).iter().any(|name| name == "AppleSkin"));
    run.click(cx, "되돌리기");
    assert_eq!(run.asked(), ["take back"]);
    assert!(run.names(cx).iter().any(|name| name == "AppleSkin"));
    // One that Modrinth does not know has no page there.
    run.click(cx, "미니맵 메뉴");
    assert!(!run.shows(cx, "Modrinth에서 보기"));
}

#[gpui_kit::test]
fn the_keyboard_opens_the_menu_of_a_file(cx: &mut TestAppContext) {
    let run = launch(cx, "mine");
    for _ in 0..16 {
        run.press(cx, "tab");
        if run.has_focus(cx, "모드 목록") {
            break;
        }
    }
    run.press(cx, "home");
    run.press(cx, "shift-f10");
    assert!(run.shows(cx, "빼기"), "{:?}", run.names(cx));
}

/// What the keyboard or a click chose is a file and not a place: files that come before it
/// change nothing of what is acted on, and of one that is gone nothing is.
#[gpui_kit::test]
fn what_was_chosen_in_a_list_stays_the_very_file_when_the_lines_move(cx: &mut TestAppContext) {
    for chosen_by in ["the keyboard", "a click", "a button of it"] {
        let run = launch(cx, "mine");
        run.resize(cx, 1100., 1400.);
        if chosen_by == "a click" {
            run.click_id(cx, "mine-row-AppleSkin.jar#0.0");
        } else {
            for _ in 0..16 {
                run.press(cx, "tab");
                if run.has_focus(cx, "모드 목록") {
                    break;
                }
            }
            for key in ["home", "down", "down"] {
                run.press(cx, key);
            }
        }
        if chosen_by == "a button of it" {
            for _ in 0..4 {
                run.press(cx, "tab");
                if run.has_focus(cx, "AppleSkin 켜기") {
                    break;
                }
            }
        }
        // Lines come before it.
        run.change(cx, |shown| {
            let of = shown.of.values_mut().find(|of| !of.mine.files.is_empty());
            let files = &mut Arc::make_mut(&mut of.unwrap().mine).files;
            let mut early = files[0].clone();
            early.name = "early.jar".into();
            early.title = "early".into();
            early.at = At::new(Place::Mod, "early.jar");
            files.insert(0, early);
        });
        assert!(run.asked().is_empty(), "{chosen_by}");
        run.press(cx, "space");
        assert_eq!(run.asked(), ["turn mine AppleSkin.jar true"], "{chosen_by}");
        if chosen_by == "a button of it" {
            continue;
        }
        run.press(cx, "shift-f10");
        run.click(cx, "빼기");
        assert_eq!(run.asked(), ["take out mine AppleSkin.jar"], "{chosen_by}");
        // It is gone: nothing else has its place for the keys.
        run.press(cx, "space");
        run.press(cx, "shift-f10");
        assert!(run.asked().is_empty(), "{chosen_by}");
        assert!(!run.shows(cx, "빼기"), "{chosen_by}");
        // The arrows go on from where it was.
        run.press(cx, "down");
        run.press(cx, "shift-f10");
        assert!(run.shows(cx, "빼기"), "{chosen_by}");
    }
}

#[gpui_kit::test]
fn of_a_long_list_only_what_is_seen_is_drawn(cx: &mut TestAppContext) {
    let run = launch(cx, "mine-many");
    let lines = |names: &[String]| {
        let own = names.iter().filter(|name| name.ends_with(" 메뉴"));
        let servers = names.iter().filter(|name| name.starts_with("Mod "));
        (servers.count(), own.count())
    };
    let (servers, own) = lines(&run.names(cx));
    assert!(own > 3 && own < 60 && servers == 0, "{servers} {own}");
    for _ in 0..16 {
        run.press(cx, "tab");
        if run.has_focus(cx, "모드 목록") {
            break;
        }
    }
    run.press(cx, "end");
    let (servers, own) = lines(&run.names(cx));
    assert!(servers > 3 && servers < 30 && own == 0, "{servers} {own}");
}

#[gpui_kit::test]
fn files_that_are_let_go_over_the_list_are_put_in(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    drop_on(&run, cx, "contents-area", &["a.jar", "b.jar"]);
    assert_eq!(run.asked(), ["put mine lab Mod a.jar, b.jar"]);
    run.click(cx, "되돌리기");
    assert_eq!(run.asked(), ["take back"]);
}

#[gpui_kit::test]
fn files_are_put_in_by_the_window_for_them_too(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    run.click(cx, "리소스팩");
    run.click_id(cx, "put-files");
    assert!(run.shows(cx, "리소스팩 파일 넣기"));
    run.click(cx, "파일 고르기");
    cx.simulate_path_prompt_response(|options| {
        assert!(options.multiple && options.files && !options.directories);
        Some(vec!["X:/from/pack.zip".into()])
    });
    cx.run_until_parked();
    assert_eq!(run.asked(), ["put mine lab ResourcePack pack.zip"]);
    run.wait(cx, 1000);
    assert!(!run.shows(cx, "파일을 여기에 놓으세요"), "it is closed");
    run.click_id(cx, "put-files");
    drop_on(&run, cx, "put-zone", &["other.zip"]);
    assert_eq!(run.asked(), ["put mine lab ResourcePack other.zip"]);
}

#[gpui_kit::test]
fn after_an_error_the_first_button_plays_without_ones_own(cx: &mut TestAppContext) {
    let run = launch(cx, "mine-crash");
    run.click(cx, "내 모드 끄고 플레이");
    assert_eq!(run.asked(), ["act lab PlayWithout"]);
}

// Finding

#[gpui_kit::test]
fn only_what_fits_the_server_and_a_player_is_looked_for(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    run.click(cx, "모드 찾기");
    let query = run.desk.searched.lock().unwrap().last().cloned().unwrap();
    let What::Friends {
        place,
        loaders,
        game,
    } = query.what
    else {
        panic!("{:?}", query.what);
    };
    assert_eq!((place, &*game), (Place::Mod, "26.4.1"));
    assert!(loaders.contains(&"fabric") && !loaders.contains(&"forge"));
    assert!(run.shows(cx, "Xaero’s Minimap"));
    assert!(!run.shows(cx, "모드 목록"), "in place of the list");
}

#[gpui_kit::test]
fn finding_is_left_by_escape_and_by_its_head_back_to_its_button(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    for by_key in [true, false] {
        run.click(cx, "모드 찾기");
        assert!(run.shows(cx, "찾은 것"));
        match by_key {
            true => run.press(cx, "escape"),
            false => run.click(cx, "목록으로"),
        }
        assert!(run.shows(cx, "모드 목록"));
        assert!(run.has_focus(cx, "모드 찾기"), "{by_key}");
    }
}

#[gpui_kit::test]
fn what_was_found_is_put_in_and_marked(cx: &mut TestAppContext) {
    let run = launch(cx, "find");
    assert!(run.shows(cx, "Sodium 넣음"), "it is there");
    run.click(cx, "Xaero’s Minimap 넣기");
    assert_eq!(run.asked(), ["put found lab Mod Xaero’s Minimap"]);
    assert!(run.shows(cx, "Xaero’s Minimap 넣음"));
    run.click(cx, "되돌리기");
    assert!(run.shows(cx, "Xaero’s Minimap 넣기"));
}

#[gpui_kit::test]
fn while_one_is_put_in_no_other_is(cx: &mut TestAppContext) {
    let run = launch(cx, "find-adding");
    assert!(run.shows(cx, "Xaero’s Minimap 넣는 중"));
    assert!(run.disabled(cx, "AppleSkin 넣음") || run.disabled(cx, "AppleSkin 넣기"));
}

#[gpui_kit::test]
fn the_line_of_the_server_stays_over_the_finding(cx: &mut TestAppContext) {
    let run = launch(cx, "find-down");
    assert!(run.shows(cx, "찾은 것"));
    let names = run.names(cx);
    let at = |name: &str| names.iter().position(|one| one.contains(name));
    let (so_far, results) = (at("598 MB").expect("the progress"), at("찾은 것"));
    assert!(Some(so_far) < results, "it stands above what was found");
    run.click(cx, "취소");
    assert_eq!(run.asked(), ["act lab Cancel"]);
    assert!(!run.shows(cx, "598 MB"));
    assert!(run.shows(cx, "찾은 것"), "and the finding goes on");
}

#[gpui_kit::test]
fn a_search_that_fails_keeps_the_words_and_can_be_tried_again(cx: &mut TestAppContext) {
    let run = launch(cx, "find-fail");
    run.click(cx, "목록으로");
    run.click(cx, "모드 찾기");
    // The box has the focus from the start.
    run.input(cx, "map");
    run.wait(cx, 1000);
    assert!(run.shows(cx, "Modrinth에 연결할 수 없습니다"));
    let before = run.desk.searched.lock().unwrap().len();
    run.click(cx, "다시 시도");
    let searched = run.desk.searched.lock().unwrap().clone();
    assert_eq!(searched.len(), before + 1);
    assert_eq!(searched.last().unwrap().text, "map");
}

#[gpui_kit::test]
fn finding_ends_with_the_page_and_nothing_found_is_said(cx: &mut TestAppContext) {
    let run = launch(cx, "find-none");
    assert!(run.shows(cx, "맞는 것이 없습니다"));
    run.click(cx, "참나무 마을, 꺼짐");
    run.click(cx, "모드 실험실, 켜짐");
    assert!(!run.shows(cx, "맞는 것이 없습니다"));
    assert!(run.shows(cx, "리소스팩 목록"), "as it was in the other");
}

#[gpui_kit::test]
fn what_came_from_curseforge_is_offered_once_and_again_after_it_is_taken_back(
    cx: &mut TestAppContext,
) {
    let run = launch(cx, "find-came");
    let take = "BossArena-26.4.1-3.2.jar 넣기";
    run.click(cx, take);
    let put = "put mine lab Mod BossArena-26.4.1-3.2.jar";
    assert_eq!(run.asked(), [put]);
    assert!(!run.names(cx).iter().any(|name| name == take));
    run.click(cx, "되돌리기");
    assert_eq!(run.asked(), ["take back"]);
    assert!(run.names(cx).iter().any(|name| name == take));
}

#[gpui_kit::test]
fn curseforge_opens_its_page_and_waits_for_a_file(cx: &mut TestAppContext) {
    let run = launch(cx, "find-web");
    assert!(!run.shows(cx, "받은 파일을 기다리는 중"));
    run.click(cx, "CurseForge 열기");
    let page = "https://www.curseforge.com/minecraft/search?class=mc-mods";
    assert_eq!(cx.opened_url().as_deref(), Some(page));
    assert!(run.shows(cx, "받은 파일을 기다리는 중"));
}

#[gpui_kit::test]
fn nothing_can_be_found_for_a_server_nobody_tells_of(cx: &mut TestAppContext) {
    let run = launch(cx, "away");
    run.change(cx, |shown| shown.managers[0].servers[0].card = None);
    assert!(run.disabled(cx, "모드 찾기"));
}

/// Its reason is that of the line.
#[gpui_kit::test]
fn why_nothing_can_be_found_is_what_the_line_says(cx: &mut TestAppContext) {
    for (variant, why) in [
        ("away", "서버 주인의 PC에 연결할 수 없습니다"),
        ("offline", "인터넷에 연결되어 있지 않습니다"),
        (
            "link",
            "이 링크는 더 쓸 수 없습니다. 서버 주인에게 새 링크를 받으세요",
        ),
        ("update", "런처를 업데이트해야 합니다"),
    ] {
        let run = launch(cx, variant);
        run.names(cx);
        let tree = run.step(cx, |window, _| window.debug_a11y_tree_json().unwrap());
        let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
        let find = told_of(&tree, "모드 찾기")
            .expect("it is there")
            .to_string();
        assert!(find.contains(why), "{variant}: {find}");
    }
}

/// The browser can put it into any folder.
#[gpui_kit::test]
fn a_file_of_curseforge_can_be_picked_while_and_after_it_is_waited_for(cx: &mut TestAppContext) {
    let missing = "받은 파일을 찾을 수 없습니다";
    let run = launch(cx, "find-web");
    assert!(!run.shows(cx, "파일 고르기"));
    run.click(cx, "CurseForge 열기");
    assert!(run.shows(cx, "파일 고르기") && !run.shows(cx, missing));
    // After half an hour the waiting ends.
    run.wait(cx, 30 * 60 * 1000 + 1000);
    assert!(!run.shows(cx, "받은 파일을 기다리는 중"));
    assert!(run.shows(cx, missing));

    let run = launch(cx, "find-missing");
    assert!(run.shows(cx, missing));
    run.click(cx, "파일 고르기");
    cx.simulate_path_prompt_response(|_| Some(vec!["D:/other/boss.jar".into()]));
    cx.run_until_parked();
    assert_eq!(run.asked(), ["put mine lab Mod boss.jar"]);
    assert!(!run.shows(cx, missing), "it is there now");
    let run = launch(cx, "find-came");
    run.wait(cx, 30 * 60 * 1000 + 1000);
    assert!(!run.shows(cx, missing), "something came");
}

#[gpui_kit::test]
fn a_card_does_not_come_back_before_its_file_is_taken_out(cx: &mut TestAppContext) {
    let run = launch(cx, "find-came");
    let take = "BossArena-26.4.1-3.2.jar 넣기";
    run.click(cx, take);
    *run.desk.stays.lock().unwrap() = true;
    run.click(cx, "되돌리기");
    assert!(run.asked().contains(&"take back".to_string()));
    assert!(!run.names(cx).iter().any(|name| name == take));
}

#[gpui_kit::test]
fn two_files_of_one_name_are_two_lines(cx: &mut TestAppContext) {
    let run = launch(cx, "mine-only");
    run.change(cx, |shown| {
        let mine = &mut shown.of.get_mut(&id("lab")).unwrap().mine;
        let files = &mut Arc::make_mut(mine).files;
        files.truncate(1);
        let mut twin = files[0].clone();
        (twin.title, twin.on) = ("다른 하나".into(), false);
        files.push(twin);
    });
    let names = run.names(cx);
    for name in ["미니맵 켜기", "다른 하나 켜기"] {
        assert_eq!(names.iter().filter(|one| *one == name).count(), 1, "{name}");
    }
}

fn open(run: &Run, cx: &mut TestAppContext, page: Page) {
    cx.update(|cx| {
        run.launcher
            .update(cx, |launcher, cx| launcher.open(page, cx))
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_settings_show_the_folder_of_the_launcher_and_open_it(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    let place = r"D:\games\oli launcher";
    run.change(cx, |shown| shown.place = PathBuf::from(place));
    open(&run, cx, Page::Settings);
    run.asked();
    assert!(run.shows(cx, place));
    run.click(cx, "설치 위치 열기");
    assert_eq!(run.asked(), ["open place"]);
}

#[gpui_kit::test]
fn only_a_page_that_is_seen_is_told_to_the_desk(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    open(&run, cx, Page::Server(id("oak")));
    open(&run, cx, Page::Server(id("lab")));
    run.looked();
    open(&run, cx, Page::Home);
    assert_eq!(run.looked(), ["leave false"]);
    open(&run, cx, Page::Settings);
    assert_eq!(run.looked(), Vec::<String>::new(), "nothing was seen");
    open(&run, cx, Page::Server(id("oak")));
    assert_eq!(run.looked(), ["look oak"]);
    // To the notification area, and nothing is seen.
    run.close(cx);
    assert_eq!(run.looked(), ["leave true"]);
    open(&run, cx, Page::Server(id("lab")));
    assert_eq!(run.looked(), Vec::<String>::new(), "there is no window");
    // And back, to the page that was left in front.
    cx.update(|cx| run.launcher.update(cx, |launcher, cx| launcher.show(cx)));
    cx.run_until_parked();
    assert_eq!(run.looked(), ["look lab"]);
}

#[gpui_kit::test]
fn a_window_that_can_only_be_made_small_is_left_until_it_is_back(cx: &mut TestAppContext) {
    let run = launch(cx, "play");
    open(&run, cx, Page::Server(id("lab")));
    run.looked();
    run.corner.takes.set(false);
    run.close(cx);
    assert_eq!(run.corner.small.get(), 1);
    assert_eq!(run.looked(), ["leave false"]);
    // As Windows does with one that is small, and brought back.
    VisualTestContext::from_window(run.window(cx), cx).deactivate_window();
    run.activate(cx);
    assert_eq!(run.looked(), ["look lab"]);
}
