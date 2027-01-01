//! The launcher's own update, done as the server manager does its own with what is
//! in `mcsm-core`: a new version is looked for at the start and once a day, fetched
//! only when the friend presses [업데이트], and put in place once the launcher can
//! end. It never ends for it while a game runs, files are fitted or a sign-in is
//! under way, nor while a window over the page is open. The page that was in front
//! is in front again afterwards.
//!
//! Only the launcher its setup has put in place does any of this, see [`installed`].

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use gpui_kit::{BackgroundExecutor, Context};
use mcsm_core::{
    handover::{Origin, STUCK, came_up_well},
    http::Http,
    update::{Feed, Places, Release, Version},
};
use tokio::{runtime::Handle, sync::watch, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::{
    app::{Launcher, Page},
    backend::Reach,
    line::waits_for,
    paths::APP_ID,
    place::{EXE, PROGRAM},
    shown::{Bytes, Id, Shown, Update},
    work::Updates,
};

/// How often a new version is looked for while the launcher runs.
pub const DAILY: Duration = Duration::from_secs(24 * 3600);
const NOTICES: &str = include_str!("../../../THIRD-PARTY-NOTICES.txt");
/// What says to the version that follows which page was in front.
const AT: &str = "--at";
const HOME: &str = "home";
const SETTINGS: &str = "settings";
/// How often it is seen whether the launcher can end for a new version, and how many
/// times in a row that has to be so: a game may follow the files at once.
const SEE: Duration = Duration::from_millis(500);
const QUIET: u32 = 4;
/// How often it is seen whether the window is there, and how long a new version may
/// take to open it. Well below what the version before waits.
const LOOK: Duration = Duration::from_millis(100);
const WINDOW_LIMIT: Duration = Duration::from_secs(30);
/// How far the download is is told no more often than this.
const TOLD: Duration = Duration::from_millis(100);

/// Where the launcher is, if it was put there by its setup: in `app` in the one folder
/// `one` that its own entry of the setup names, wherever that is. One that stands
/// somewhere else, such as a build, says nothing of updates.
pub fn installed(exe: &Path, one: Option<&Path>) -> Option<Places> {
    let there = one?.join(PROGRAM).join(EXE);
    let plain = |path: &Path| path.to_string_lossy().to_lowercase();
    (plain(exe) == plain(&there)).then(|| Places::of(exe))
}

/// [`installed`] of the exe that runs.
pub fn own_places() -> Option<Places> {
    let exe = std::env::current_exe().ok()?;
    installed(&exe, mcsm_core::installed::one_folder(&exe).as_deref())
}

/// The version that runs: the launcher's own, which is not the server manager's.
pub fn own_version() -> Version {
    // What cargo gives a release is three plain numbers.
    env!("CARGO_PKG_VERSION")
        .parse()
        .expect("a version of three numbers")
}

/// Where new versions of the launcher come from.
pub fn feed() -> Feed {
    // Never in what is shipped: it lets the environment say whom to believe.
    #[cfg(feature = "update-rehearsal")]
    if let (Ok(releases), Ok(key)) = (
        std::env::var("MCSM_UPDATE_FEED"),
        std::env::var("MCSM_UPDATE_KEY"),
    ) && let Ok(key) = std::fs::read(key).unwrap_or_default().try_into()
    {
        return Feed::new(&releases, key).for_app(mcsm_core::update::LAUNCHER);
    }
    Feed::launcher()
}

/// The licenses of what others made and is in the exe, which the setup puts beside
/// it. An update replaces the exe alone, so the one that runs writes its own there.
pub fn keep_notices(places: &Places) {
    let beside = places.exe().with_file_name("THIRD-PARTY-NOTICES.txt");
    let kept = std::fs::read(&beside).is_ok_and(|kept| kept == NOTICES.as_bytes());
    if !kept && let Err(error) = std::fs::write(&beside, NOTICES) {
        tracing::warn!(kind = ?error.kind(), "the licenses cannot be written");
    }
}

/// How this start of the launcher came about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Came {
    pub origin: Origin,
    /// The page that was in front before the version before ended for this one.
    pub back_to: Option<Page>,
}

