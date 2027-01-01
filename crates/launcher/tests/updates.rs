//! The launcher's own update, from a server on this computer: what it looks for, when
//! it fetches, and when it ends for a new version. No real release is asked.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use aws_lc_rs::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair as _},
};
use gpui_kit::{
    AppContext as _, Entity, TestAppContext,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    handover::Origin,
    http::Http,
    layout::Item,
    paths::Paths,
    update::{App, Feed, LAUNCHER, MANAGER, Places, Release, Version, manifest_of},
};
use mcsm_launcher::{
    app::{Desktop, Launcher, NoDesktop, Page, Tab, open_window},
    backend::Reach,
    demo::Demo,
    desk::Desk as _,
    paths::APP_ID,
    shown::{Bytes, Doing, Id, Login, Playing, Shown, Step, Update},
    updates::{self, Came, Updater, attend, holds, installed},
    work::Updates as _,
};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NEW: &[u8] = b"the new launcher";
const LONG: Duration = Duration::from_secs(20);

fn version(text: &str) -> Version {
    text.parse().unwrap()
}

fn key() -> Ed25519KeyPair {
    let made = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    Ed25519KeyPair::from_pkcs8(made.as_ref()).unwrap()
}

/// A release page on this computer, and an installed launcher that asks it.
struct Site {
    runtime: tokio::runtime::Runtime,
    server: MockServer,
    key: Ed25519KeyPair,
    dir: TempDir,
}

impl Site {
    fn new() -> Site {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let server = runtime.block_on(MockServer::start());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.exe"), "old").unwrap();
        Site {
            runtime,
            server,
            key: key(),
            dir,
        }
    }

    fn places(&self) -> Places {
        Places::of(&self.dir.path().join("app.exe"))
    }

    fn new_exe(&self) -> PathBuf {
        self.dir.path().join("app.exe.update-new")
    }

    fn updater(&self, origin: Origin) -> Arc<Updater> {
        let public = self.key.public_key().as_ref().try_into().unwrap();
        let feed = Feed::new(&self.server.uri(), public).for_app(LAUNCHER);
        let paths = Paths::with_roots(&self.dir.path().join("home"), self.dir.path());
        let http = Http::named(&paths, APP_ID, env!("CARGO_PKG_VERSION"))
            .unwrap()
            .with_retry_delays([Duration::ZERO; 3]);
        let handle = self.runtime.handle().clone();
        Updater::new(feed, http, self.places(), version("1.0.0"), origin, handle)
    }

    fn put(&self, at: &str, body: &[u8]) {
        let mock = Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body));
        self.runtime.block_on(mock.mount(&self.server));
    }

    fn offer(&self, app: App, manifest: &[u8], signature: &[u8]) {
        self.put(&format!("/latest/download/{}", app.manifest), manifest);
        self.put(&format!("/latest/download/{}", app.signature), signature);
    }

    fn release(&self, of: &str, exe: &[u8]) {
        let manifest = manifest_of(LAUNCHER, version(of), NEW);
        self.offer(LAUNCHER, &manifest, self.key.sign(&manifest).as_ref());
        self.put(&format!("/download/v{of}/{}", LAUNCHER.exe), exe);
    }

    fn reset(&self) {
        self.runtime.block_on(self.server.reset());
    }

    /// What was asked for, by path.
    fn asked(&self) -> Vec<String> {
        let asked = self.runtime.block_on(self.server.received_requests());
        let asked = asked.unwrap_or_default();
        asked.iter().map(|one| one.url.path().to_string()).collect()
    }

    fn asked_for_the_exe(&self) -> bool {
        self.asked().iter().any(|at| at.ends_with(LAUNCHER.exe))
    }

    /// How often the manifest was asked for.
    fn looked(&self) -> usize {
        let asked = self.asked();
        let manifest = asked.iter().filter(|at| at.ends_with(LAUNCHER.manifest));
        manifest.count()
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("app.exe"))
            .collect();
        names.sort();
        names
    }
}

fn now(updater: &Updater) -> Update {
    updater.state().borrow().clone()
}