impl Came {
    /// From the arguments of the start.
    pub fn of(args: impl IntoIterator<Item = String>) -> Came {
        let args: Vec<String> = args.into_iter().collect();
        let origin = Origin::of(args.iter().cloned());
        // Read only of a start that a version of the launcher made.
        let after = match origin {
            Origin::Updated(_) => 2,
            Origin::Failed => 1,
            // The new one that could not be taken back is as the user's own start,
            // and still has the page of before.
            Origin::User if args.first().is_some_and(|one| one == STUCK) => 1,
            Origin::User => args.len(),
        };
        let back_to = match args.get(after..) {
            Some([name, value, ..]) if name == AT => page_of(value),
            _ => None,
        };
        Came { origin, back_to }
    }

    /// The version before waits to hear how this one gets on, and takes over if it
    /// ends: nothing is to be shown that would keep it open.
    pub fn watched(&self) -> bool {
        matches!(self.origin, Origin::Updated(_))
    }

    /// What is passed on to the version before, where this start takes it back.
    pub fn passed_back(&self) -> Vec<String> {
        self.back_to.as_ref().map(passed_on).unwrap_or_default()
    }
}

/// What the version that follows is given, to have `page` in front again.
pub fn passed_on(page: &Page) -> Vec<String> {
    let value = match page {
        // Also: a version before 1.1.0, which can take over again, else goes to the server
        // that was played on last.
        Page::Home => HOME.to_string(),
        Page::Settings => SETTINGS.to_string(),
        Page::Server(id) => {
            // What a manager calls a server. No argument can hold some of it.
            if id.server.chars().any(char::is_control) {
                return Vec::new();
            }
            let host: String = id.host.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("{host}:{}", id.server)
        }
    };
    vec![AT.to_string(), value]
}

fn page_of(value: &str) -> Option<Page> {
    match value {
        HOME => return Some(Page::Home),
        SETTINGS => return Some(Page::Settings),
        _ => {}
    }
    let (hex, server) = value.split_once(':')?;
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut host = [0; 32];
    for (at, byte) in host.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(at * 2..at * 2 + 2)?, 16).ok()?;
    }
    Some(Page::Server(Id {
        host,
        server: server.to_string(),
    }))
}

/// Whether the launcher cannot end now: a game it has started runs, files are being
/// fitted or still written, or a sign-in is under way.
pub fn holds(shown: &Shown) -> bool {
    waits_for(shown).is_some()
}

/// What is to be put in place once the launcher is over.
#[derive(Debug, Clone)]
pub struct Leaving {
    pub places: Places,
    pub release: Release,
    /// What whichever version is started next is given.
    pub passed_on: Vec<String>,
}

/// What goes on for a new version. One at a time.
#[derive(Debug, Default)]
enum Busy {
    #[default]
    No,
    Looking,
    Fetching,
    /// It is beside the exe, and waits for the launcher to end.
    Fetched(Release),
}

/// For how many looks in a row nothing held the launcher, since one version was fetched.
#[derive(Default)]
struct Quiet {
    of: Option<u64>,
    /// How often something that holds it had begun or ended.
    changes: u64,
    looks: u32,
}

impl Quiet {
    /// Whether it is long enough with this look. `fetched` is the number of what waits,
    /// and `changes` how often something that holds it has begun or ended.
    fn seen(&mut self, fetched: Option<u64>, changes: u64, held: bool) -> bool {
        // What was quiet before another was fetched is no quiet for that one: a press
        // has stopped the one before. Nor is what was quiet before something held it, also
        // if that is over by this look.
        if (self.of, self.changes) != (fetched, changes) {
            *self = Quiet {
                of: fetched,
                changes,
                looks: 0,
            };
        }
        self.looks = match held || fetched.is_none() {
            true => 0,
            false => self.looks + 1,
        };
        self.looks >= QUIET
    }
}