/// Waits until `done`, which the tasks of the updater bring about.
fn until(what: &str, done: impl Fn() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < LONG, "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Time for what should not happen to happen.
fn a_while() {
    std::thread::sleep(Duration::from_millis(300));
}

/// Wherever the friend had it put: the one folder is what its own entry says.
#[test]
fn only_the_launcher_its_setup_put_there_updates_itself() {
    for one in [
        Path::new(r"C:\Users\someone\AppData\Local\oli-launcher"),
        Path::new(r"D:\게임 폴더\oli launcher"),
        Path::new(r"C:\Program Files\oli launcher"),
    ] {
        let exe = one.join("app").join("oli-launcher.exe");
        assert_eq!(installed(&exe, Some(one)), Some(Places::of(&exe)));
        let shouted = PathBuf::from(exe.to_string_lossy().to_uppercase());
        assert!(installed(&shouted, Some(one)).is_some());
        // A build, and a trial setup, have no such entry.
        assert_eq!(installed(&exe, None), None);
        for elsewhere in [
            Path::new(r"D:\project\target\release\mcsm-launcher.exe").to_path_buf(),
            one.join("oli-launcher.exe"),
            one.join("app").join("other.exe"),
            one.join("app").join("sub").join("oli-launcher.exe"),
            one.join("games").join("app").join("oli-launcher.exe"),
        ] {
            assert_eq!(installed(&elsewhere, Some(one)), None, "{elsewhere:?}");
        }
    }
}

#[test]
fn it_looks_at_its_start_and_again_later_and_fetches_nothing() {
    let site = Site::new();
    site.release("1.2.0", NEW);
    let updater = site.updater(Origin::User);
    // Before anybody has looked it is not known.
    assert_eq!(now(&updater), Update::Unknown);
    updater.follow(Duration::from_millis(100));
    until("it is there", || {
        now(&updater) == Update::New("1.2.0".into())
    });
    until("it looks again", || site.looked() >= 3);
    assert!(!site.asked_for_the_exe());
    assert!(!updater.waits());
    assert_eq!(site.names(), ["app.exe"]);
    updater.close();
    a_while();
    let looked = site.looked();
    a_while();
    assert_eq!(site.looked(), looked, "it goes on looking after its end");
}

#[test]
fn a_new_version_is_fetched_only_when_asked_and_then_waits() {
    let site = Site::new();
    site.release("1.2.0", NEW);
    let updater = site.updater(Origin::User);
    updater.look();
    until("it is there", || {
        now(&updater) == Update::New("1.2.0".into())
    });
    a_while();
    assert!(!site.asked_for_the_exe());

    updater.fetch();
    until("it is fetched", || updater.waits());
    assert_eq!(now(&updater), Update::Fetched("1.2.0".into()));
    assert_eq!(std::fs::read(site.new_exe()).unwrap(), NEW);
    assert_eq!(std::fs::read(site.places().exe()).unwrap(), b"old");
    // Looking and pressing again change nothing now.
    let asked = site.asked().len();
    updater.look();
    updater.fetch();
    a_while();
    assert_eq!(site.asked().len(), asked);
    assert!(updater.waits());
}

#[test]
fn pressed_before_anything_was_found_it_looks_and_fetches() {
    let site = Site::new();
    site.release("1.2.0", NEW);
    let updater = site.updater(Origin::User);
    updater.fetch();
    until("it is fetched", || updater.waits());
    assert_eq!(now(&updater), Update::Fetched("1.2.0".into()));
}

#[test]
fn pressed_with_nothing_newer_there_is_nothing_to_fetch() {
    for of in ["1.0.0", "0.9.0"] {
        let site = Site::new();
        site.release(of, NEW);
        let updater = site.updater(Origin::User);
        updater.fetch();
        until("it has looked", || now(&updater) == Update::Newest);
        a_while();
        assert!(!site.asked_for_the_exe());
        assert!(!updater.waits(), "{of}");
    }
}

#[test]
fn only_a_release_of_the_launcher_by_the_maker_is_found() {
    for forged in ["a manifest of the manager", "another key", "changed"] {
        let site = Site::new();
        let app = if forged == "a manifest of the manager" {
            MANAGER
        } else {
            LAUNCHER
        };
        let mut manifest = manifest_of(app, version("9.0.0"), NEW);
        let signature = if forged == "another key" {
            key().sign(&manifest).as_ref().to_vec()
        } else {
            site.key.sign(&manifest).as_ref().to_vec()
        };
        if forged == "changed" {
            manifest.push(b' ');
        }
        site.offer(LAUNCHER, &manifest, &signature);
        site.put(&format!("/download/v9.0.0/{}", LAUNCHER.exe), NEW);
        let updater = site.updater(Origin::User);
        updater.follow(Duration::from_secs(3600));
        until("it has looked", || site.looked() == 1);
        a_while();
        // Nothing is said of a look nobody asked for, nor that this is the newest.
        assert_eq!(now(&updater), Update::Unknown, "{forged}");
        // One the friend asked for, by either button, is said to have failed.
        updater.look();
        until("it says so", || now(&updater) == Update::NotFound);
        updater.fetch();
        until("it has looked again", || site.looked() == 3);
        a_while();
        // Nothing was fetched: it is the look that did not work, and that is said.
        assert_eq!(now(&updater), Update::NotFound, "{forged}");
        assert!(!site.asked_for_the_exe(), "{forged}");
        assert!(!updater.waits(), "{forged}");
        updater.close();
    }
}

#[test]
fn a_download_that_breaks_leaves_nothing_and_can_be_tried_again() {
    for wrong in [Some(b"another exe than".as_slice()), None] {
        let site = Site::new();
        site.release("1.2.0", wrong.unwrap_or(NEW));
        if wrong.is_none() {
            // Listed, and not there.
            site.reset();
            let manifest = manifest_of(LAUNCHER, version("1.2.0"), NEW);
            site.offer(LAUNCHER, &manifest, site.key.sign(&manifest).as_ref());
        }
        let updater = site.updater(Origin::User);
        updater.fetch();
        until("it says so", || {
            now(&updater) == Update::Failed("1.2.0".into())
        });
        assert!(!updater.waits());
        assert_eq!(site.names(), ["app.exe"]);

        site.reset();
        site.release("1.2.0", NEW);
        updater.fetch();
        until("it is fetched", || updater.waits());
    }
}

#[test]
fn a_new_exe_that_cannot_be_written_beside_the_old_one_is_a_failure() {
    let site = Site::new();
    site.release("1.2.0", NEW);
    std::fs::create_dir(site.new_exe()).unwrap();
    std::fs::write(site.new_exe().join("kept"), "").unwrap();
    let updater = site.updater(Origin::User);
    updater.fetch();
    until("it says so", || {
        now(&updater) == Update::Failed("1.2.0".into())
    });
    assert!(!updater.waits());
    assert_eq!(std::fs::read(site.places().exe()).unwrap(), b"old");
}

/// A release whose exe takes too long.
fn slow() -> Site {
    let site = Site::new();
    let manifest = manifest_of(LAUNCHER, version("1.2.0"), NEW);
    site.offer(LAUNCHER, &manifest, site.key.sign(&manifest).as_ref());
    let slow = Mock::given(method("GET"))
        .and(path(format!("/download/v1.2.0/{}", LAUNCHER.exe)))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(NEW)
                .set_delay(LONG),
        );
    site.runtime.block_on(slow.mount(&site.server));
    site
}

#[test]
fn while_it_is_looked_for_that_is_told_and_what_was_found_stays() {
    let site = Site::new();
    let manifest = manifest_of(LAUNCHER, version("1.0.0"), NEW);
    let late = Mock::given(method("GET"))
        .and(path(format!("/latest/download/{}", LAUNCHER.manifest)))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(manifest.clone())
                .set_delay(Duration::from_millis(300)),
        );
    site.runtime.block_on(late.mount(&site.server));
    let signed = site.key.sign(&manifest);
    let at = format!("/latest/download/{}", LAUNCHER.signature);
    site.put(&at, signed.as_ref());
    let updater = site.updater(Origin::User);
    updater.look();
    assert_eq!(now(&updater), Update::Looking);
    until("it has looked", || now(&updater) == Update::Newest);

    site.reset();
    site.release("1.2.0", NEW);
    updater.look();
    let new = Update::New("1.2.0".into());
    until("it is there", || now(&updater) == new);
    // The next look, of which nobody is told, takes nothing away while it goes on.
    site.reset();
    let late = Mock::given(method("GET")).respond_with(ResponseTemplate::new(200).set_delay(LONG));
    site.runtime.block_on(late.mount(&site.server));
    updater.follow(Duration::from_secs(3600));
    until("it looks again", || !site.asked().is_empty());
    assert_eq!(now(&updater), new);
    updater.close();
}

/// The first look is still under way when the friend presses [업데이트], gives that up
/// and looks anew: what the first one finds then is not the answer to the second.
#[test]
fn an_older_look_does_not_answer_for_a_newer_one() {
    let site = Site::new();
    let offer = |of: &str, after: u64, first: bool| {
        let manifest = manifest_of(LAUNCHER, version(of), NEW);
        let signed = site.key.sign(&manifest);
        for (name, body) in [
            (LAUNCHER.manifest, manifest.clone()),
            (LAUNCHER.signature, signed.as_ref().to_vec()),
        ] {
            let after = match name == LAUNCHER.manifest {
                true => Duration::from_millis(after),
                false => Duration::ZERO,
            };
            let answer = ResponseTemplate::new(200)
                .set_body_bytes(body)
                .set_delay(after);
            let mock = Mock::given(method("GET"))
                .and(path(format!("/latest/download/{name}")))
                .respond_with(answer);
            // The first answer goes to who asks first, and only to them.
            let mock = match first {
                true => mock.up_to_n_times(1).with_priority(1),
                false => mock.with_priority(2),
            };
            site.runtime.block_on(mock.mount(&site.server));
        }
    };
    offer("1.0.0", 400, true);
    offer("1.2.0", 1200, false);
    let updater = site.updater(Origin::User);
    updater.look();
    until("it is asked", || site.looked() == 1);
    updater.fetch();
    until("it is asked again", || site.looked() == 2);
    updater.stop();
    updater.look();
    until("the newer look is answered", || {
        now(&updater) == Update::New("1.2.0".into())
    });
    updater.close();
}