#[derive(Default)]
struct Known {
    busy: Busy,
    /// The number of the look that was begun last: an older one has no say any more.
    look: u64,
    /// How often one was fetched.
    fetched: u64,
    /// The newest there is, if it is newer than this one.
    found: Option<Release>,
    /// This one is here as the next one did not come up, which is still to be said.
    came_back: bool,
    leaving: Option<Leaving>,
    /// Ends the fetching that is under way, or was last.
    fetching: CancellationToken,
    /// Its task: the next one writes to the same file, and waits for it.
    task: Option<JoinHandle<()>>,
}

/// Finds and fetches new versions, and tells the screens how it goes.
pub struct Updater(Arc<Inner>);

struct Inner {
    feed: Feed,
    http: Http,
    places: Places,
    own: Version,
    handle: Handle,
    state: watch::Sender<Update>,
    known: Mutex<Known>,
    /// Ends all that goes on.
    stop: CancellationToken,
}

impl Updater {
    /// `own` is the version that runs, and `origin` how it was started. What it does
    /// runs on `handle`.
    pub fn new(
        feed: Feed,
        http: Http,
        places: Places,
        own: Version,
        origin: Origin,
        handle: Handle,
    ) -> Arc<Updater> {
        let state = match origin {
            Origin::Updated(_) => Update::Done(own.to_string()),
            Origin::User | Origin::Failed => Update::Unknown,
        };
        let known = Known {
            came_back: origin == Origin::Failed,
            ..Known::default()
        };
        Arc::new(Updater(Arc::new(Inner {
            feed,
            http,
            places,
            own,
            handle,
            state: watch::Sender::new(state),
            known: Mutex::new(known),
            stop: CancellationToken::new(),
        })))
    }

    pub fn places(&self) -> &Places {
        &self.0.places
    }

    /// Looks for a new version now, and again each time `every` has gone by. Nobody
    /// is told of a look that did not work.
    pub fn follow(&self, every: Duration) {
        let inner = self.0.clone();
        let stop = self.0.stop.clone();
        self.0
            .handle
            .spawn(stop.run_until_cancelled_owned(async move {
                loop {
                    inner.look(false);
                    tokio::time::sleep(every).await;
                }
            }));
    }

    /// Whether a new version is fetched and waits for the launcher to end.
    pub fn waits(&self) -> bool {
        self.fetched().is_some()
    }

    /// The number of what was fetched and waits: another each time, also for the same
    /// version.
    fn fetched(&self) -> Option<u64> {
        let known = self.0.known();
        matches!(known.busy, Busy::Fetched(_)).then_some(known.fetched)
    }

    /// The launcher ends now for the version that waits, with `page` in front.
    pub fn leave(&self, page: &Page) {
        let mut known = self.0.known();
        if let Busy::Fetched(release) = &known.busy {
            known.leaving = Some(Leaving {
                places: self.0.places.clone(),
                release: release.clone(),
                passed_on: passed_on(page),
            });
        }
    }

    /// What is to be put in place once the launcher is over, if it ends for that.
    pub fn leaving(&self) -> Option<Leaving> {
        self.0.known().leaving.clone()
    }

    /// Gives up what goes on. What is half fetched goes with it.
    pub fn close(&self) {
        self.0.stop.cancel();
    }
}

impl Updates for Updater {
    fn state(&self) -> watch::Receiver<Update> {
        self.0.state.subscribe()
    }

    /// As the friend asks for it, who is told if it does not work.
    fn look(&self) {
        self.0.look(true);
    }

    fn fetch(&self) {
        let mut known = self.0.known();
        if matches!(known.busy, Busy::Fetching | Busy::Fetched(_)) {
            return;
        }
        // Also in place of a look that is under way.
        known.busy = Busy::Fetching;
        known.fetching = self.0.stop.child_token();
        let (found, cancel) = (known.found.clone(), known.fetching.clone());
        let version = found.as_ref().map(|one| one.version.to_string());
        let nothing = Bytes::default();
        self.0
            .say(Update::Fetching(version.unwrap_or_default(), nothing));
        let (inner, before) = (self.0.clone(), known.task.take());
        known.task = Some(self.0.handle.spawn(async move {
            if let Some(before) = before {
                let _ = before.await;
            }
            inner.fetch(found, cancel).await;
        }));
    }