#[test]
fn an_update_can_be_given_up_and_had_again() {
    let site = slow();
    let updater = site.updater(Origin::User);
    updater.fetch();
    until("it is asked for", || site.asked_for_the_exe());
    let nothing = Bytes {
        total: NEW.len() as u64,
        ..Bytes::default()
    };
    assert_eq!(now(&updater), Update::Fetching("1.2.0".into(), nothing));
    updater.stop();
    let new = Update::New("1.2.0".into());
    assert_eq!(now(&updater), new);
    until("nothing is left", || site.names() == ["app.exe"]);
    a_while();
    assert_eq!(now(&updater), new, "the end of it is not told");

    site.reset();
    site.release("1.2.0", NEW);
    updater.fetch();
    until("it is fetched", || updater.waits());
    // Also while it waits, but not once the launcher ends for it.
    updater.stop();
    assert!(!updater.waits());
    assert_eq!(now(&updater), new);
    updater.fetch();
    until("it is fetched", || updater.waits());
    updater.leave(&Page::Home);
    updater.stop();
    assert!(updater.waits());
}

#[test]
fn the_end_of_the_launcher_ends_the_download() {
    let site = slow();
    let updater = site.updater(Origin::User);
    updater.fetch();
    until("it is asked for", || site.asked_for_the_exe());
    updater.close();
    until("nothing is left", || site.names() == ["app.exe"]);
    assert!(!updater.waits());
}

#[test]
fn a_start_after_an_update_says_so_until_there_is_something_newer() {
    let site = Site::new();
    site.release("1.0.0", NEW);
    let updater = site.updater(Origin::Updated(1));
    assert_eq!(now(&updater), Update::Done("1.0.0".into()));
    updater.look();
    until("it has looked", || site.looked() == 1);
    a_while();
    assert_eq!(now(&updater), Update::Done("1.0.0".into()));
    site.reset();
    site.release("1.2.0", NEW);
    updater.look();
    until("it is there", || {
        now(&updater) == Update::New("1.2.0".into())
    });
}

#[test]
fn back_from_a_version_that_did_not_come_up_it_says_that_it_did_not_get_it() {
    let site = Site::new();
    site.release("1.2.0", NEW);
    let updater = site.updater(Origin::Failed);
    updater.follow(Duration::from_secs(3600));
    until("it says so", || {
        now(&updater) == Update::Failed("1.2.0".into())
    });
    updater.fetch();
    until("it is fetched", || updater.waits());
    updater.close();
}

#[test]
fn its_requests_name_the_launcher() {
    let site = Site::new();
    site.release("1.2.0", NEW);
    let updater = site.updater(Origin::User);
    updater.fetch();
    until("it is fetched", || updater.waits());
    let asked = site.runtime.block_on(site.server.received_requests());
    for one in asked.unwrap() {
        let agent = one.headers.get("user-agent").unwrap().to_str().unwrap();
        assert_eq!(agent, format!("oli-launcher/{}", env!("CARGO_PKG_VERSION")));
    }
}

/// The server manager's repository has none of them.
#[test]
fn new_versions_come_from_the_launchers_own_repository() {
    let release = Release::made_up(version("1.0.1"), NEW);
    assert_eq!(
        mcsm_launcher::updates::feed().page(&release),
        "https://github.com/duck-oli/oli-launcher/releases/tag/v1.0.1"
    );
}

/// Not the server manager's, which the workspace and with it the core have.
#[test]
fn the_version_that_runs_is_the_launchers_own() {
    let own = mcsm_launcher::updates::own_version();
    assert_eq!(own.to_string(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn the_launcher_of_the_releases_is_this_one() {
    assert_eq!(LAUNCHER.id, APP_ID);
}

fn id(host: u8, server: &str) -> Id {
    Id {
        host: [host; 32],
        server: server.into(),
    }
}

#[test]
fn the_page_in_front_is_handed_on_to_the_version_that_follows() {
    let server = Page::Server(id(0xab, "lab of \"friends\""));
    for page in [Page::Home, Page::Settings, server] {
        let passed = updates::passed_on(&page);
        // Also of the new version that could not be taken back, and tries itself.
        for how in [
            &["--updated", "7"][..],
            &["--update-failed"],
            &["--update-stuck"],
        ] {
            let args = how.iter().map(ToString::to_string);
            let came = Came::of(args.chain(passed.clone()));
            assert_eq!(came.back_to, Some(page.clone()), "{how:?} {passed:?}");
            // And so it goes on to the version before, where that is taken back late.
            assert_eq!(came.passed_back(), passed);
        }
    }
    assert!(Came::of(std::iter::empty()).passed_back().is_empty());
    let of = |args: &[&str]| Came::of(args.iter().map(ToString::to_string));
    assert_eq!(of(&[]).origin, Origin::User);
    assert!(of(&["--updated", "7"]).watched());
    assert!(!of(&["--update-failed"]).watched());
    assert_eq!(of(&["--update-failed"]).origin, Origin::Failed);
    let hex = "ab".repeat(32);
    for bad in [
        "nothing".to_string(),
        hex.to_string(),
        format!("{}:lab", &hex[2..]),
        format!("{}:lab", "zz".repeat(32)),
        format!("{}:lab", "é".repeat(32)),
    ] {
        let came = of(&["--updated", "7", "--at", &bad]);
        assert_eq!(came.back_to, None, "{bad}");
    }
    // Only what a version before passes on counts.
    assert_eq!(of(&["--at", "settings"]).back_to, None);
    // A name that no argument can hold is not passed on at all.
    assert!(updates::passed_on(&Page::Server(id(1, "a\0b"))).is_empty());
}

fn playing() -> Playing {
    Playing::default()
}

fn doing() -> Doing {
    Doing {
        id: id(1, "lab"),
        step: Step::Checking,
        plays: true,
        by_door: false,
        slow: false,
    }
}

#[test]
fn a_game_a_fitting_and_a_sign_in_hold_the_update() {
    let idle = Shown::default();
    assert!(!holds(&idle));
    let in_it = Shown {
        login: Login::In,
        ..idle.clone()
    };
    assert!(!holds(&in_it));
    let game = Shown {
        playing: Some(playing()),
        ..idle.clone()
    };
    let files = Shown {
        doing: Some(doing()),
        ..idle.clone()
    };
    let asking = Shown {
        login: Login::Asking,
        ..idle.clone()
    };
    let checking = Shown {
        login: Login::Checking,
        ..idle
    };
    for held in [game, files, asking, checking] {
        assert!(holds(&held), "{held:?}");
    }
}

struct Window {
    demo: Arc<Demo>,
    launcher: Entity<Launcher>,
}

/// The launcher over the demo, which `updater` belongs to.
fn launch(cx: &mut TestAppContext, updater: Arc<Updater>, came: Came) -> Window {
    launch_on(cx, Rc::new(NoDesktop { goes_on: false }), updater, came)
}

fn launch_on(
    cx: &mut TestAppContext,
    desktop: Rc<dyn Desktop>,
    updater: Arc<Updater>,
    came: Came,
) -> Window {
    launch_over(cx, Arc::new(Demo::new("home")), desktop, updater, came)
}

fn launch_over(
    cx: &mut TestAppContext,
    demo: Arc<Demo>,
    desktop: Rc<dyn Desktop>,
    updater: Arc<Updater>,
    came: Came,
) -> Window {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let desk = demo.clone();
    let launcher = cx.update(|cx| {
        let launcher = cx.new(|cx| Launcher::new(desk, desktop, cx));
        open_window(&launcher, cx);
        launcher.update(cx, |launcher, cx| {
            attend(launcher, cx, Some(updater), came);
        });
        launcher
    });
    cx.run_until_parked();
    Window { demo, launcher }
}

impl Window {
    fn quits(&self, cx: &mut TestAppContext) -> bool {
        cx.read(|cx| self.launcher.read(cx).quits())
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.launcher.read(cx).page().clone())
    }

    /// Lets time go by, in steps as the clock of the app does.
    fn wait(&self, cx: &mut TestAppContext, seconds: u64) {
        for _ in 0..seconds * 10 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }
    }

    fn a_server(&self) -> Id {
        let shown = self.demo.shown().borrow().clone();
        shown.servers().next().unwrap().0
    }
}

/// An updater that has fetched its new version and waits for its turn.
fn waiting(site: &Site) -> Arc<Updater> {
    site.release("1.2.0", NEW);
    let updater = site.updater(Origin::User);
    updater.fetch();
    until("it is fetched", || updater.waits());
    updater
}

#[gpui_kit::test]
fn it_ends_for_the_new_version_only_once_nothing_holds_it(cx: &mut TestAppContext) {
    let site = Site::new();
    let updater = waiting(&site);
    let window = launch(cx, updater.clone(), Came::of(std::iter::empty()));
    let server = window.a_server();
    cx.update(|cx| {
        window.launcher.update(cx, |launcher, cx| {
            launcher.open(Page::Server(server.clone()), cx);
        });
    });
    let holds: [fn(&mut Shown); 5] = [
        |shown| shown.writes = 1,
        |shown| shown.playing = Some(playing()),
        |shown| shown.doing = Some(doing()),
        |shown| shown.login = Login::Asking,
        |shown| shown.login = Login::Checking,
    ];
    for hold in holds {
        window.demo.change(|shown| {
            (shown.playing, shown.doing, shown.login) = (None, None, Login::In);
            shown.writes = 0;
            hold(shown);
        });
        window.wait(cx, 10);
        assert!(!window.quits(cx));
        assert!(updater.leaving().is_none());
    }
    // A moment without is not the end of it: a game may follow the files.
    window.demo.change(|shown| shown.login = Login::In);
    window.wait(cx, 1);
    window.demo.change(|shown| shown.playing = Some(playing()));
    window.wait(cx, 10);
    assert!(!window.quits(cx));

    window.demo.change(|shown| shown.playing = None);
    window.wait(cx, 5);
    assert!(window.quits(cx));
    let leaving = updater.leaving().expect("it is armed");
    assert_eq!(leaving.places, site.places());
    assert_eq!(leaving.release, Release::made_up(version("1.2.0"), NEW));
    assert_eq!(leaving.passed_on, updates::passed_on(&Page::Server(server)));
}

/// What is typed there and not yet taken would be gone with the launcher.
#[gpui_kit::test]
fn options_that_are_typed_hold_the_update(cx: &mut TestAppContext) {
    let site = Site::new();
    let updater = waiting(&site);
    let demo = Arc::new(Demo::new("set"));
    let desktop = Rc::new(NoDesktop { goes_on: false });
    let window = launch_over(cx, demo, desktop, updater, Came::of(std::iter::empty()));
    window.demo.change(|shown| {
        shown.managers[0].reach = Reach::Outdated(mcsm_link::Who::Launcher);
        shown.update = Update::Fetched("1.2.0".into());
    });
    let server = window.a_server();
    cx.update(|cx| {
        window.launcher.update(cx, |launcher, cx| {
            launcher.open(Page::Server(server.clone()), cx);
            launcher.choose(Tab::Settings, cx);
        });
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| window.launcher.read(cx).window()).unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.activate_window();
        window.render_frame(cx);
        let field = window.find_by_label("JVM 옵션");
        window.click(field.path().last().unwrap().clone(), cx);
        window.press("end", cx);
        window.input(" -Da=b", cx);
    })
    .unwrap();

    window.wait(cx, 10);
    assert!(!window.quits(cx));
    // It says so in place of that it ends in a moment, and can be called off.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        for (text, is_there) in [
            ("입력한 내용이 저장되면 업데이트합니다", true),
            ("취소", true),
            ("곧 런처가 다시 켜집니다", false),
        ] {
            let found = window.try_find_by_label(text).is_some();
            assert_eq!(found, is_there, "{text}");
        }
    })
    .unwrap();

    // Once it is taken, the update goes on.
    cx.update_window(handle, |_, window, cx| window.press("enter", cx))
        .unwrap();
    window.wait(cx, 10);
    assert!(window.quits(cx));
    let jvm = window.demo.shown().borrow().of[&server].own.jvm.clone();
    assert!(jvm.is_some_and(|jvm| jvm.ends_with("-Da=b")));
}