    fn stop(&self) {
        let mut known = self.0.known();
        if !matches!(known.busy, Busy::Fetching | Busy::Fetched(_)) || known.leaving.is_some() {
            return;
        }
        known.fetching.cancel();
        known.busy = Busy::No;
        self.0.say(match &known.found {
            Some(release) => Update::New(release.version.to_string()),
            None => Update::Unknown,
        });
    }
}

impl Inner {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn say(&self, state: Update) {
        self.state.send_replace(state);
    }

    fn look(self: &Arc<Self>, asked: bool) {
        let before = self.state.borrow().clone();
        let number = {
            let mut known = self.known();
            if !matches!(known.busy, Busy::No) {
                return;
            }
            known.busy = Busy::Looking;
            known.look += 1;
            // What else is told is of more use than that it is looked for.
            if matches!(before, Update::Unknown | Update::Newest | Update::NotFound) {
                self.say(Update::Looking);
            }
            known.look
        };
        let inner = self.clone();
        let stop = self.stop.clone();
        self.handle
            .spawn(stop.run_until_cancelled_owned(async move {
                let looked = inner.feed.look(&inner.http, inner.own).await;
                let mut known = inner.known();
                // The friend has pressed [업데이트] meanwhile, and perhaps given that up
                // and looked anew: that look answers.
                if !matches!(known.busy, Busy::Looking) || known.look != number {
                    return;
                }
                known.busy = Busy::No;
                match looked {
                    Ok(Some(release)) => {
                        let version = release.version.to_string();
                        known.found = Some(release);
                        inner.say(match std::mem::take(&mut known.came_back) {
                            true => Update::Failed(version),
                            false => Update::New(version),
                        });
                    }
                    Ok(None) => {
                        known.found = None;
                        // That it was updated stays to be read.
                        let done = matches!(*inner.state.borrow(), Update::Done(_));
                        if !done {
                            inner.say(Update::Newest);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(kind = error.kind(), "cannot look for a new version");
                        if asked {
                            inner.say(Update::NotFound);
                        } else if *inner.state.borrow() == Update::Looking {
                            inner.say(before);
                        }
                    }
                }
            }));
    }

    /// Nothing is told any more once `cancel` says that it was given up.
    async fn fetch(self: Arc<Self>, found: Option<Release>, cancel: CancellationToken) {
        let release = match found {
            Some(release) => Ok(Some(release)),
            None => {
                let look = self.feed.look(&self.http, self.own);
                let Some(looked) = cancel.run_until_cancelled(look).await else {
                    return;
                };
                looked
            }
        };
        let release = match release {
            Ok(Some(release)) => release,
            Ok(None) => return self.over(Update::Newest, &cancel),
            Err(error) => {
                tracing::warn!(kind = error.kind(), "cannot look for a new version");
                // Nothing was fetched: it is the look that did not work.
                return self.over(Update::NotFound, &cancel);
            }
        };
        let version = release.version.to_string();
        let far = |done| {
            let known = self.known();
            if !cancel.is_cancelled() {
                let (total, left) = (release.size, None);
                let bytes = Bytes { done, total, left };
                self.say(Update::Fetching(version.clone(), bytes));
            }
            known
        };
        far(0).found = Some(release.clone());
        tracing::info!(version = %release.version, "the friend wants the new version");
        let told = Mutex::new(Instant::now());
        let on = |done, _| {
            let mut told = told.lock().unwrap_or_else(PoisonError::into_inner);
            if told.elapsed() >= TOLD {
                *told = Instant::now();
                drop(far(done));
            }
        };
        let fetched = self
            .feed
            .fetch(&self.http, &release, &self.places, &on, &cancel)
            .await;
        match fetched {
            Ok(()) => {
                let mut known = self.known();
                if cancel.is_cancelled() {
                    return;
                }
                known.came_back = false;
                known.busy = Busy::Fetched(release);
                known.fetched += 1;
                self.say(Update::Fetched(version));
            }
            Err(error) => {
                tracing::warn!(kind = error.kind(), "cannot fetch the new version");
                self.over(Update::Failed(version), &cancel);
            }
        }
    }

    /// Nothing was fetched: the next try looks again, at what is there then.
    fn over(&self, state: Update, cancel: &CancellationToken) {
        let mut known = self.known();
        if cancel.is_cancelled() {
            return;
        }
        known.busy = Busy::No;
        known.found = None;
        self.say(state);
    }
}

/// Rests until it is worth a look whether the launcher can end for a new version.
/// `true` if what was seen before counts no more: a game is over, or the version has
/// only now been fetched.
async fn rest(
    shown: &mut watch::Receiver<Shown>,
    update: &mut watch::Receiver<Update>,
    executor: &BackgroundExecutor,
) -> bool {
    // Without one there is nothing to look for, however long the launcher is open.
    let waits = |update: &Update| matches!(update, Update::Fetched(_));
    let waited = waits(&update.borrow());
    if !waited && update.wait_for(waits).await.is_ok() {
        return true;
    }
    let game = shown.borrow().playing.is_some();
    // Beside a game the launcher is to cost nothing: its end is what is waited for.
    if game
        && shown
            .wait_for(|shown| shown.playing.is_none())
            .await
            .is_ok()
    {
        return true;
    }
    executor.timer(SEE).await;
    false
}

/// What a launcher that has a window does for its updates: it puts the page of
/// before in front, says that it is up, and ends for a new version that was fetched
/// once nothing holds it.
pub fn attend(
    launcher: &mut Launcher,
    cx: &mut Context<Launcher>,
    updater: Option<Arc<Updater>>,
    came: Came,
) {
    match came.back_to {
        Some(Page::Server(id)) if launcher.desk().shown().borrow().find(&id).is_none() => {
            open_once_read(launcher, cx, id);
        }
        Some(page) => launcher.open(page, cx),
        None => {}
    }
    say_up(
        cx,
        updater.as_ref().map(|one| one.places().clone()),
        came.origin,
    );
    let Some(updater) = updater else {
        return;
    };
    let fetched = updater.clone();
    launcher.ask_for_updates(move || fetched.waits());
    let mut shown = launcher.desk().shown();
    let mut update = updater.state();
    cx.spawn(async move |this, cx| {
        let mut quiet = Quiet::default();
        loop {
            if rest(&mut shown, &mut update, cx.background_executor()).await {
                quiet = Quiet::default();
            }
            let left = this.update(cx, |launcher, cx| {
                launcher.cover(mcsm_ui::dialog_is_open(cx), cx);
                let held = holds(&launcher.desk().shown().borrow())
                    || launcher.types()
                    || launcher.has_link()
                    || mcsm_ui::dialog_is_open(cx)
                    || mcsm_ui::is_unfinished(cx);
                if !quiet.seen(updater.fetched(), mcsm_ui::hold_changes(cx), held) {
                    return false;
                }
                updater.leave(launcher.page());
                tracing::info!("the launcher ends for the new version");
                launcher.quit(cx);
                true
            });
            if left.unwrap_or(true) {
                return;
            }
        }
    })
    .detach();
}

/// Opens the page of a server that is not in the first list, once the list of its manager
/// has it, unless the friend has gone elsewhere by then.
fn open_once_read(launcher: &Launcher, cx: &mut Context<Launcher>, id: Id) {
    let front = launcher.page().clone();
    let mut shown = launcher.desk().shown();
    cx.spawn(async move |this, cx| {
        let over = |shown: &Shown| shown.find(&id).is_some() || !is_being_read(shown, &id.host);
        let Ok(there) = shown
            .wait_for(over)
            .await
            .map(|shown| shown.find(&id).is_some())
        else {
            return;
        };
        let _ = this.update(cx, |launcher, cx| {
            if there && *launcher.page() == front {
                launcher.open(Page::Server(id), cx);
            }
        });
    })
    .detach();
}

/// Whether nothing is heard of the list of this manager yet: there is only what was kept
/// of it.
fn is_being_read(shown: &Shown, host: &[u8; 32]) -> bool {
    shown.managers.iter().any(|manager| {
        manager.host == *host
            && match manager.reach {
                Reach::Connecting => true,
                Reach::There { .. } => manager.servers.iter().all(|server| server.card.is_none()),
                _ => false,
            }
    })
}

/// Once there is a window the launcher has come up: what it keeps was read before.
/// The version before is told so where it waits, and goes.
fn say_up(cx: &mut Context<Launcher>, places: Option<Places>, origin: Origin) {
    cx.spawn(async move |this, cx| {
        let mut waited = Duration::ZERO;
        loop {
            let Ok(there) = this.update(cx, |launcher, _| launcher.window().is_some()) else {
                return;
            };
            if there {
                break;
            }
            // Without a window a new version is of no use, and ends so that the
            // version before comes back. That one would take a silence for slowness.
            if waited >= WINDOW_LIMIT && matches!(origin, Origin::Updated(_)) {
                tracing::error!("this new version has no window");
                let _ = this.update(cx, |launcher, cx| launcher.quit(cx));
                return;
            }
            cx.background_executor().timer(LOOK).await;
            waited += LOOK;
        }
        origin.say_up(APP_ID);
        // Also where the process that made the exchange is gone by now. It takes its
        // time: the one before may still wait to hear that this one is up.
        if let Some(places) = places {
            std::thread::spawn(move || came_up_well(&places));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui_kit::TestAppContext;

    use super::*;
    use crate::{demo::Demo, desk::Desk as _, shown::Playing};

    /// Given up and had again between two looks, so that none of them sees it.
    #[test]
    fn what_was_quiet_before_another_was_fetched_does_not_count_for_it() {
        let mut quiet = Quiet::default();
        for _ in 1..QUIET {
            assert!(!quiet.seen(Some(1), 0, false));
        }
        for _ in 1..QUIET {
            assert!(!quiet.seen(Some(2), 0, false), "of the one before");
        }
        assert!(quiet.seen(Some(2), 0, false));
        assert!(!quiet.seen(Some(2), 0, true), "something holds it");
        assert!(!quiet.seen(None, 0, false), "nothing waits");
        for _ in 1..QUIET {
            assert!(!quiet.seen(Some(2), 0, false));
        }
        for _ in 1..QUIET {
            assert!(
                !quiet.seen(Some(2), 2, false),
                "something held it in between"
            );
        }
        assert!(quiet.seen(Some(2), 2, false));
    }

    #[gpui_kit::test]
    fn beside_a_game_nothing_wakes_until_it_is_over(cx: &mut TestAppContext) {
        let demo = Demo::new("home");
        demo.change(|shown| shown.playing = Some(Playing::default()));
        let mut shown = demo.shown();
        let mut update = watch::Sender::new(Update::Fetched("9.0.0".into())).subscribe();
        let ended = Rc::new(Cell::new(None));
        let tell = ended.clone();
        cx.spawn(async move |cx| {
            let was_game = rest(&mut shown, &mut update, cx.background_executor()).await;
            tell.set(Some(was_game));
        })
        .detach();
        for _ in 0..600 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
        assert_eq!(ended.get(), None, "it is woken under the game");
        demo.change(|shown| shown.playing = None);
        cx.run_until_parked();
        assert_eq!(ended.get(), Some(true));
    }
    #[gpui_kit::test]
    fn without_a_version_that_waits_nothing_wakes(cx: &mut TestAppContext) {
        let demo = Demo::new("home");
        let mut shown = demo.shown();
        let state = watch::Sender::new(Update::Newest);
        let mut update = state.subscribe();
        let rested = Rc::new(Cell::new(0));
        let count = rested.clone();
        cx.spawn(async move |cx| {
            loop {
                rest(&mut shown, &mut update, cx.background_executor()).await;
                count.set(count.get() + 1);
            }
        })
        .detach();
        for _ in 0..600 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
        assert_eq!(rested.get(), 0, "it is woken for nothing");
        // Seen at once, and looked at as often as ever from then on.
        state.send_replace(Update::Fetched("9.0.0".into()));
        cx.run_until_parked();
        assert_eq!(rested.get(), 1);
        cx.executor().advance_clock(SEE);
        cx.run_until_parked();
        assert_eq!(rested.get(), 2);
    }
}