/// A folder can be named beside its tile and in its heading.
#[gpui_kit::test]
fn a_name_that_is_written_holds_the_update(cx: &mut TestAppContext) {
    for part in ["folder-group-past", "home-group-group-past"] {
        let site = Site::new();
        let updater = waiting(&site);
        let demo = Arc::new(Demo::new("folders"));
        let desktop = Rc::new(NoDesktop { goes_on: false });
        let window = launch_over(cx, demo, desktop, updater, Came::of(std::iter::empty()));
        window.demo.change(|shown| {
            (shown.playing, shown.doing, shown.login) = (None, None, Login::In);
        });
        let handle = cx.read(|cx| window.launcher.read(cx).window()).unwrap();
        let step = |cx: &mut TestAppContext,
                    does: &dyn Fn(&mut gpui_kit::Window, &mut gpui_kit::App)| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                does(window, cx);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(cx, &|window, _| window.activate_window());
        step(cx, &|window, cx| window.click("home", cx));
        step(cx, &|window, cx| window.right_click(part, cx));
        step(cx, &|window, cx| window.click("menu-rename", cx));
        step(cx, &|window, cx| window.input("새 시즌", cx));
        window.wait(cx, 10);
        assert!(!window.quits(cx), "{part}");
        step(cx, &|window, cx| window.press("enter", cx));
        window.wait(cx, 1);
        assert!(!window.quits(cx), "{part}: it is counted anew");
        window.wait(cx, 10);
        assert!(window.quits(cx), "{part}");
        let folders = window.demo.shown().borrow().order.items.clone();
        let name = folders.iter().find_map(|item| match item {
            Item::Group(group) if group.id == "group-past" => Some(group.name.clone()),
            _ => None,
        });
        assert_eq!(name.as_deref(), Some("새 시즌"));
    }
}

/// It goes by itself, and holds the update no longer then.
#[gpui_kit::test]
fn a_way_back_that_a_notice_offers_holds_the_update(cx: &mut TestAppContext) {
    for has_way_back in [true, false] {
        let site = Site::new();
        let updater = waiting(&site);
        let window = launch(cx, updater, Came::of(std::iter::empty()));
        window.demo.change(|shown| {
            (shown.playing, shown.doing, shown.login) = (None, None, Login::In);
        });
        let handle = cx.read(|cx| window.launcher.read(cx).window()).unwrap();
        cx.update_window(handle, |_, window, cx| {
            let notice = mcsm_ui::toast("삭제했습니다");
            let notice = match has_way_back {
                true => notice.action("되돌리기", |_, _| {}),
                false => notice,
            };
            notice.show(window, cx);
        })
        .unwrap();
        window.wait(cx, 5);
        assert_eq!(window.quits(cx), !has_way_back);
        window.wait(cx, 5);
        assert!(window.quits(cx), "{has_way_back}");
    }
}

/// None of the looks sees it, and the quiet before it does not count.
#[gpui_kit::test]
fn what_begins_and_ends_between_two_looks_holds_the_update(cx: &mut TestAppContext) {
    for by_name in [true, false] {
        let site = Site::new();
        let updater = waiting(&site);
        let demo = Arc::new(Demo::new("folders"));
        let desktop = Rc::new(NoDesktop { goes_on: false });
        let window = launch_over(cx, demo, desktop, updater, Came::of(std::iter::empty()));
        window.demo.change(|shown| {
            (shown.playing, shown.doing, shown.login) = (None, None, Login::In);
        });
        let handle = cx.read(|cx| window.launcher.read(cx).window()).unwrap();
        let step = |cx: &mut TestAppContext,
                    does: &dyn Fn(&mut gpui_kit::Window, &mut gpui_kit::App)| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                does(window, cx);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(cx, &|window, _| window.activate_window());
        window.wait(cx, 1);
        if by_name {
            step(cx, &|window, cx| {
                window.right_click("folder-group-past", cx)
            });
            step(cx, &|window, cx| window.click("menu-rename", cx));
            step(cx, &|window, cx| window.input("새 시즌", cx));
            step(cx, &|window, cx| window.press("enter", cx));
        } else {
            step(cx, &|window, cx| {
                let notice = mcsm_ui::toast("삭제했습니다");
                notice.action("되돌리기", |_, _| {}).show(window, cx);
                mcsm_ui::toast("저장했습니다").show(window, cx);
            });
        }
        window.wait(cx, 1);
        assert!(!window.quits(cx), "{by_name}");
        window.wait(cx, 10);
        assert!(window.quits(cx), "{by_name}");
    }
}

/// The address being typed would be gone with the window.
#[gpui_kit::test]
fn an_open_window_of_a_link_holds_the_update(cx: &mut TestAppContext) {
    let site = Site::new();
    let updater = waiting(&site);
    let window = launch(cx, updater, Came::of(std::iter::empty()));
    window.demo.change(|shown| {
        shown.managers[0].reach = Reach::Outdated(mcsm_link::Who::Launcher);
        shown.update = Update::Fetched("1.2.0".into());
    });
    // On the page of its server, where the line of that manager is.
    let server = window.a_server();
    cx.update(|cx| {
        window
            .launcher
            .update(cx, |launcher, cx| launcher.open(Page::Server(server), cx));
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| window.launcher.read(cx).window()).unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.activate_window();
        window.render_frame(cx);
        window.click("add-server", cx);
    })
    .unwrap();
    cx.run_until_parked();
    window.wait(cx, 10);
    assert!(!window.quits(cx));
    // It says so in place of that it ends in a moment.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        for (text, is_there) in [
            ("창을 닫으면 업데이트합니다", true),
            ("곧 런처가 다시 켜집니다", false),
        ] {
            let found = window.try_find_by_label(text).is_some();
            assert_eq!(found, is_there, "{text}");
        }
    })
    .unwrap();
}

/// It has no window yet, and would be gone with this launcher.
#[gpui_kit::test]
fn a_link_from_outside_holds_the_update(cx: &mut TestAppContext) {
    let site = Site::new();
    let updater = waiting(&site);
    let window = launch(cx, updater, Came::of(std::iter::empty()));
    let invite = mcsm_link::Invite {
        host: [5; 32],
        secret: mcsm_link::Secret::new([5; 32]),
    };
    cx.update(|cx| {
        window
            .launcher
            .update(cx, |launcher, cx| launcher.take(invite, None, cx));
    });
    window.wait(cx, 10);
    assert!(!window.quits(cx));
}

#[gpui_kit::test]
fn nothing_is_left_for_without_a_new_version(cx: &mut TestAppContext) {
    let site = Site::new();
    site.release("1.2.0", NEW);
    let updater = site.updater(Origin::User);
    let window = launch(cx, updater.clone(), Came::of(std::iter::empty()));
    window.wait(cx, 10);
    assert!(!window.quits(cx));
    assert!(updater.leaving().is_none());
}

/// A notification area that takes the icon.
struct Corner;

impl Desktop for Corner {
    fn stay(&self) -> bool {
        true
    }

    fn leave(&self) {}

    fn notify(&self, _: &str) {}
}

/// The launcher is without a window then, and the new version has to get in all the same.
#[gpui_kit::test]
fn a_window_closed_in_a_game_does_not_lose_the_update(cx: &mut TestAppContext) {
    let site = Site::new();
    let updater = waiting(&site);
    let window = launch_on(
        cx,
        Rc::new(Corner),
        updater.clone(),
        Came::of(std::iter::empty()),
    );
    // What is shown of it lags: the updater has its new version already.
    window.demo.change(|shown| {
        shown.playing = Some(playing());
        shown.update = Update::Fetching("1.2.0".into(), Bytes::default());
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| window.launcher.read(cx).window()).unwrap();
    cx.update_window(handle, |_, handle, cx| {
        window
            .launcher
            .update(cx, |launcher, cx| launcher.close_requested(handle, cx));
    })
    .unwrap();
    cx.run_until_parked();
    window.demo.change(|shown| shown.playing = None);
    window.wait(cx, 1);
    assert!(!window.quits(cx), "it ends only for the new version");
    window.wait(cx, 5);
    assert!(window.quits(cx));
    assert!(updater.leaving().is_some(), "it is armed");
}

#[gpui_kit::test]
fn the_page_of_before_is_in_front_again(cx: &mut TestAppContext) {
    let site = Site::new();
    let settings = Came {
        origin: Origin::Updated(1),
        back_to: Some(Page::Settings),
    };
    let window = launch(cx, site.updater(Origin::User), settings);
    assert_eq!(window.page(cx), Page::Settings);

    let server = window.a_server();
    let came = Came {
        origin: Origin::Failed,
        back_to: Some(Page::Server(server.clone())),
    };
    let window = launch(cx, site.updater(Origin::User), came);
    assert_eq!(window.page(cx), Page::Server(server));

    // One that is gone meanwhile is not opened: it starts at home as it always does.
    let window = launch(cx, site.updater(Origin::User), Came::of(std::iter::empty()));
    assert_eq!(window.page(cx), Page::Home);
    let gone = Came {
        origin: Origin::Failed,
        back_to: Some(Page::Server(id(9, "gone"))),
    };
    let window = launch(cx, site.updater(Origin::User), gone);
    assert_eq!(window.page(cx), Page::Home);
}

/// The list of a manager may not be read to its end when the window opens.
#[gpui_kit::test]
fn a_server_that_is_still_being_read_is_waited_for(cx: &mut TestAppContext) {
    let site = Site::new();
    // What the list will have, and is not in the first.
    let whole = Demo::new("home").shown().borrow().clone();
    let (id, _, server) = whole.servers().last().unwrap();
    let server = server.clone();
    for then in ["comes", "is not in it", "comes to one who went elsewhere"] {
        let demo = Arc::new(Demo::new("home"));
        demo.change(|shown| {
            for manager in &mut shown.managers {
                manager.reach = Reach::Connecting;
                manager.servers.retain(|one| one.id != id.server);
            }
            shown.last = None;
        });
        let came = Came {
            origin: Origin::Failed,
            back_to: Some(Page::Server(id.clone())),
        };
        let window = launch_over(
            cx,
            demo,
            Rc::new(NoDesktop { goes_on: false }),
            site.updater(Origin::User),
            came,
        );
        let first = window.page(cx);
        assert_ne!(first, Page::Server(id.clone()));
        if then == "comes to one who went elsewhere" {
            cx.update(|cx| {
                window.launcher.update(cx, |launcher, cx| {
                    launcher.open(Page::Settings, cx);
                });
            });
        }
        window.demo.change(|shown| {
            let of = shown.managers.iter_mut().find(|one| one.host == id.host);
            let of = of.unwrap();
            of.reach = Reach::There { relayed: false };
            if then != "is not in it" {
                of.servers.push(server.clone());
            }
        });
        cx.run_until_parked();
        let want = match then {
            "comes" => Page::Server(id.clone()),
            "is not in it" => first,
            _ => Page::Settings,
        };
        assert_eq!(window.page(cx), want, "{then}");
    }
}

/// An update replaces the exe alone: the licenses of what is in it go beside it.
#[test]
fn the_licenses_beside_the_exe_are_those_of_the_exe_that_runs() {
    let site = Site::new();
    let beside = site.dir.path().join("THIRD-PARTY-NOTICES.txt");
    for before in [None, Some("those of the version before")] {
        if let Some(before) = before {
            std::fs::write(&beside, before).unwrap();
        }
        updates::keep_notices(&site.places());
        let kept = std::fs::read_to_string(&beside).unwrap();
        assert!(
            kept.starts_with("oli server manager, oli launcher: GPL-3.0-only"),
            "{kept:.60}"
        );
        assert!(kept.contains("\n  iroh 1.7.0: "), "iroh is not named");
    }
}
