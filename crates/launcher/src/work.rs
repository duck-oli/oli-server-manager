//! The one place that knows how far each server is, and that does what the screens ask:
//! from [플레이] to the running game, one thing at a time.
//!
//! What it does for a server is one task with a number and a way to stop it. All that
//! comes of it is written under the server it was begun for, whichever the friend looks
//! at by then, and nothing once it was stopped. From the moment the game is started
//! nothing stops it any more: the launcher ends no game.

use std::{
    any::Any,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use mcsm_core::{
    content::modrinth::{Found, Page as Results, Query},
    install::{Progress, Step as Stage},
    layout::{LayoutChange, LayoutStore},
    web_files::{self, Watching, WebFile, gone_of},
};
use mcsm_link::{Invite, NetError, Pack, Place, ServerCard, State as Runs};
use mcsm_ui::{
    find::{Finds, Fut},
    web::Downloads,
};
use tokio::{
    runtime::Handle,
    sync::{
        Notify,
        mpsc::{UnboundedReceiver, unbounded_channel},
        watch,
    },
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, ERROR_VIRUS_DELETED,
    ERROR_VIRUS_INFECTED,
};

use crate::{
    Error, Result,
    account::{Out, Player},
    backend::{Added, Backend, Manager, Reach},
    choices::Choices,
    desk::{Desk, Moved, OnDisk, Seen},
    fit::{self, Ask, Plan},
    hands::{self, Got, Hands, Look, Page, Site, Wanted, lock, same},
    line::{Act, Big, NOT_KEPT, REFUSED, first_by_hand, line, to, with},
    logs::{Ran, Why},
    order::{self, Order},
    own::{At, Change, Done as Changed, New, Undo},
    play::Sizes,
    shown::{
        Base, Bytes, Consent, Doing, Failed, Files, Goto, Hand, Id, Known, LeftOut, Login, Notice,
        Of, Own, Playing, Shown, Stage as HandStage, Step, Update,
    },
    start::Ended,
};

/// How often a manager is asked for a list that it cannot give just now, and how long
/// is waited in between.
const TRIES: u32 = 10;
const AGAIN: Duration = Duration::from_secs(2);
/// How often one press begins anew, as the server is another by then.
const ANEW: u32 = 5;
/// How long is waited for the card of a server where the manager has said that it is another
/// by now.
const COMES: Duration = Duration::from_secs(1);
/// How long one request for a list may take.
const LIST: Duration = Duration::from_secs(30);
/// How often a game is looked at, at the most.
const LOOK: Duration = Duration::from_millis(500);
/// A game that shows no window that is seen counts as there after this.
const NO_WINDOW: Duration = Duration::from_secs(600);
/// How often is looked whether this PC is on a net, while a manager is away. The
/// hands know it without asking Windows each time, and tell when it is another:
/// this is for the case that they were not told.
const NET: Duration = Duration::from_secs(5);
/// One change of the net is told of in some parts, one right after the other. For how
/// long is waited until it is taken as told.
const SETTLES: Duration = Duration::from_millis(50);
/// By how much the clock has gone on further than this PC was awake when it has
/// slept in between.
const SLEPT: Duration = Duration::from_secs(2);

/// What has come and is still to be handled.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Came {
    net: bool,
    wake: bool,
}

/// Whether something was told since this was asked last. It is asked and noted in one
/// step: what is told a moment later is told again by the next.
fn is_told(of: &mut watch::Receiver<u64>) -> bool {
    of.borrow_and_update().has_changed()
}

/// Waits until what belongs to one change is there too, and takes it. What comes later
/// is left for the next time.
async fn settled(
    mut came: Came,
    net: &mut watch::Receiver<u64>,
    wakes: &mut watch::Receiver<u64>,
    settles: impl Future<Output = ()>,
) -> Came {
    if came.net || came.wake {
        settles.await;
        came.net |= is_told(net);
        came.wake |= is_told(wakes);
    }
    came
}

/// Whether the PC has slept between two looks at `Hands::clocks`.
fn slept(before: (Duration, Duration), now: (Duration, Duration)) -> bool {
    let told = now.0.saturating_sub(before.0);
    let awake = now.1.saturating_sub(before.1);
    told.saturating_sub(awake) >= SLEPT
}

/// How often is looked for a file that is downloaded by hand, how long until it is told
/// that nothing came, and how long it is looked for at all.
const CAME: Duration = Duration::from_secs(1);
const NOTHING_CAME: Duration = Duration::from_secs(60);
const LOOKED_FOR: Duration = Duration::from_secs(30 * 60);
/// How long a manager all of whose servers were taken out is kept, as that can be taken
/// back.
const TAKEN_BACK: Duration = Duration::from_secs(10);
/// Progress is shown no more often than this.
const TOLD: Duration = Duration::from_millis(100);
/// How long a download has to run before is told how long it takes.
const RATE: Duration = Duration::from_secs(3);
/// How long what is stopped at the end is waited for.
const END: Duration = Duration::from_secs(2);
/// The longest the end of the launcher waits for what is still written.
const WRITTEN: Duration = Duration::from_secs(60);
/// How often the managers are asked anew who is let in, while the friend sees that
/// they are not.
const ASKS: Duration = Duration::from_secs(10);
const NOTICES: usize = 8;
const LATER: &str = "다음 플레이부터 적용됩니다";
const NOT_PUT: &str = "넣지 못했습니다";

const PROFILE: &str = "https://www.minecraft.net/msaprofile";
const XBOX: &str = "https://www.xbox.com/";
const FAMILY: &str = "https://account.microsoft.com/family/";
/// How often is tried what another program held up, and how long is waited in between.
const HELD: u32 = 4;
const HELD_FOR: Duration = Duration::from_secs(2);
/// A game that is not seen by then is told to take its time.
const SLOW: Duration = Duration::from_secs(30);

/// What gets a newer launcher.
pub trait Updates: Send + Sync + 'static {
    fn state(&self) -> watch::Receiver<Update>;
    fn look(&self);
    fn fetch(&self);
    /// Gives up what is fetched or waits.
    fn stop(&self);
}

pub struct Work(Arc<Inner>);

struct Inner {
    handle: Handle,
    backend: Arc<dyn Backend>,
    hands: Arc<dyn Hands>,
    updates: Option<Arc<dyn Updates>>,
    shown: watch::Sender<Shown>,
    choices: Mutex<Choices>,
    order: Mutex<Order>,
    /// Held while the order is written. Never taken by who holds `order`.
    ordering: Mutex<LayoutStore>,
    /// Held while they are written, so that the newest go last.
    saving: Mutex<()>,
    /// The same for the lists of the servers.
    keeping: Mutex<()>,
    /// Held while a manager is added or forgotten, and while a server is put back.
    members: tokio::sync::Mutex<()>,
    /// Held while the folder of a game is changed or sent to the Recycle Bin.
    folders: tokio::sync::Mutex<()>,
    state: Mutex<State>,
    /// The server whose page is seen, for who rests until it is theirs.
    seen: watch::Sender<Option<Id>>,
    /// The window is in front.
    front: watch::Sender<bool>,
    /// Where the games of servers are that are gone, of which nothing else is kept: no
    /// other server gets one of them.
    gone: Mutex<HashMap<Id, PathBuf>>,
    /// Held while the account is asked for by itself, so that only one that was given up
    /// can be ahead of the next.
    asking: tokio::sync::Mutex<()>,
    /// The folder of downloads as it was walked through last, and when.
    walked: tokio::sync::Mutex<Option<(Instant, Arc<web_files::Listed>)>>,
    /// Has it looked now whether this PC is on a net, as a manager went away.
    look_at_net: Notify,
    /// Ends all that goes on by itself.
    stop: CancellationToken,
}

/// How the last change of the friend's own is taken back.
struct Back {
    /// It was told with this number.
    number: u64,
    id: Id,
    undo: Undo,
    /// The number of the list that was made with it.
    made: u64,
}

#[derive(Default)]
struct State {
    /// The last number that was given to anything.
    number: u64,
    job: Option<Job>,
    /// The task of the last work, which the next one waits for.
    task: Option<JoinHandle<()>>,
    /// The signing in under way.
    signing: Option<(u64, CancellationToken)>,
    /// What goes on once the friend has signed in.
    then: Option<Then>,
    /// The number of the newest look at the files of each server, and what ends it.
    looks: HashMap<Id, (u64, CancellationToken)>,
    /// The server whose page is seen. For no other anything is asked or looked at.
    open: Option<Id>,
    /// What the lists and the games were when they were looked at.
    lists: HashMap<Id, Option<(u64, Base)>>,
    /// The number of the newest wait for a file by hand.
    waits: HashMap<Id, u64>,
    /// The managers of new links, whose servers are told of once they are known,
    /// each with the number of its link.
    awaited: HashMap<[u8; 32], u64>,
    /// The number of the link that was put in last.
    last_link: u64,
    /// The servers that were taken out and can be put back still, each with the number of
    /// that time.
    leaving: HashMap<Id, u64>,
    /// The manager that is being removed, with all its servers.
    going: Option<[u8; 32]>,
    /// The number of the newest look for the folder of each server.
    folder_looks: HashMap<Id, u64>,
    /// The servers whose folder is on its way to the Recycle Bin.
    to_bin: HashSet<Id>,
    /// How the last change of the friend's own files is taken back, by its number.
    undo: Option<Back>,
    /// The game of each server that failed last, until the launcher ends or a new one
    /// of it is started.
    last_games: HashMap<Id, Ran>,
    /// Into which server something of the friend's is on its way, by a number of its own.
    putting: HashMap<u64, Id>,
}

/// While it lives, something of the friend's is on its way into a server, of which
/// what is kept stays.
struct Putting {
    inner: Arc<Inner>,
    number: u64,
}

impl Drop for Putting {
    fn drop(&mut self) {
        lock(&self.inner.state).putting.remove(&self.number);
        // The server may have gone meanwhile.
        self.inner.drop_gone();
    }
}

impl State {
    fn give_up_look(&mut self, id: &Id) {
        if let Some((_, look)) = self.looks.remove(id) {
            look.cancel();
        }
    }
}

/// What is worked with: the number of the link, what the manager says of the server, and
/// its list.
type Listed = (u64, ServerCard, Arc<Pack>);

/// Held while something is written that must not be cut off: the launcher neither
/// exchanges itself nor ends under it.
struct Writing(Arc<Inner>);

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.change(|shown| shown.writes -= 1);
    }
}

struct Job {
    number: u64,
    id: Id,
    cancel: CancellationToken,
    /// The game is being started, or there.
    starts: bool,
}

/// What is to be done for a server.
#[derive(Clone)]
struct Then {
    id: Id,
    plays: bool,
    /// What the friend has agreed to, by [받고 플레이].
    agreed: Option<Consent>,
    /// Only without the mods of the friend's.
    without: bool,
    /// The files of the game itself come along. Not where the friend agreed to a size
    /// without them, as it is shown while a game runs.
    game: bool,
}

/// The folder of downloads as one who waits for a file of it has it.
struct Downloading {
    folder: PathBuf,
    watching: Watching,
}

/// Why work came to its end without a game.
enum Stop {
    Cancelled,
    /// The friend has to say or do something first, which the line tells.
    Ask,
    Out(Out),
    Failed(Failed),
}

enum Done {
    Fetched,
    Started,
}

/// What a manager said of being let in was of another player, and says nothing of who
/// plays now.
fn forget_let_in(manager: &mut Manager) {
    let cards = manager.servers.iter_mut();
    for card in cards.filter_map(|server| server.card.as_mut()) {
        card.let_in = None;
    }
}

/// Has `show` show servers of a manager again that were taken out, unless it is being removed.
/// Decided and done under one lock, which [`is_going`] takes as well: whichever is first
/// holds, and the other sees it.
fn take_back(state: &Mutex<State>, host: [u8; 32], show: impl FnOnce(&mut State)) -> bool {
    let mut state = lock(state);
    if state.going == Some(host) {
        return false;
    }
    show(&mut state);
    true
}

/// Whether a manager is to be removed as `all_out` says so of its servers. From then on none
/// of them is taken back, see [`take_back`].
fn is_going(state: &Mutex<State>, host: [u8; 32], all_out: impl FnOnce(&State) -> bool) -> bool {
    let mut state = lock(state);
    let goes = all_out(&state);
    state.going = goes.then_some(host);
    goes
}

impl Work {
    /// Within a tokio runtime, which all of it then runs on.
    pub fn open(
        backend: Arc<dyn Backend>,
        hands: Arc<dyn Hands>,
        updates: Option<Arc<dyn Updates>>,
        choices: Choices,
        order: LayoutStore,
        memory_mb: u32,
    ) -> Work {
        let player = hands.player();
        backend.tell_me(player.clone());
        let shown = Shown {
            set_aside: backend.list_set_aside(),
            login: match player {
                Some(_) => Login::In,
                None => Login::Out(None),
            },
            player,
            last: choices.last().cloned(),
            order: order.all(),
            told_tray: choices.told_tray(),
            memory_mb,
            place: hands.place(),
            ..Shown::default()
        };
        let inner = Arc::new(Inner {
            handle: Handle::current(),
            backend,
            hands,
            updates,
            shown: watch::Sender::new(shown),
            choices: Mutex::new(choices),
            order: Mutex::new(Order::of(&order)),
            ordering: Mutex::new(order),
            saving: Mutex::default(),
            keeping: Mutex::default(),
            members: tokio::sync::Mutex::default(),
            folders: tokio::sync::Mutex::default(),
            state: Mutex::default(),
            seen: watch::Sender::default(),
            front: watch::Sender::default(),
            gone: Mutex::default(),
            asking: tokio::sync::Mutex::default(),
            walked: tokio::sync::Mutex::default(),
            look_at_net: Notify::new(),
            stop: CancellationToken::new(),
        });
        // Those that a first list has left out by now were shown the last time.
        if inner.seat(&inner.backend.kept()) {
            inner.write_order_soon();
        }
        let mut list = inner.backend.managers();
        list.mark_unchanged();
        inner.merge();
        inner.goes_on(|inner| async move { inner.forget_the_taken_out().await });
        inner.find_running();
        inner.goes_on(|inner| async move { inner.tidy_the_store().await });
        inner.goes_on(|inner| async move {
            while list.changed().await.is_ok() {
                inner.merge();
            }
        });
        // They hear from here on, before anything is asked to tell.
        let (net, wakes) = (inner.hands.net_changes(), inner.hands.wakes());
        inner.goes_on(|inner| async move { inner.follow_the_net(net, wakes).await });
        if let Some(updates) = inner.updates.clone() {
            inner.goes_on(|inner| async move { inner.watch_updates(&*updates).await });
        }
        inner.goes_on(|inner| async move { inner.ask_while_not_let_in().await });
        Work(inner)
    }

    /// Stops what can be stopped, and keeps what was chosen. A game goes on.
    pub async fn close(&self) {
        self.0.stop.cancel();
        let task = {
            let mut state = lock(&self.0.state);
            if let Some(job) = state.job.take() {
                job.cancel.cancel();
            }
            if let Some((_, cancel)) = state.signing.take() {
                cancel.cancel();
            }
            state.task.take()
        };
        if let Some(task) = task {
            let _ = timeout(END, task).await;
        }
        let mut shown = self.0.shown.subscribe();
        let _ = timeout(WRITTEN, shown.wait_for(|shown| shown.writes == 0)).await;
        let inner = self.0.clone();
        let written = move || {
            inner.save_now();
            inner.write_order();
        };
        let _ = tokio::task::spawn_blocking(written).await;
    }
}

impl Inner {
    fn change(&self, change: impl FnOnce(&mut Shown)) {
        self.shown.send_if_modified(|shown| {
            let before = shown.clone();
            change(shown);
            *shown != before
        });
    }

    fn now(&self) -> Shown {
        self.shown.borrow().clone()
    }

    fn tell(&self, text: impl Into<String>) {
        let text = text.into();
        self.change(|shown| notice(shown, text, false, None));
    }

    /// A task that ends with the launcher.
    fn goes_on<F: Future<Output = ()> + Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(Arc<Inner>) -> F,
    ) {
        let work = work(self.clone());
        let stop = self.stop.clone();
        self.handle.spawn(async move {
            stop.run_until_cancelled(work).await;
        });
    }

    fn site(&self, id: &Id) -> Site {
        // The choices are let go before anything of what is shown is asked, see `take_in`.
        let own = lock(&self.choices).of(id);
        Site {
            id: id.clone(),
            own,
            others: self.folders_of_others(id),
        }
    }

    fn writing(self: &Arc<Self>) -> Writing {
        self.change(|shown| shown.writes += 1);
        Writing(self.clone())
    }

    /// Work that goes to its end, whether or not it is still waited for.
    fn to_its_end<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        let writing = self.writing();
        self.handle.spawn(async move {
            let _writing = writing;
            work.await
        })
    }

    /// Asks the managers anew whether who plays here is let in: what they tell by
    /// themselves can be missed. However often it is asked, each manager is told once
    /// at a time, and the same again where it was still being told.
    fn ask_who(&self) {
        self.backend.tell_me(self.now().player);
    }

    /// Asks anew now and then while the friend looks at a server that does not let
    /// them in. Nothing is asked for a window that is not in front, or for another
    /// page.
    async fn ask_while_not_let_in(&self) {
        let (mut seen, mut front) = (self.seen.subscribe(), self.front.subscribe());
        loop {
            // While nothing is seen nothing is waited for, which costs nothing.
            let is_seen = *front.borrow_and_update() && seen.borrow_and_update().is_some();
            let again = async {
                match is_seen {
                    true => sleep(ASKS).await,
                    false => std::future::pending().await,
                }
            };
            tokio::select! {
                changed = seen.changed() => if changed.is_err() {
                    return;
                },
                changed = front.changed() => if changed.is_err() {
                    return;
                },
                () = again => {
                    let card = self.seen.borrow().as_ref().and_then(|id| self.card(id));
                    if card.is_some_and(|card| card.let_in == Some(false)) {
                        self.ask_who();
                    }
                }
            }
        }
    }

    // What the friend chose.

    fn save(self: &Arc<Self>) {
        let inner = self.clone();
        self.handle.spawn_blocking(move || inner.save_now());
    }

    fn save_now(&self) {
        let _one = lock(&self.saving);
        let choices = lock(&self.choices).clone();
        if choices.save().is_err() {
            tracing::warn!("what the friend chose is not kept");
            self.tell(NOT_KEPT);
        }
    }

    /// Changes what is set for a server.
    fn set(self: &Arc<Self>, id: &Id, set: impl FnOnce(&mut Own)) {
        let own = {
            let mut choices = lock(&self.choices);
            let mut own = choices.of(id);
            set(&mut own);
            choices.set(id, own.clone());
            own
        };
        self.show_own(id, own);
    }

    /// Shows what was set for a server, and saves it.
    fn show_own(self: &Arc<Self>, id: &Id, own: Own) {
        let folder = self.hands.folder(&Site {
            id: id.clone(),
            own: own.clone(),
            others: Vec::new(),
        });
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.own = own;
                of.folder = folder;
            }
        });
        self.save();
    }

    // The order of the servers.

    /// Has the order as it is shown go with the servers that are: each has its place in the
    /// step that shows it, so what is asked for with it then finds it. `true` if some got
    /// their first, which is to be written.
    fn place(&self, shown: &mut Shown) -> bool {
        let listed = shown.servers().map(|(id, ..)| id.key()).collect();
        let mut order = lock(&self.order);
        let came = order.came(listed);
        shown.order = order.now();
        came
    }

    /// Has each server of these that is not hidden have its place. `true` if that is to be
    /// written.
    fn seat(&self, managers: &[Manager]) -> bool {
        let choices = lock(&self.choices);
        let all = managers.iter().flat_map(ids);
        let seen = all.filter(|id| !choices.of(id).hidden);
        lock(&self.order).came(seen.map(|id| id.key()).collect())
    }

    fn write_order_soon(self: &Arc<Self>) {
        let inner = self.clone();
        self.handle.spawn_blocking(move || inner.write_order());
    }

    /// Writes what was changed, one after the other. Waits for the disk.
    fn write_order(&self) {
        self.write_pending(&lock(&self.ordering));
    }

    fn write_pending(&self, store: &LayoutStore) {
        loop {
            let Some(step) = lock(&self.order).next() else {
                return;
            };
            let wrote = step.write(store);
            if let Err(error) = &wrote {
                tracing::warn!(kind = error.kind(), "the order of the servers is not kept");
                if matches!(step, order::Step::Change(_)) {
                    self.tell("순서를 저장하지 못했습니다");
                }
            }
            self.change(|shown| {
                let mut order = lock(&self.order);
                order.wrote(wrote.ok());
                shown.order = order.now();
            });
        }
    }

    /// What the friend took out and cannot put back, and what is of a manager they have no
    /// more, has no place. All of it is of one moment.
    fn forget_places(self: &Arc<Self>) {
        let any = {
            let state = lock(&self.state);
            let managers = self.backend.managers();
            let hosts: HashSet<[u8; 32]> = managers.borrow().iter().map(|one| one.host).collect();
            let choices = lock(&self.choices);
            let is_out = |id: &Id| choices.of(id).hidden && !state.leaving.contains_key(id);
            lock(&self.order).forget(|key| {
                let id = Id::from_key(key);
                id.is_none_or(|id| !hosts.contains(&id.host) || is_out(&id))
            })
        };
        if any {
            self.change(|shown| {
                self.place(shown);
            });
            self.write_order_soon();
        }
    }

    // The managers.

    /// Takes in how it stands with the managers now.
    fn merge(self: &Arc<Self>) {
        let mut list = self.backend.managers();
        loop {
            let (managers, came) = {
                // Whoever holds the state sees each server that was ever taken in: in the
                // list, or by its place.
                let _state = lock(&self.state);
                let managers = list.borrow_and_update().clone();
                let came = self.seat(&managers);
                (managers, came)
            };
            if came {
                self.write_order_soon();
            }
            self.take_in(&managers);
            // Two of these can run at once, and the slower one would leave a list from
            // before.
            if !list.has_changed().unwrap_or(false) {
                return;
            }
        }
    }

    /// Which servers are hidden is read in the step that shows the others, as that can
    /// change meanwhile. So nothing may hold the choices and wait for what is shown.
    fn take_in(self: &Arc<Self>, managers: &[Manager]) {
        let (mut new, mut came) = (Vec::new(), false);
        let failed: HashMap<Id, Failed> = {
            let state = lock(&self.state);
            let games = state.last_games.iter();
            games.map(|(id, ran)| (id.clone(), broke(ran))).collect()
        };
        self.change(|shown| {
            let owns: HashMap<Id, Own> = {
                let choices = lock(&self.choices);
                let all = managers.iter().flat_map(ids);
                all.map(|id| (id.clone(), choices.of(&id))).collect()
            };
            let before = bases(shown);
            shown.managers = managers.to_vec();
            for manager in &mut shown.managers {
                if manager.told_for != shown.player {
                    forget_let_in(manager);
                }
                let host = manager.host;
                manager.servers.retain(|server| {
                    let id = Id {
                        host,
                        server: server.id.clone(),
                    };
                    !owns.get(&id).is_some_and(|own| own.hidden)
                });
            }
            let now = bases(shown);
            for (id, of) in &mut shown.of {
                // A size is that of the game it was asked for.
                if before.get(id) != now.get(id)
                    && let Files::Known(known) = &mut of.files
                {
                    known.game_bytes = None;
                }
                // Another may be one that can be started, also where that was not told
                // for a moment.
                if before.get(id) != now.get(id) {
                    of.failed.take_if(|it| *it == Failed::LoaderTooOld);
                }
                // Nor is how much of another came, or had no room.
                let last = of.sized.as_ref().map(|(one, _)| one);
                let last = last.or(before.get(id));
                if let (Some(last), Some(now)) = (last, now.get(id))
                    && last != now
                {
                    match &mut of.failed {
                        Some(Failed::Broken(bytes)) => *bytes = Bytes::default(),
                        Some(Failed::Disk(need)) => *need = None,
                        _ => {}
                    }
                }
                let mut managers = managers.iter().filter(|one| one.host == id.host);
                // Another list may be without the file.
                let mut servers = managers.clone().flat_map(|one| &one.servers);
                let card = servers.find(|one| one.id == id.server);
                if let Some(card) = card.and_then(|one| one.card.as_ref()) {
                    of.failed
                        .take_if(|it| matches!(it, Failed::Gone(_, list) if *list != card.list));
                }
                if of.failed == Some(Failed::Away)
                    && managers.any(|one| matches!(one.reach, Reach::There { .. }))
                {
                    of.failed = None;
                }
            }
            for (id, own) in owns {
                if !shown.of.contains_key(&id) {
                    let folder = self.hands.folder(&Site {
                        id: id.clone(),
                        own: own.clone(),
                        others: Vec::new(),
                    });
                    let of = Of {
                        own,
                        folder,
                        // How its last game ended is told still.
                        failed: failed.get(&id).cloned(),
                        ..Of::default()
                    };
                    shown.of.insert(id.clone(), of);
                    new.push(id);
                }
            }
            came = self.place(shown);
        });
        if came {
            self.write_order_soon();
        }
        for id in new {
            lock(&self.gone).remove(&id);
            self.goes_on(|inner| async move { inner.remember(&id).await });
        }
        // There is nothing to play on any more, and its page, which could stop the
        // work, is gone with it: every other server would wait for nothing.
        self.stop_work_where(|job| !may_have(managers, &job.id));
        self.drop_gone();
        self.welcome();
        self.follow_the_list();
        if managers.iter().any(|one| one.reach == Reach::Away) {
            self.look_at_net.notify_one();
        }
    }

    /// Lets go of what is kept of servers that their manager lists no more, or whose
    /// manager is forgotten: all but of one that is played on or worked for.
    /// It goes by the list as it is at this moment, and no other comes until all is
    /// let go: one that was told before may miss a server that is listed again.
    fn drop_gone(&self) {
        let mut state = lock(&self.state);
        let list = self.backend.managers();
        let managers = list.borrow();
        let worked = state.job.as_ref().map(|job| job.id.clone());
        let (played, done) = {
            let shown = self.shown.borrow();
            let played = shown.playing.as_ref().and_then(|one| one.id.clone());
            (played, shown.doing.as_ref().map(|one| one.id.clone()))
        };
        let putting: HashSet<Id> = state.putting.values().cloned().collect();
        let stays = |id: &Id| {
            let busy = [&worked, &played, &done];
            busy.iter().any(|one| one.as_ref() == Some(id))
                || putting.contains(id)
                || may_have(&managers, id)
        };
        state.looks.retain(|id, (_, look)| {
            let stays = stays(id);
            if !stays {
                look.cancel();
            }
            stays
        });
        state.lists.retain(|id, _| stays(id));
        state.waits.retain(|id, _| stays(id));
        let gone: Vec<(Id, PathBuf)> = {
            let shown = self.shown.borrow();
            let gone = shown.of.iter().filter(|(id, _)| !stays(id));
            gone.map(|(id, of)| (id.clone(), of.folder.clone()))
                .collect()
        };
        if gone.is_empty() {
            return;
        }
        self.change(|shown| {
            for (id, _) in &gone {
                shown.of.remove(id);
            }
            shown.fetched.retain(&stays);
        });
        lock(&self.gone).extend(gone);
    }

    // What the friend has of their own.

    /// Keeps what is kept of the server until what is put into it is there.
    fn putting(self: &Arc<Self>, id: &Id) -> Putting {
        let mut state = lock(&self.state);
        state.number += 1;
        let number = state.number;
        state.putting.insert(number, id.clone());
        Putting {
            inner: self.clone(),
            number,
        }
    }

    /// Does something with it, and shows what there is then.
    async fn change_mine(self: &Arc<Self>, id: &Id, change: Change) -> Result<Changed> {
        let never = CancellationToken::new();
        self.change_mine_until(id, change, &never).await
    }

    /// The same, stopped by `cancel` only while it waits for the turn of the folder.
    async fn change_mine_until(
        self: &Arc<Self>,
        id: &Id,
        change: Change,
        cancel: &CancellationToken,
    ) -> Result<Changed> {
        let site = self.site(id);
        let base = self.card(id).as_ref().map(base);
        let pack = {
            let shown = self.shown.borrow();
            shown.of.get(id).and_then(|of| of.pack.clone())
        };
        let is_asked = !matches!(change, Change::Look | Change::Follow);
        // The launcher does not end under it, whoever waits for it.
        let (hands, cancel) = (self.hands.clone(), cancel.clone());
        let done = self
            .to_its_end(async move { hands.mine(&site, base, pack, change, &cancel).await })
            .await;
        let done = done.unwrap_or(Err(Error::Closed))?;
        // What was asked for before and could not be done now.
        if let Some(said) = done.said().filter(|_| !is_asked) {
            self.tell(said);
        }
        let mut other_game = false;
        self.change(|shown| {
            let Some(of) = shown.of.get_mut(id) else {
                return;
            };
            // A later one may have been told of already.
            if of.mine.number >= done.list.number {
                return;
            }
            other_game = of.mine.has_mods_on() != done.list.has_mods_on();
            of.mine = Arc::new(done.list.clone());
            if other_game {
                // It may start with another loader now.
                of.sized = None;
            }
        });
        Ok(done)
    }

    /// The same for what the friend asks for: what came of it is told.
    async fn do_mine(self: &Arc<Self>, id: &Id, change: Change) -> Option<(Changed, Option<u64>)> {
        if lock(&self.state).to_bin.contains(id) {
            return None;
        }
        let turns = matches!(change, Change::Turn(..) | Change::All(..));
        let failed = match change {
            Change::TakeOut(..) => "빼지 못했습니다",
            Change::Back(_) => "되돌리지 못했습니다",
            Change::Put(..) => NOT_PUT,
            _ => "바꾸지 못했습니다",
        };
        let comes = matches!(change, Change::Put(..) | Change::Back(_));
        if comes && self.now().does(id) {
            // It comes once the files of the server are there.
            self.tell(LATER);
        }
        let had_mods = {
            let shown = self.shown.borrow();
            shown.of.get(id).is_some_and(|of| of.mine.has_mods_on())
        };
        let mut done = match self.change_mine(id, change).await {
            Ok(done) => done,
            Err(_) => {
                tracing::warn!("what the friend has of their own is not changed");
                self.tell(failed);
                return None;
            }
        };
        let number = {
            let mut state = lock(&self.state);
            let made = done.list.number;
            let is_last = state.undo.as_ref().is_none_or(|last| last.made < made);
            // The copies of the one before are gone, but only if this one was done.
            done.undo.take().filter(|_| is_last).map(|undo| {
                state.number += 1;
                state.undo = Some(Back {
                    number: state.number,
                    id: id.clone(),
                    undo,
                    made,
                });
                state.number
            })
        };
        let shown = self.now();
        let later = done.waits && (shown.plays(id) || shown.does(id));
        let mut said = done.said();
        if later && (turns || said.is_none()) {
            said = Some(LATER.into());
        }
        if let Some(text) = said {
            self.change(|shown| {
                notice(shown, text, false, None);
                if let Some(last) = shown.notices.last_mut() {
                    last.back = number;
                }
            });
        }
        if had_mods != done.list.has_mods_on() {
            self.look_at(id);
        }
        Some((done, number))
    }

    async fn put_found(self: &Arc<Self>, id: &Id, place: Place, wanted: Wanted) {
        let begun = {
            let mut begun = None;
            self.change(|shown| {
                let Some((_, server)) = shown.find(id) else {
                    return;
                };
                let Some(game) = server.card.as_ref().map(base) else {
                    return;
                };
                let Some(of) = shown.of.get_mut(id).filter(|of| of.adding.is_none()) else {
                    return;
                };
                of.adding = Some(wanted.project.clone());
                begun = Some((game, of.projects(place), of.used(place)));
            });
            begun
        };
        let Some((game, have, used)) = begun else {
            return;
        };
        let _putting = self.putting(id);
        let got = self.hands.fetch(&game, place, &wanted, &used).await;
        let title = &wanted.title;
        match got {
            // The files are there until they are put in.
            Ok(Got::Files(files, folder)) => {
                let (inner, id) = (self.clone(), id.clone());
                let put = self.to_its_end(async move {
                    let _folder = folder;
                    inner.do_mine(&id, Change::Put(place, files)).await;
                });
                let _ = put.await;
            }
            Ok(Got::Nothing) => self.tell(format!("{title}: 이 서버에 맞는 것이 없습니다")),
            Ok(Got::Clash(other)) => {
                let other = have.get(&other).cloned().unwrap_or_default();
                let other = with(&other, "과", "와");
                self.tell(format!("{title}: {other} 함께 쓸 수 없습니다"));
            }
            Err(error) => {
                use mcsm_core::Error as Core;
                self.tell(match error {
                    Error::Core(Core::Offline | Core::HttpStatus(_) | Core::TooManyRequests) => {
                        "Modrinth에 연결할 수 없습니다".into()
                    }
                    Error::Core(Core::DiskFull { .. }) => "디스크 공간이 모자랍니다".into(),
                    _ => format!("{title}: 넣지 못했습니다"),
                });
            }
        }
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.adding = None;
            }
        });
    }

    /// Plays without the mods of the friend's, which are turned off for that.
    async fn play_without(self: &Arc<Self>, id: &Id) {
        if self
            .do_mine(id, Change::All(Place::Mod, false))
            .await
            .is_none()
        {
            return;
        }
        // Whoever looks at the folder just now is waited for.
        let done = self.change_mine(id, Change::Follow).await;
        let still_on = done.map(|done| done.still_on);
        if let Ok(names) = &still_on
            && let Some(name) = names.first()
        {
            return self.is_on_still(id, name).await;
        }
        if still_on.is_ok() {
            self.begin(Then {
                id: id.clone(),
                plays: true,
                agreed: None,
                without: true,
                game: true,
            });
        }
    }

    /// A mod could not be turned off: all is as it was, with the way to try it again.
    async fn is_on_still(self: &Arc<Self>, id: &Id, name: &str) {
        self.tell(format!("{name}: 끄지 못했습니다"));
        let _ = self.change_mine(id, Change::All(Place::Mod, true)).await;
    }

    /// What is known of a server from the last time.
    async fn remember(self: &Arc<Self>, id: &Id) {
        let _ = self.change_mine(id, Change::Look).await;
        let site = self.site(id);
        let fitted = self.hands.was_fitted(&site).await;
        let pack = self.hands.kept_pack(id).await;
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.fitted |= fitted;
                if of.pack.is_none() {
                    of.pack = pack.map(Arc::new);
                }
            }
        });
    }

    /// Tells of the servers of a new link once their manager has.
    fn welcome(&self) {
        let shown = self.now();
        let there: Vec<(&Manager, bool)> = {
            let mut state = lock(&self.state);
            let managers = shown.managers.iter();
            let there = managers.filter(|one| matches!(one.reach, Reach::There { .. }));
            let last = state.last_link;
            let there = there.filter_map(|one| {
                let link = state.awaited.remove(&one.host)?;
                Some((one, link == last))
            });
            there.collect()
        };
        for (manager, is_last) in there {
            let ids: Vec<Id> = ids(manager).collect();
            self.tell_of_new(&ids, is_last);
        }
    }

    /// `opens` if their page is to come by itself: not for a link that the friend put
    /// in before another, whose answer would take them from where the newer one led.
    fn tell_of_new(&self, ids: &[Id], opens: bool) {
        let open = match ids {
            [] => return,
            [one] => Goto::Server(one.clone()),
            _ => Goto::Home,
        };
        let text = format!("서버 {}개를 추가했습니다", ids.len());
        self.change(|shown| notice(shown, text, false, opens.then_some(open)));
    }

    /// Looks at the files of the server on the screen again when its list is another,
    /// or its manager is there again.
    fn follow_the_list(self: &Arc<Self>) {
        let open = {
            let mut state = lock(&self.state);
            let Some(open) = state.open.clone() else {
                return;
            };
            let shown = self.shown.borrow();
            let card = shown
                .find(&open)
                .and_then(|(_, server)| server.card.as_ref());
            let list = card.map(|card| (card.list, base(card)));
            if state.lists.insert(open.clone(), list.clone()) == Some(list.clone())
                || list.is_none()
            {
                return;
            }
            open
        };
        self.look_at(&open);
    }

    /// Has each manager looked for at once when it may be reached again, or by another
    /// way. Nothing else does that for the net, so that it is done once for all that
    /// comes at the same time.
    async fn follow_the_net(&self, mut net: watch::Receiver<u64>, mut wakes: watch::Receiver<u64>) {
        let tells = self.hands.tells().await;
        let mut clocks = self.hands.clocks();
        let mut addresses = (!tells.addresses).then(|| self.hands.addresses());
        self.look_at_the_net().await;
        loop {
            let mut came = tokio::select! {
                Ok(()) = net.changed() => Came { net: true, wake: false },
                Ok(()) = wakes.changed() => Came { net: false, wake: true },
                () = sleep(NET), if !tells.of_all() => Came::default(),
                () = self.look_at_net.notified() => Came::default(),
            };
            // What the pages say of it is said at once, also where nothing told that the
            // net is back.
            came.net |= self.look_at_the_net().await;
            let settles = sleep(SETTLES);
            let Came {
                net: mut is_another,
                wake: mut woke,
            } = settled(came, &mut net, &mut wakes, settles).await;
            if !tells.wakes {
                let now = self.hands.clocks();
                woke |= slept(clocks, now);
                clocks = now;
            }
            if let Some(before) = &mut addresses {
                let now = self.hands.addresses();
                is_another |= std::mem::replace(before, now) != now;
            }
            // What was dialled before a sleep is of no use, and the wait was set then.
            if is_another || woke {
                self.look_at_the_net().await;
                self.backend.hurry(None);
            }
            if woke {
                self.ask_who();
            }
        }
    }

    /// Whether the net is back.
    async fn look_at_the_net(&self) -> bool {
        let away = |shown: &Shown| shown.managers.iter().any(|one| one.reach == Reach::Away);
        let offline = away(&self.now()) && self.hands.offline().await;
        let was = self.now().offline;
        self.change(|shown| shown.offline = offline);
        was && !offline
    }

    async fn watch_updates(&self, updates: &dyn Updates) {
        let mut state = updates.state();
        loop {
            let now = state.borrow_and_update().clone();
            self.change(|shown| {
                let is_new = matches!(now, Update::Done(_)) && shown.update != now;
                shown.update = now;
                if is_new {
                    notice(shown, "업데이트했습니다".into(), false, None);
                }
            });
            if state.changed().await.is_err() {
                return;
            }
        }
    }

    // The files.

    /// Looks at what is to do for a server, for the line, if its page is seen: else that
    /// is done when it is. An older look ends.
    fn look_at(self: &Arc<Self>, id: &Id) {
        let stop = self.stop.child_token();
        let number = {
            let mut state = lock(&self.state);
            if state.open.as_ref() != Some(id) {
                return;
            }
            state.number += 1;
            let look = (state.number, stop.clone());
            if let Some((_, before)) = state.looks.insert(id.clone(), look) {
                before.cancel();
            }
            state.number
        };
        let id = id.clone();
        self.goes_on(|inner| async move {
            let look = inner.look_through(&id, number, &stop);
            stop.run_until_cancelled(look).await;
        });
    }

    /// Writes what a look has found, unless there was another since, or the server is
    /// worked for. `found` hears which game the server has now.
    fn found(&self, id: &Id, number: u64, found: impl FnOnce(&mut Of, Option<Base>)) -> bool {
        let state = lock(&self.state);
        let works = state.job.as_ref().is_some_and(|job| job.id == *id);
        if works || state.looks.get(id).is_none_or(|(one, _)| *one != number) {
            return false;
        }
        self.change(|shown| {
            let card = shown.find(id).and_then(|(_, server)| server.card.as_ref());
            let now = card.map(base);
            if let Some(of) = shown.of.get_mut(id) {
                found(of, now);
            }
        });
        true
    }

    /// `stop` ends it, also where it waits for the turn of the folder.
    async fn look_through(self: &Arc<Self>, id: &Id, number: u64, stop: &CancellationToken) {
        let mine = self.change_mine_until(id, Change::Look, stop).await;
        let mine = mine.map(|done| done.list).unwrap_or_default();
        let Some(card) = self.card(id) else {
            return;
        };
        let known = self
            .shown
            .borrow()
            .of
            .get(id)
            .and_then(|of| of.pack.clone());
        let known = known.filter(|pack| pack.list == card.list);
        let is_new = known.is_none();
        let pack = match known {
            Some(pack) => pack,
            None => match self.pack_of(id).await {
                Ok(pack) => pack,
                Err(NetError::Away | NetError::NoNet) => return,
                Err(_) => {
                    self.found(id, number, |of, _| of.files = Files::Failed);
                    return;
                }
            },
        };
        let site = self.site(id);
        let mut tries = 1;
        let plan = loop {
            match self.hands.plan(&site, &pack, stop).await {
                Err(error) if is_held(&error) && tries < HELD => {
                    tries += 1;
                    sleep(HELD_FOR).await;
                }
                plan => break plan,
            }
        };
        let is_planned = plan.is_ok();
        let why_not = match &plan {
            Err(Error::FolderTaken) => Some(Failed::FolderTaken),
            Err(error) if is_held(error) => Some(Failed::Blocked),
            _ => None,
        };
        let asks_new = matches!(&plan, Ok(plan) if matches!(plan.ask, Ask::NewFromHost(_)));
        let mut asks_size = asks_new || plan.as_ref().is_ok_and(|plan| plan.ask == Ask::First);
        let of_which = base(&card);
        let mut size = None;
        let found = self.found(id, number, |of, now| {
            of.pack = Some(pack.clone());
            let of_the_folder = Some(Failed::FolderTaken);
            if why_not.is_some() || of.failed == of_the_folder {
                of.failed = why_not;
            }
            let Ok(plan) = plan else {
                of.files = Files::Failed;
                return;
            };
            of.fitted |= plan.ask != Ask::First;
            // The game itself can be still to come.
            asks_size |= matches!(of.failed, Some(Failed::Broken(_) | Failed::Disk(_)));
            let sized = of
                .sized
                .as_ref()
                .filter(|(one, _)| Some(one) == now.as_ref());
            size = sized.map(|(_, bytes)| *bytes);
            let plan = shared(&of.files, plan);
            of.files = Files::Known(Known {
                plan,
                game_bytes: size,
            });
        });
        if found && is_new {
            self.keep(id);
        }
        if !found || !is_planned || !asks_size || size.is_some() {
            return;
        }
        let dressed = mine.dress(&card);
        let sizes = self.hands.sizes(&site, &dressed, &pack, stop).await;
        self.found(id, number, |of, now| match (&mut of.files, sizes) {
            // It is looked at anew.
            _ if now.as_ref() != Some(&of_which) => {}
            (Files::Known(known), Ok(sizes)) => {
                known.game_bytes = Some(sizes.all());
                of.sized = Some((of_which, sizes.all()));
            }
            // Of a server that was played on the rest is told, as a part.
            (Files::Known(_), Err(_))
                if asks_new && !matches!(of.failed, Some(Failed::Broken(_) | Failed::Disk(_))) => {}
            // Nobody agrees to what cannot be told.
            _ => of.files = Files::Failed,
        });
    }

    /// Keeps the list of a server that was taken: the one there is now, so that the newest
    /// goes last.
    fn keep(self: &Arc<Self>, id: &Id) {
        let (inner, id) = (self.clone(), id.clone());
        self.handle.spawn_blocking(move || {
            let _one = lock(&inner.keeping);
            let of = inner.shown.borrow().of.get(&id).cloned();
            if let Some(pack) = of.and_then(|of| of.pack) {
                inner.hands.keep_pack(&id, &pack);
            }
        });
    }

    fn card(&self, id: &Id) -> Option<ServerCard> {
        let shown = self.shown.borrow();
        shown.find(id)?.1.card.clone()
    }

    /// The list of a server. A manager may not have it for a moment.
    async fn pack_of(&self, id: &Id) -> Result<Arc<Pack>, NetError> {
        let mut tries = 1;
        loop {
            // A manager can be there and still not answer.
            let asked = timeout(LIST, self.hands.pack(id)).await;
            let Ok(pack) = asked else {
                return Err(NetError::NotThere);
            };
            match pack {
                Err(NetError::NotThere) if tries < TRIES => {
                    tries += 1;
                    sleep(AGAIN).await;
                }
                pack => return pack.map(Arc::new),
            }
        }
    }

    // The work.

    /// Begins to work for a server, unless something is done already.
    fn begin(self: &Arc<Self>, then: Then) {
        self.begin_in(lock(&self.state), then);
    }

    fn begin_in(self: &Arc<Self>, mut state: MutexGuard<'_, State>, then: Then) {
        if state.job.is_some() || state.to_bin.contains(&then.id) {
            return;
        }
        state.number += 1;
        let number = state.number;
        let cancel = self.stop.child_token();
        state.job = Some(Job {
            number,
            id: then.id.clone(),
            cancel: cancel.clone(),
            starts: false,
        });
        state.then = None;
        self.change(|shown| {
            shown.doing = Some(Doing {
                id: then.id.clone(),
                step: Step::Checking,
                plays: then.plays,
                by_door: false,
                slow: false,
            });
            // Some of it may be there after this.
            shown.of.values_mut().for_each(|of| of.sized = None);
            if let Some(of) = shown.of.get_mut(&then.id) {
                of.failed = None;
                if let Some(left_out) = &mut of.left_out {
                    left_out.told = true;
                }
            }
        });
        let before = state.task.take();
        let inner = self.clone();
        // One that is stopped may write on for a while.
        let writing = self.writing();
        state.task = Some(self.handle.spawn(async move {
            // What was stopped may still be on its way to its end.
            if let Some(before) = before {
                let _ = before.await;
            }
            let ended = inner.work(&then, number, &cancel).await;
            // Before what it came to is shown, which says what goes on then.
            drop(writing);
            inner.end(then, number, ended);
        }));
    }

    /// Writes how far the work of this number is. `false` if it was stopped.
    fn step(&self, number: u64, step: Step) -> bool {
        let state = lock(&self.state);
        if state.job.as_ref().is_none_or(|job| job.number != number) {
            return false;
        }
        // Not by `change`, which copies all that is shown to tell whether it changed.
        self.shown.send_if_modified(|shown| match &mut shown.doing {
            Some(doing) if doing.step != step => {
                doing.step = step;
                true
            }
            _ => false,
        });
        true
    }

    /// Writes what came of the work of this number, unless it was stopped.
    fn came(&self, number: u64, came: impl FnOnce(&mut Shown)) -> Result<(), Stop> {
        let state = lock(&self.state);
        if state.job.as_ref().is_none_or(|job| job.number != number) {
            return Err(Stop::Cancelled);
        }
        self.change(came);
        Ok(())
    }

    /// What the manager says of a server that is worked for.
    fn card_now(&self, id: &Id) -> Result<ServerCard, Stop> {
        let shown = self.shown.borrow();
        // One that is not there any more has nothing to be told of.
        let (_, server) = shown.find(id).ok_or(Stop::Cancelled)?;
        server.card.clone().ok_or(Stop::Failed(Failed::Away))
    }

    /// The same, if all that was worked with is still so.
    fn unchanged(&self, id: &Id, listed: &Listed) -> Result<Option<ServerCard>, Stop> {
        let (link, card, _) = listed;
        let now = self.card_now(id)?;
        let same = self.shown.borrow().link(id) == *link
            && base(&now) == base(card)
            && (now.list, &now.ports) == (card.list, &card.ports);
        Ok(same.then_some(now))
    }

    /// What a manager says of a server, with the list that belongs to it: the one can be
    /// a moment before the other.
    async fn listed(&self, id: &Id, cancel: &CancellationToken) -> Result<Listed, Stop> {
        for _ in 0..TRIES {
            let link = self.shown.borrow().link(id);
            // It is gone for a moment where the link was changed.
            if let Err(Stop::Failed(_)) = self.card_now(id) {
                or_stop(cancel, sleep(AGAIN)).await?;
                continue;
            }
            let pack = or_stop(cancel, self.pack_of(id)).await?;
            let pack = pack.map_err(|error| Stop::Failed(not_had(&error)))?;
            let card = self.card_now(id)?;
            if card.list == pack.list {
                return Ok((link, card, pack));
            }
            or_stop(cancel, sleep(AGAIN)).await?;
        }
        self.card_now(id)?;
        Err(Stop::Failed(Failed::Files))
    }

    async fn work(
        self: &Arc<Self>,
        then: &Then,
        number: u64,
        cancel: &CancellationToken,
    ) -> Result<Done, Stop> {
        let site = self.site(&then.id);
        if then.plays {
            // Now, and not only after minutes of fetching.
            let session = or_stop(cancel, self.hands.session()).await?;
            session.map_err(Stop::Out)?;
        }
        let mut held = 1;
        let mut anew = 0;
        // How often friends were told of another way there while one was being chosen.
        let others = AtomicU32::new(0);
        while anew <= ANEW {
            let listed = self.listed(&then.id, cancel).await?;
            let done = self
                .work_once(then, &site, &listed, (number, &others), cancel)
                .await;
            match done {
                Ok(Some(done)) => return Ok(done),
                Ok(None) => {}
                // What went wrong was of what the server is no more.
                Err(Stop::Failed(_)) if self.is_outdated(&then.id, &listed) => {}
                // A virus scanner looks at what is new, and lets it go in a moment. A
                // game that was held so has not begun.
                Err(Stop::Failed(Failed::Blocked)) if held < HELD => {
                    held += 1;
                    self.has_not_begun(number);
                    if !self.step(number, Step::Checking) {
                        return Err(Stop::Cancelled);
                    }
                    or_stop(cancel, sleep(HELD_FOR)).await?;
                    continue;
                }
                Err(Stop::Failed(Failed::Gone(name, _))) => {
                    let (.., pack) = &listed;
                    return Err(Stop::Failed(Failed::Gone(name, pack.list)));
                }
                Err(stop) => return Err(stop),
            }
            anew += 1;
            if !self.step(number, Step::Checking) {
                return Err(Stop::Cancelled);
            }
        }
        Err(Stop::Failed(Failed::Files))
    }

    /// Whether the server is another than was worked with, or nothing is said of it now, and
    /// no game was started yet.
    fn is_outdated(&self, id: &Id, listed: &Listed) -> bool {
        let starts = lock(&self.state).job.as_ref().is_some_and(|job| job.starts);
        let now = self.unchanged(id, listed);
        !starts && matches!(now, Ok(None) | Err(Stop::Failed(_)))
    }

    /// All of it with one list and one version of the game. `None` if the server has
    /// others before the game is started.
    async fn work_once(
        self: &Arc<Self>,
        then: &Then,
        site: &Site,
        listed: &Listed,
        (number, others): (u64, &AtomicU32),
        cancel: &CancellationToken,
    ) -> Result<Option<Done>, Stop> {
        let Then {
            id, plays, agreed, ..
        } = then;
        let (link, card, pack) = listed;
        // It may set records right, which goes on though nobody waits for it any more.
        let plan = {
            let (hands, site, pack) = (self.hands.clone(), site.clone(), pack.clone());
            let cancel = cancel.clone();
            self.to_its_end(async move { hands.plan(&site, &pack, &cancel).await })
        };
        let plan = or_stop(cancel, plan).await?;
        let plan = plan.map_err(|_| Stop::Failed(Failed::Files))?;
        let plan = plan.map_err(|error| why(&error, Bytes::default()))?;
        let now = Consent {
            id: id.clone(),
            link: *link,
            list: pack.list,
            from_host: plan.from_host.clone(),
            off: site.own.off.clone(),
            game: then.game,
        };
        let is_new = plan.ask == Ask::First;
        let asks = (is_new || !plan.from_host.is_empty())
            && !agreed
                .as_ref()
                .is_some_and(|agreed| agreed.covers(&now, is_new));
        let by_hand = first_by_hand(&plan).is_some();
        self.came(number, |shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.pack = Some(pack.clone());
                of.files = Files::Known(Known {
                    plan: shared(&of.files, plan.clone()),
                    game_bytes: None,
                });
            }
        })?;
        self.keep(id);
        if asks || by_hand {
            return Err(Stop::Ask);
        }

        // The files of the game are not to be had while one runs. Nor do they come
        // because that one has ended since the friend agreed to less.
        let with_game = then.game && self.shown.borrow().playing.is_none();
        let own = or_stop(cancel, self.change_mine_until(id, Change::Follow, cancel)).await?;
        let own = own.map_err(|error| why(&error, Bytes::default()))?;
        let dressed = own.list.dress(card);
        let sizes = match with_game {
            true => {
                let sizes = self.hands.sizes(site, &dressed, pack, cancel);
                let sizes = or_stop(cancel, sizes).await?;
                sizes.map_err(|error| why(&error, Bytes::default()))?
            }
            false => Sizes::default(),
        };
        let meter = Arc::new(Meter::new(plan.bytes, sizes));
        let comes = meter.bytes().total;
        // Before the first byte, and not by one file after another.
        if comes > 0
            && let Some(free) = or_stop(cancel, self.hands.free()).await?
            && free < comes
        {
            return Err(Stop::Failed(Failed::Disk(Some(comes - free))));
        }
        self.step(number, meter.step(*plays));
        // Nobody else is asked, and nothing looked at anew, where nothing is to be done.
        let fitted = match plan.settled && !own.moved {
            true => fit::Fitted::default(),
            false => self.fit(site, pack, plan, number, cancel, &meter).await?,
        };
        meter.over(FILES);
        lock(&self.state).folder_looks.remove(id);
        self.came(number, |shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.fitted = true;
                of.there = Some(true);
                let files: Vec<String> = fitted.gone.iter().map(|one| one.name.clone()).collect();
                let before = of.left_out.take();
                let told =
                    before.is_some_and(|it| it.told && it.list == pack.list && it.files == files);
                of.left_out = (!files.is_empty()).then_some(LeftOut {
                    files,
                    list: pack.list,
                    told,
                });
                of.hand = None;
                if let Files::Known(known) = &mut of.files {
                    let plan = Arc::make_mut(&mut known.plan);
                    plan.ask = Ask::Nothing;
                    plan.fetch.clear();
                    plan.from_host.clear();
                    plan.bytes = 0;
                }
            }
        })?;
        // Nothing came where all that was to come is gone.
        let gone: u64 = fitted.gone.iter().map(|one| one.size).sum();
        let fetches = comes > gone;
        // The server asks for a pack of which nothing could be laid.
        if fitted.pack_unread {
            return Err(Stop::Failed(Failed::Files));
        }
        // What the server has by now can be what the friend has, too.
        let dressed = match fitted.changed {
            true => {
                let own = self.change_mine_until(id, Change::Follow, cancel);
                let own = or_stop(cancel, own).await?;
                let own = own.map_err(|error| why(&error, meter.bytes()))?;
                own.list.dress(card)
            }
            false => dressed,
        };
        if with_game {
            // What goes wrong here is of the game, and nothing the owner could mend.
            let wrong = |error: Error| match why(&error, meter.bytes()) {
                Stop::Failed(Failed::Files) => Stop::Failed(Failed::Game),
                why => why,
            };
            let (tx, rx) = unbounded_channel();
            let loader = self.hands.loader(&dressed, tx, cancel);
            let loader = self.hearing(number, &meter, LOADER, rx, loader).await;
            let loader = loader.map_err(wrong)?;
            meter.over(LOADER);
            let (tx, rx) = unbounded_channel();
            let set = self.hands.ready(site, &dressed, pack, loader, tx, cancel);
            let set = self.hearing(number, &meter, GAME, rx, set).await;
            let set = set.map_err(wrong)?;
            // It took its time: the server may be off by now, or another.
            let Some(now) = self.unchanged(id, listed)? else {
                return Ok(None);
            };
            if *plays && now.state == Runs::On {
                self.fetched(number, id, fetches)?;
                let set = (set, dressed);
                let number = (number, others);
                return self.play(then, site, listed, set, number, cancel).await;
            }
        }
        self.fetched(number, id, fetches)?;
        Ok(Some(Done::Fetched))
    }

    /// Starts a game that is ready. The way to the server is chosen only now.
    async fn play(
        self: &Arc<Self>,
        then: &Then,
        site: &Site,
        listed: &Listed,
        (set, dressed): (hands::Set, ServerCard),
        (number, others): (u64, &AtomicU32),
        cancel: &CancellationToken,
    ) -> Result<Option<Done>, Stop> {
        let id = &then.id;
        self.step(number, Step::Preparing);
        // From here until the game runs nobody changes what it reads.
        let folder = self.hands.folder(site);
        let turn = or_stop(cancel, fit::turn(&folder)).await?;
        // A mod of the friend's that was turned meanwhile can take another loader.
        let is_dressed = {
            let shown = self.shown.borrow();
            let of = shown.of.get(id);
            of.is_some_and(|of| of.mine.dress(&listed.1).loader == dressed.loader)
        };
        if !is_dressed {
            return Ok(None);
        }
        let session = or_stop(cancel, self.hands.session()).await?;
        let session = session.map_err(Stop::Out)?;
        let Some(now) = self.unchanged(id, listed)? else {
            return Ok(None);
        };
        if now.state != Runs::On {
            return Ok(Some(Done::Fetched));
        }
        // Chosen anew once if friends are told of another way meanwhile, and then the one
        // that does not hang on that.
        let by_link = others.load(Ordering::SeqCst) > 1;
        let anew = || {
            let last = self.card_now(id);
            if last.is_ok_and(|last| offer_of(&last) != offer_of(&now)) {
                others.fetch_add(1, Ordering::SeqCst);
            }
            Ok(None)
        };
        let way = or_stop(cancel, self.hands.way(id, &now, by_link)).await?;
        let Some(way) = way.map_err(|_| Stop::Failed(Failed::Away))? else {
            // The manager has said so on another stream than the card comes by.
            others.fetch_add(1, Ordering::SeqCst);
            let mut shown = self.shown.subscribe();
            let comes = shown.wait_for(|shown| {
                let last = shown.find(id).and_then(|(_, server)| server.card.as_ref());
                last.is_none_or(|last| offer_of(last) != offer_of(&now))
            });
            let _ = or_stop(cancel, timeout(COMES, comes)).await?;
            return Ok(None);
        };
        // That can take seconds, too.
        match self.unchanged(id, listed)? {
            Some(last) if last.state != Runs::On => return Ok(Some(Done::Fetched)),
            Some(last) if by_link || offer_of(&last) == offer_of(&now) => {}
            _ => return anew(),
        }
        // One can have come, or been turned on, since they were turned off.
        if then.without {
            let looked = self.change_mine(id, Change::Look).await;
            let looked = looked.map_err(|error| why(&error, Bytes::default()))?;
            if let Some(name) = looked.still_on.first() {
                drop(turn);
                self.is_on_still(id, name).await;
                return Err(Stop::Failed(Failed::Crash));
            }
        }
        let (_, _, pack) = listed;
        self.hands.before_start(site, &now, pack, &turn).await;
        // What the owner did meanwhile is seen once more: a game for what the server is no
        // more, or where the friend is not let in, is not started.
        match self.instead(id, listed, &now, by_link)? {
            Some(Some(done)) => return Ok(Some(done)),
            Some(None) => return anew(),
            None => {}
        }
        if !self.starts(number, way.door.is_some()) {
            return Err(Stop::Cancelled);
        }
        // And once more when the start is written down, right before the game runs.
        let offer = {
            let (work, id, listed, now) = (self.clone(), id.clone(), listed.clone(), now.clone());
            Arc::new(move || matches!(work.instead(&id, &listed, &now, by_link), Ok(None)))
        };
        let game = self.hands.go(set, way.address, &session, offer).await;
        if matches!(game, Err(Error::NoOffer)) {
            self.has_not_begun(number);
            // Where it is as before again, it is begun anew.
            return match self.instead(id, listed, &now, by_link)? {
                Some(Some(done)) => Ok(Some(done)),
                _ => anew(),
            };
        }
        let game = game.map_err(|error| why(&error, Bytes::default()))?;
        // It writes over the record of the one before.
        lock(&self.state).last_games.remove(id);
        drop(turn);
        lock(&self.choices).played(id);
        self.save();
        self.change(|shown| shown.last = Some(id.clone()));
        let playing = Playing {
            id: Some(id.clone()),
            by_door: way.door.is_some(),
            shut_out: false,
            taken: way.taken,
        };
        let named = now.address.as_deref().map(without_port);
        let ran = Ran {
            output: game.output(),
            report: None,
            token: Some(session.token),
            player: Some(session.player.name),
            addresses: named
                .map(str::to_owned)
                .into_iter()
                .chain([way.address.ip().to_string()])
                .collect(),
            why: None,
        };
        self.follow(game, playing, way.door, Some(number), ran);
        Ok(Some(Done::Started))
    }

    /// What is done in the place of the start of a game that was made ready for `now`,
    /// `None` if it is still to be started.
    fn instead(
        &self,
        id: &Id,
        listed: &Listed,
        now: &ServerCard,
        by_link: bool,
    ) -> Result<Option<Option<Done>>, Stop> {
        Ok(match self.unchanged(id, listed)? {
            Some(last) if last.state != Runs::On || last.let_in == Some(false) => {
                Some(Some(Done::Fetched))
            }
            // The way was chosen for this offer, and for these ports.
            Some(last) if by_link || offer_of(&last) == offer_of(now) => None,
            _ => Some(None),
        })
    }

    async fn fit(
        &self,
        site: &Site,
        pack: &Pack,
        plan: Plan,
        number: u64,
        cancel: &CancellationToken,
        meter: &Arc<Meter>,
    ) -> Result<fit::Fitted, Stop> {
        let told = meter.clone();
        let on = move |done, total| {
            told.grow(FILES, total);
            told.put(FILES, done);
        };
        let job = fit::Job {
            on: Arc::new(on),
            cancel: cancel.clone(),
        };
        // It ends by itself when it is stopped, and is waited for until then.
        let (_tx, unsaid) = unbounded_channel();
        let fitted = self.hands.fit(site, pack, plan, &job);
        let fitted = self.hearing(number, meter, FILES, unsaid, fitted).await;
        fitted.map_err(|error| why(&error, meter.bytes()))
    }

    /// Shows what `work` says of itself meanwhile.
    async fn hearing<T>(
        &self,
        number: u64,
        meter: &Meter,
        part: usize,
        mut said: UnboundedReceiver<Progress>,
        work: impl Future<Output = T>,
    ) -> T {
        tokio::pin!(work);
        let mut now = part;
        let mut hear = |said| match said {
            Progress::Step(Stage::Java) if part == GAME => {
                meter.over(GAME);
                now = JAVA;
            }
            Progress::Step(Stage::Setup | Stage::Finish) => {
                meter.is_new();
                self.step(number, Step::Preparing);
            }
            Progress::Bytes { done, .. } => meter.put(now, done),
            _ => {}
        };
        loop {
            tokio::select! {
                biased;
                Some(said) = said.recv() => hear(said),
                done = &mut work => {
                    // What it said last.
                    while let Ok(said) = said.try_recv() {
                        hear(said);
                    }
                    return done;
                }
                () = sleep(TOLD) => if meter.is_new() {
                    self.step(number, Step::Fetching(meter.bytes()));
                },
            }
        }
    }

    /// From here on the work is not stopped any more. `false` if it was.
    fn starts(&self, number: u64, by_door: bool) -> bool {
        let mut state = lock(&self.state);
        let Some(job) = state.job.as_mut().filter(|job| job.number == number) else {
            return false;
        };
        if job.cancel.is_cancelled() {
            return false;
        }
        job.starts = true;
        self.change(|shown| {
            if let Some(doing) = &mut shown.doing {
                doing.by_door = by_door;
                doing.step = Step::Starting;
            }
        });
        true
    }

    /// The game was not started after all: the work can be stopped again.
    fn has_not_begun(&self, number: u64) {
        let mut state = lock(&self.state);
        if let Some(job) = state.job.as_mut().filter(|job| job.number == number) {
            job.starts = false;
            // Nor does it go through the launcher.
            self.change(|shown| {
                if let Some(doing) = &mut shown.doing {
                    doing.by_door = false;
                }
            });
        }
    }

    /// Notes for the downloads that all of a server is there.
    fn fetched(&self, number: u64, id: &Id, fetches: bool) -> Result<(), Stop> {
        self.came(number, |shown| {
            if fetches {
                shown.fetched.retain(|one| one != id);
                shown.fetched.push(id.clone());
            }
        })
    }

    /// The work is over, or has become a game.
    fn end(self: &Arc<Self>, then: Then, number: u64, ended: Result<Done, Stop>) {
        let id = then.id.clone();
        {
            let mut state = lock(&self.state);
            if state.job.as_ref().is_none_or(|job| job.number != number) {
                drop(state);
                // It was stopped, and only now nothing changes there any more.
                self.drop_gone();
                return self.look_at(&id);
            }
            if let Ok(Done::Started) = ended {
                // Until its window is there.
                return;
            }
            state.job = None;
            if let Err(Stop::Out(_)) = ended {
                state.then = Some(then);
            }
            self.change(|shown| {
                shown.doing = None;
                match ended {
                    Err(Stop::Out(out)) => {
                        shown.login = Login::Out(Some(out));
                        shown.helped = false;
                    }
                    Err(Stop::Failed(failed)) => {
                        let manager = shown.find(&id).map(|(manager, _)| manager.reach);
                        let failed = match (failed, manager) {
                            (Failed::Away, Some(Reach::There { .. })) => Failed::Way,
                            (failed, _) => failed,
                        };
                        put_failure(shown, &id, failed);
                    }
                    _ => {}
                }
            });
        }
        // It may have gone while it was worked for.
        self.drop_gone();
        self.look_at(&id);
    }

    /// The server is looked at once what was stopped has ended, see [`Inner::end`].
    fn stop_work(&self) {
        lock(&self.state).then = None;
        self.stop_work_where(|_| true);
    }

    /// Stops the work if it is such.
    fn stop_work_where(&self, such: impl FnOnce(&Job) -> bool) {
        let mut state = lock(&self.state);
        // A game that is there is not ended by the launcher.
        let Some(job) = state.job.take_if(|job| !job.starts && such(job)) else {
            return;
        };
        job.cancel.cancel();
        self.change(|shown| {
            let doing = shown.doing.take();
            let starts = doing.is_some_and(|doing| {
                doing.plays && matches!(doing.step, Step::Checking | Step::Preparing)
            });
            if starts {
                notice(shown, "게임 켜기를 취소했습니다".into(), false, None);
            }
        });
    }

    // The game.

    /// A game that was started before the launcher was.
    fn find_running(self: &Arc<Self>) {
        let Some((folder, game)) = self.hands.running() else {
            return;
        };
        let id = {
            let shown = self.shown.borrow();
            let mut all = shown.of.iter();
            all.find(|(_, of)| same(&of.folder, &folder))
                .map(|(id, _)| id.clone())
        };
        let playing = Playing {
            id,
            ..Playing::default()
        };
        self.change(|shown| shown.playing = Some(playing.clone()));
        let ran = Ran {
            output: game.output(),
            player: self.now().player.map(|player| player.name),
            ..Ran::default()
        };
        self.follow(game, playing, None, None, ran);
    }

    /// Watches a game to its end, and keeps its door open until then. `number` is that
    /// of the work that has started it, which is over once the game is seen.
    fn follow(
        self: &Arc<Self>,
        mut game: Box<dyn hands::Runs>,
        playing: Playing,
        door: Option<Box<dyn Any + Send + Sync>>,
        number: Option<u64>,
        ran: Ran,
    ) {
        self.goes_on(|inner| async move {
            let mut number = number;
            let began = Instant::now();
            loop {
                let Look {
                    window,
                    shut_out,
                    ended,
                    // Its window counts only until the work that started it is over.
                } = game.look(number.is_some()).await;
                if (window || ended.is_some() || began.elapsed() >= NO_WINDOW)
                    && let Some(number) = number.take()
                {
                    inner.is_there(number, &playing);
                }
                if let Some(shut_out) = shut_out {
                    inner.change(|shown| {
                        if let Some(playing) = &mut shown.playing {
                            playing.shut_out = shut_out;
                        }
                    });
                }
                if let Some(ended) = ended {
                    drop(door);
                    inner.hands.game_ended().await;
                    let mut ran = ran;
                    if let Ended::Failed { report } = &ended {
                        ran.report.clone_from(report);
                        ran.why = inner.hands.why_it_failed(ran.clone()).await;
                    }
                    inner.game_over(playing.id, ended, ran);
                    return;
                }
                if number.is_some() && began.elapsed() >= SLOW {
                    inner.takes_its_time();
                }
                sleep(LOOK).await;
                // One whose window was seen, or given up, is left alone until it has
                // something to say: beside a game the launcher is to cost nothing.
                if number.is_none() {
                    game.changed().await;
                }
            }
        });
    }

    fn takes_its_time(&self) {
        self.shown.send_if_modified(|shown| match &mut shown.doing {
            Some(doing) if doing.step == Step::Starting && !doing.slow => {
                doing.slow = true;
                true
            }
            _ => false,
        });
    }

    fn is_there(&self, number: u64, playing: &Playing) {
        let mut state = lock(&self.state);
        state.job.take_if(|job| job.number == number);
        self.change(|shown| {
            shown.doing = None;
            shown.playing = Some(playing.clone());
        });
    }

    fn game_over(self: &Arc<Self>, id: Option<Id>, ended: Ended, ran: Ran) {
        let broke = broke(&ran);
        if let (Some(id), Ended::Failed { .. }) = (&id, &ended) {
            // Before it is told that there is one.
            lock(&self.state).last_games.insert(id.clone(), ran);
        }
        self.change(|shown| {
            let playing = shown.playing.take();
            let shut_out = playing.is_some_and(|playing| playing.shut_out);
            if let Some(of) = id.as_ref().and_then(|id| shown.of.get_mut(id)) {
                of.failed = match ended {
                    Ended::Failed { .. } => Some(broke),
                    Ended::Fine if shut_out => Some(Failed::ShutOut),
                    Ended::Fine => None,
                };
            }
        });
        // It may have gone while it was played on.
        self.drop_gone();
        if let Some(id) = id {
            self.look_at(&id);
        }
    }

    // The account.

    /// What waits for the sign-in is given up if it is of another server than this one,
    /// where the friend does something now.
    fn waits_only_for(&self, id: &Id) {
        lock(&self.state).then.take_if(|then| then.id != *id);
    }

    /// What waits for it goes on after it only if it is of the server `of`, where the
    /// friend asks for it.
    fn begin_sign_in(self: &Arc<Self>, of: Option<&Id>) {
        let (number, cancel) = {
            let mut state = lock(&self.state);
            state.then.take_if(|then| Some(&then.id) != of);
            state.number += 1;
            let number = state.number;
            let cancel = self.stop.child_token();
            if let Some((_, before)) = state.signing.replace((number, cancel.clone())) {
                before.cancel();
            }
            (number, cancel)
        };
        self.change(|shown| {
            shown.login = Login::Asking;
            shown.helped = false;
        });
        let inner = self.clone();
        self.handle.spawn(async move {
            let signed = inner.hands.sign_in(&cancel).await;
            inner.signed(number, signed);
        });
    }

    fn signed(self: &Arc<Self>, number: u64, signed: Result<Player, Out>) {
        let mut state = lock(&self.state);
        // Only the newest is heard.
        if state.signing.as_ref().is_none_or(|(one, _)| *one != number) {
            return;
        }
        state.signing = None;
        // Shown before the next one can begin: what it shows is not written over.
        match signed {
            Err(out) => self.change(|shown| {
                shown.login = Login::Out(Some(out));
                // The browser is in front. What went wrong is told where one signs in.
                notice(shown, String::new(), true, None);
            }),
            Ok(player) => {
                let told = player.clone();
                self.change(|shown| {
                    let text = format!("{} 로그인했습니다", to(&player.name));
                    notice(shown, text, true, None);
                    if shown.player.as_ref() != Some(&player) {
                        shown.managers.iter_mut().for_each(forget_let_in);
                    }
                    shown.player = Some(player);
                    shown.login = Login::In;
                });
                drop(state);
                self.backend.tell_me(Some(told));
                // Only now: the friend may have wanted something else meanwhile.
                let mut state = lock(&self.state);
                if let Some(then) = state.then.take() {
                    self.begin_in(state, then);
                }
            }
        }
    }

    /// Asks once more whether the account is let in, where it could not be told. What was
    /// to be done goes on only if it is of the server `of`, where the friend asks.
    fn ask_the_account(self: &Arc<Self>, of: Option<&Id>) {
        let cancel = self.stop.child_token();
        let number = {
            let mut state = lock(&self.state);
            state.then.take_if(|then| Some(&then.id) != of);
            state.number += 1;
            let number = state.number;
            let asked = (number, cancel.clone());
            if let Some((_, before)) = state.signing.replace(asked) {
                before.cancel();
            }
            self.change(|shown| shown.login = Login::Checking);
            number
        };
        self.goes_on(|inner| async move {
            // One that is given up while it waits is never asked. One that has begun goes
            // to its end: what it brings of the account is kept.
            let Some(asking) = cancel.run_until_cancelled(inner.asking.lock()).await else {
                return;
            };
            // It can be given up in the very moment its turn comes.
            if cancel.is_cancelled() {
                return;
            }
            let session = inner.hands.session().await;
            drop(asking);
            let mut state = lock(&inner.state);
            // The friend may have signed out or in anew by now.
            if state.signing.take_if(|(one, _)| *one == number).is_none() {
                return;
            }
            inner.change(|shown| {
                shown.login = match session {
                    Ok(_) => Login::In,
                    Err(out) => Login::Out(Some(out)),
                };
            });
            if inner.now().login == Login::In
                && let Some(then) = state.then.take()
            {
                inner.begin_in(state, then);
            }
        });
    }

    // Files that are downloaded by hand.

    fn open_page(self: &Arc<Self>, id: &Id) {
        let web = match self.shown.borrow().of.get(id).map(|of| &of.files) {
            Some(Files::Known(known)) => first_by_hand(&known.plan).cloned(),
            _ => None,
        };
        let Some(web) = web else {
            return;
        };
        let number = {
            let mut state = lock(&self.state);
            state.number += 1;
            let number = state.number;
            state.waits.insert(id.clone(), number);
            number
        };
        self.hand(id, number, web.sha512, HandStage::Waiting);
        let id = id.clone();
        self.goes_on(|inner| async move {
            // Begun before the page is opened: what is there already is not new.
            let begun = inner.watching().await;
            // The window may have been closed meanwhile.
            if lock(&inner.state).waits.get(&id) != Some(&number) {
                return;
            }
            inner.hands.browse(&web.page);
            let Some(mut watching) = begun else {
                inner.hand(&id, number, web.sha512, HandStage::Missing);
                return;
            };
            // Those that did not fit or could not be read, as they were then.
            let mut others = HashMap::new();
            // Only the time the page was seen counts.
            let mut time = Duration::ZERO;
            let mut told_nothing = false;
            loop {
                sleep(CAME).await;
                if !inner.until_seen(&id, number).await {
                    return;
                }
                let Some((came, again)) = inner.came_since(watching).await else {
                    return;
                };
                watching = again;
                time += CAME;
                let is_time = !told_nothing && time >= NOTHING_CAME;
                told_nothing |= is_time;
                // That the friend picked another says more.
                let mut wrong = is_time && !inner.has_picked_another(&id);
                for file in came {
                    let stamp = watching.watching.stamp(&file.name);
                    if others.get(&file.path) == Some(&stamp) {
                        continue;
                    }
                    if file.size == web.size && inner.hands.is_it(&file.path, web.sha512).await {
                        let came = HandStage::Came(file.path);
                        if !inner.hand(&id, number, web.sha512, came) {
                            return;
                        }
                        // They have opened the page for just that.
                        if inner.put_in(&id, None) {
                            return;
                        }
                        // The files are being looked at just now: it is seen once more.
                        inner.hand(&id, number, web.sha512, HandStage::Waiting);
                        continue;
                    }
                    others.insert(file.path, stamp);
                    wrong = true;
                }
                let goes_on = match wrong {
                    true => inner.hand(&id, number, web.sha512, HandStage::Missing),
                    false => lock(&inner.state).waits.get(&id) == Some(&number),
                };
                // One step more: what is found at the end is seen a second time.
                if !goes_on || time > LOOKED_FOR {
                    return;
                }
            }
        });
    }

    /// Rests while the page of `id` is not seen, which costs nothing. `false` if the
    /// wait of this number is over by then.
    async fn until_seen(&self, id: &Id, number: u64) -> bool {
        let mut seen = self.seen.subscribe();
        loop {
            let here = seen.borrow_and_update().as_ref() == Some(id);
            {
                let state = lock(&self.state);
                if state.waits.get(id) != Some(&number) {
                    return false;
                }
            }
            if here {
                return true;
            }
            if seen.changed().await.is_err() {
                return false;
            }
        }
    }

    /// What the folder of downloads has now, `None` if it cannot be read. It is walked
    /// through no more than once in a step, however many wait: who comes meanwhile takes
    /// what was found. `now` for one who begins, to whom nothing that is there is new.
    async fn walk(&self, folder: &Path, now: bool) -> Option<Arc<web_files::Listed>> {
        // Held over the walk, so that who comes then waits for it.
        let mut last = self.walked.lock().await;
        if let Some((at, there)) = &*last
            && !now
            && at.elapsed() < CAME
        {
            return Some(there.clone());
        }
        let at = Instant::now();
        let (hands, folder) = (self.hands.clone(), folder.to_path_buf());
        let walked = tokio::task::spawn_blocking(move || hands.walk(&folder));
        let there = Arc::new(walked.await.ok().flatten()?);
        *last = Some((at, there.clone()));
        Some(there)
    }

    /// Begins to watch the folder of downloads: what is there now is never new.
    async fn watching(&self) -> Option<Downloading> {
        let folder = self.hands.downloads()?;
        let there = self.walk(&folder, true).await?;
        Some(Downloading {
            watching: Watching::among(&folder, &there),
            folder,
        })
    }

    /// What has come into the folder since it was begun to be watched.
    async fn came_since(&self, mut one: Downloading) -> Option<(Vec<WebFile>, Downloading)> {
        let there = self.walk(&one.folder, false).await;
        let looked = tokio::task::spawn_blocking(move || {
            let found = one.watching.new_among(there.as_deref());
            (found, one)
        });
        looked.await.ok()
    }

    fn has_picked_another(&self, id: &Id) -> bool {
        let shown = self.shown.borrow();
        let hand = shown.of.get(id).and_then(|of| of.hand.as_ref());
        hand.is_some_and(|hand| hand.stage == HandStage::Wrong)
    }

    /// Writes how far a file by hand is, if it is still waited for by this number. What
    /// came of another file takes nothing from one that is there.
    fn hand(&self, id: &Id, number: u64, sha512: [u8; 64], stage: HandStage) -> bool {
        self.hand_without(None, id, number, sha512, stage)
    }

    /// The same, where `gone` was looked for and is not there any more.
    fn hand_without(
        &self,
        gone: Option<&PathBuf>,
        id: &Id,
        number: u64,
        sha512: [u8; 64],
        stage: HandStage,
    ) -> bool {
        let state = lock(&self.state);
        if state.waits.get(id) != Some(&number) {
            return false;
        }
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                let has = of.hand.as_ref().filter(|hand| hand.sha512 == sha512);
                let has = has
                    .and_then(|hand| hand.stage.file())
                    .filter(|has| Some(*has) != gone);
                let stays = has.is_some_and(|has| match &stage {
                    HandStage::Wrong | HandStage::Missing => true,
                    HandStage::NotStored(file) => file != has,
                    HandStage::Waiting | HandStage::Came(_) => false,
                });
                if !stays {
                    of.hand = Some(Hand { sha512, stage });
                }
            }
        });
        true
    }

    /// Puts in this file or the one that came. `false` if it cannot be told now whether
    /// one is waited for.
    fn put_in(self: &Arc<Self>, id: &Id, file: Option<PathBuf>) -> bool {
        let (pack, came, sha512) = {
            let shown = self.shown.borrow();
            let Some(of) = shown.of.get(id) else {
                return false;
            };
            let came = of.hand.as_ref().and_then(|hand| hand.stage.file().cloned());
            let web = match &of.files {
                Files::Known(known) => first_by_hand(&known.plan).map(|web| web.sha512),
                _ => None,
            };
            (of.pack.clone(), came, web)
        };
        let (Some(pack), Some(file), Some(sha512)) = (pack, file.or(came.clone()), sha512) else {
            return false;
        };
        // Until the right one is there the other way to it stays open: a download that is
        // waited for can still come.
        let number = {
            let mut state = lock(&self.state);
            state.number += 1;
            let new = state.number;
            *state.waits.entry(id.clone()).or_insert(new)
        };
        let id = id.clone();
        let inner = self.clone();
        let putting = self.putting(&id);
        self.to_its_end(async move {
            let _putting = putting;
            let site = inner.site(&id);
            match inner.hands.take(&site, &pack, &file).await {
                Ok(true) => {
                    {
                        let mut state = lock(&inner.state);
                        // The page can have been opened anew, for another file as well.
                        if state.waits.get(&id) == Some(&number) {
                            state.waits.remove(&id);
                            inner.change(|shown| {
                                if let Some(of) = shown.of.get_mut(&id) {
                                    of.hand = None;
                                }
                            });
                        }
                    }
                    inner.look_at(&id);
                }
                failed => {
                    // One that cannot be read is as good as none. All else goes wrong only
                    // where it is written to.
                    let is_gone = match &failed {
                        Err(Error::Core(mcsm_core::Error::Io { path, .. })) => *path == file,
                        Ok(_) => came.as_ref() == Some(&file),
                        _ => false,
                    };
                    let gone = is_gone.then_some(&file);
                    let stage = match failed {
                        _ if is_gone => HandStage::Missing,
                        Ok(_) => HandStage::Wrong,
                        Err(_) => HandStage::NotStored(file.clone()),
                    };
                    inner.hand_without(gone, &id, number, sha512, stage);
                }
            }
        });
        true
    }

    // Taking servers out.

    /// Whether the server is worked for or played on.
    fn is_busy(&self, id: &Id) -> bool {
        self.shown
            .borrow()
            .of
            .get(id)
            .is_some_and(|of| of.moves > 0)
            || self.works_for(id)
    }

    fn works_for(&self, id: &Id) -> bool {
        let shown = self.shown.borrow();
        shown.does(id) || shown.plays(id)
    }

    /// Notes that another folder is being looked at for its game, or is no more.
    fn moves(&self, id: &Id, begins: bool) {
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.moves = match begins {
                    true => of.moves + 1,
                    false => of.moves.saturating_sub(1),
                };
            }
        });
    }

    /// Off the thread that asks: a drive that is gone can take long to say so.
    fn look_for_folder(self: &Arc<Self>, id: &Id) {
        let (inner, id) = (self.clone(), id.clone());
        let number = {
            let mut state = lock(&self.state);
            state.number += 1;
            let number = state.number;
            state.folder_looks.insert(id.clone(), number);
            number
        };
        self.handle.spawn(async move {
            let folder = inner.hands.folder(&inner.site(&id));
            let is_there = inner.hands.is_there(&folder).await;
            // A slow one says no more what is there once another has begun.
            let state = lock(&inner.state);
            if state.folder_looks.get(&id) != Some(&number) {
                return;
            }
            let is_that = |of: &Of| of.folder == folder && of.there != Some(is_there);
            if inner.now().of.get(&id).is_some_and(is_that) {
                inner.change(|shown| {
                    if let Some(of) = shown.of.get_mut(&id).filter(|of| is_that(of)) {
                        of.there = Some(is_there);
                    }
                });
            }
        });
    }

    async fn change_folder(self: &Arc<Self>, id: &Id, folder: PathBuf) -> Moved {
        let _one = self.folders.lock().await;
        // It may have been begun to work for it meanwhile, or it was taken out.
        let stays = || self.works_for(id) || lock(&self.choices).of(id).hidden;
        if stays() || self.is_of_another(id, folder.clone()).await {
            return Moved::No;
        }
        let can = self.hands.can_hold(&folder).await;
        if can != Moved::Done {
            return can;
        }
        let before = self.hands.folder(&self.site(id));
        let left = self.hands.holds_something(&before).await;
        if stays() {
            return Moved::No;
        }
        self.set(id, |own| own.folder = Some(folder));
        // What was wrong was of the one before.
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                let of_folder =
                    |failed: &mut Failed| matches!(failed, Failed::Folder | Failed::FolderTaken);
                of.failed.take_if(of_folder);
            }
        });
        self.look_at(id);
        self.look_for_folder(id);
        match left {
            true => Moved::LeftSome,
            false => Moved::Done,
        }
    }

    /// Shows servers of a manager again that were taken out, each of which has its place from
    /// then on. `false` if the manager is being removed, which is too late.
    fn show_again(
        self: &Arc<Self>,
        host: [u8; 32],
        which: impl FnOnce(&Choices) -> Vec<Id>,
    ) -> bool {
        let (mut owns, mut came) = (Vec::new(), false);
        let taken = take_back(&self.state, host, |state| {
            let mut choices = lock(&self.choices);
            for id in which(&choices) {
                let mut own = choices.of(&id);
                own.hidden = false;
                choices.set(&id, own.clone());
                state.leaving.remove(&id);
                owns.push((id, own));
            }
            let keys = owns.iter().map(|(id, _)| id.key());
            came = lock(&self.order).came(keys.collect());
        });
        if came {
            self.write_order_soon();
        }
        if taken {
            let folders: Vec<PathBuf> = owns
                .iter()
                .map(|(id, own)| {
                    self.hands.folder(&Site {
                        id: id.clone(),
                        own: own.clone(),
                        others: Vec::new(),
                    })
                })
                .collect();
            self.change(|shown| {
                for ((id, own), folder) in owns.into_iter().zip(folders) {
                    if let Some(of) = shown.of.get_mut(&id) {
                        of.own = own;
                        of.folder = folder;
                    }
                }
            });
            self.save();
            self.merge();
        }
        taken
    }

    /// Whoever holds the state sees a server that can be put back either among those that
    /// are leaving, or not hidden: it is among them before it is hidden, and until it is
    /// not.
    fn hide(self: &Arc<Self>, id: &Id) {
        let number = {
            let mut state = lock(&self.state);
            state.then.take_if(|then| then.id == *id);
            state.number += 1;
            let number = state.number;
            state.leaving.insert(id.clone(), number);
            number
        };
        self.set(id, |own| own.hidden = true);
        self.merge();
        let id = id.clone();
        self.goes_on(|inner| async move {
            sleep(TAKEN_BACK).await;
            // Each has its own time, whatever is done with the others.
            let is_over = {
                let mut state = lock(&inner.state);
                let is_over = state.leaving.get(&id) == Some(&number);
                if is_over {
                    state.leaving.remove(&id);
                }
                is_over
            };
            if is_over {
                inner.forget_the_taken_out().await;
            }
        });
    }

    /// Forgets all that was chosen for a server and takes it out: the next time it is a
    /// folder of the launcher's own again. Of one that its owner has hidden by now all
    /// stays for when it is back, and it is `false`.
    fn clear(self: &Arc<Self>, id: &Id) -> bool {
        let own = Own {
            hidden: true,
            ..Own::default()
        };
        let managers = self.backend.managers();
        {
            // The list itself, which may be ahead of what is shown. It cannot change while
            // it is borrowed.
            let managers = managers.borrow();
            if !managers.iter().flat_map(ids).any(|one| one == *id) {
                return false;
            }
            lock(&self.choices).set(id, own.clone());
        }
        self.show_own(id, own);
        true
    }

    /// Forgets the managers of which every server was taken out, and the places of all
    /// that were, but nothing of what can be put back still. A manager stays for any server
    /// of it that the friend did not take out, also one that it does not list now: it is
    /// hidden by its owner, and nobody can tell for how long.
    async fn forget_the_taken_out(self: &Arc<Self>) {
        let managers = self.backend.managers().borrow().clone();
        for host in managers.iter().map(|one| one.host) {
            let _one = self.members.lock().await;
            // Looked at only now: one of them may be shown again, or the link be put in
            // anew. The list and the places are of one moment, see `merge`.
            let all_hidden = is_going(&self.state, host, |state| {
                let managers = self.backend.managers().borrow().clone();
                let choices = lock(&self.choices);
                let is_out = |id: Id| choices.of(&id).hidden && !state.leaving.contains_key(&id);
                let mut ids = managers.iter().filter(|one| one.host == host).flat_map(ids);
                // One that can be put back may be hidden by its owner just now.
                let waits = state.leaving.keys().any(|id| id.host == host);
                let is_left = |key: &str| {
                    let id = Id::from_key(key).filter(|id| id.host == host);
                    id.is_some_and(|id| !is_out(id))
                };
                !waits
                    && ids.next().is_some_and(is_out)
                    && ids.all(is_out)
                    && !lock(&self.order).may_have(is_left)
            });
            let removed = all_hidden && self.backend.remove(host).await.is_ok();
            lock(&self.state).going = None;
            if removed {
                // The next link of theirs shows them all.
                lock(&self.choices).show_all(&host);
                self.save();
                let putting: HashSet<Id> = lock(&self.state).putting.values().cloned().collect();
                self.change(|shown| {
                    shown
                        .of
                        .retain(|id, _| id.host != host || putting.contains(id));
                });
            }
        }
        self.forget_places();
    }

    /// Once at the start: what no server of the friend's has any more goes from the
    /// store, but nothing while a game is started or there.
    async fn tidy_the_store(self: &Arc<Self>) {
        let managers = self.backend.managers().borrow().clone();
        let had = {
            let choices = lock(&self.choices);
            let kept = managers.iter().flat_map(ids);
            let kept = kept.filter(|id| !choices.of(id).hidden);
            let folders = choices.folders();
            fit::Had {
                kept: kept.map(|id| (id.host, id.server)).collect(),
                folders: folders
                    .map(|(id, folder)| (id.host, id.server.clone(), folder.clone()))
                    .collect(),
            }
        };
        let inner = self.clone();
        let busy = move || {
            let starts = lock(&inner.state)
                .job
                .as_ref()
                .is_some_and(|job| job.starts);
            starts || inner.shown.borrow().playing.is_some()
        };
        self.hands.tidy(had, Box::new(busy)).await;
    }

    /// The folders of the games of all other servers, also of those that are out of the
    /// list or gone.
    fn folders_of_others(&self, id: &Id) -> Vec<PathBuf> {
        let shown = self.shown.borrow();
        let others = shown.of.iter().filter(|(one, _)| *one != id);
        let mut folders: Vec<PathBuf> = others.map(|(_, of)| of.folder.clone()).collect();
        let gone = lock(&self.gone);
        let others = gone.iter().filter(|(one, _)| *one != id);
        folders.extend(others.map(|(_, folder)| folder.clone()));
        folders
    }

    /// Whether another server has its game in this folder.
    async fn is_of_another(&self, id: &Id, folder: PathBuf) -> bool {
        let others = self.folders_of_others(id);
        let is_one = move || others.iter().any(|one| hands::overlap(one, &folder));
        tokio::task::spawn_blocking(is_one).await.unwrap_or(true)
    }

    /// Sends the folder of a game to the Recycle Bin, and takes its server out.
    /// Only the one the friend saw: by now it can be another, about which they are asked
    /// anew.
    async fn send_to_bin(self: &Arc<Self>, id: &Id, seen: Seen) {
        let _one = self.folders.lock().await;
        let site = self.site(id);
        // Its owner can hide it meanwhile, and then it is not the friend's to delete.
        let is_listed = || self.now().find(id).is_some();
        let is_taken = self.is_of_another(id, seen.folder.clone()).await;
        let gone = match seen.there {
            _ if !is_listed() || is_taken => Err(Error::FolderTaken),
            OnDisk::Folder(mark) if self.hands.folder(&site) == seen.folder => {
                let (inner, id) = (self.clone(), id.clone());
                let listed = Box::new(move || inner.shown.borrow().find(&id).is_some());
                self.hands.to_bin(&site, mark, listed).await
            }
            _ => Err(Error::OtherFolder),
        };
        match gone {
            Ok(()) => {}
            Err(Error::OtherFolder) if is_listed() => {
                let number = {
                    let mut state = lock(&self.state);
                    state.number += 1;
                    state.number
                };
                return self.change(|shown| {
                    shown.asks_anew.retain(|(_, one)| one != id);
                    shown.asks_anew.push((number, id.clone()));
                });
            }
            Err(_) => return self.tell("게임 폴더를 휴지통으로 보내지 못했습니다"),
        }
        {
            let mut state = lock(&self.state);
            state.folder_looks.remove(id);
            // What it finds was of the folder that is gone.
            state.give_up_look(id);
        }
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.left_out = None;
                of.fitted = false;
                of.there = Some(false);
                of.files = Files::Unknown;
                of.failed = None;
                of.sized = None;
            }
        });
        if self.clear(id) {
            self.hide(id);
        }
        self.tell("게임 폴더를 휴지통으로 보냈습니다");
    }

    /// `false` if `only_known` and its manager is not in the list: nothing is done then.
    async fn add(self: &Arc<Self>, invite: Invite, only_known: bool) -> Result<bool> {
        let host = invite.host;
        let _one = self.members.lock().await;
        let added = if only_known {
            // It touches nothing of the links before unless its manager is there.
            let Some(added) = self.backend.add_known(invite).await? else {
                return Ok(false);
            };
            let mut state = lock(&self.state);
            state.number += 1;
            let link = state.number;
            state.last_link = link;
            // Where its servers are still waited for, it leads to them.
            if let Some(awaited) = state.awaited.get_mut(&host) {
                *awaited = link;
            }
            added
        } else {
            // Before it is added: it can answer at once.
            let before = {
                let mut state = lock(&self.state);
                state.number += 1;
                state.last_link = state.number;
                let link = state.number;
                state.awaited.insert(host, link)
            };
            let added = self.backend.add(invite).await;
            if !matches!(added, Ok(Added::New)) {
                let mut state = lock(&self.state);
                match before {
                    Some(before) => state.awaited.insert(host, before),
                    None => state.awaited.remove(&host),
                };
            }
            added?
        };
        if added == Added::Refused {
            // All stays as it is.
            self.tell(REFUSED);
            return Ok(true);
        }
        let before: HashSet<Id> = self.now().servers().map(|(id, ..)| id).collect();
        if added != Added::Same {
            let number = {
                let mut state = lock(&self.state);
                state.number += 1;
                state.number
            };
            self.change(|shown| {
                shown.links.insert(host, number);
            });
        }
        // Taken before the choices are held, see `clear`.
        let listed: HashMap<Id, usize> = {
            let managers = self.backend.managers();
            let managers = managers.borrow();
            managers.iter().flat_map(ids).zip(0..).collect()
        };
        // Nobody removes it meanwhile, see `members`.
        self.show_again(host, |choices| {
            let mut hidden = choices.hidden_of(&host);
            // As they are listed, and then those that their owner hides now.
            hidden.sort_by_cached_key(|id| {
                let at = listed.get(id).copied();
                (at.unwrap_or(usize::MAX), id.key())
            });
            hidden
        });
        if added == Added::New {
            // It is told of once its servers are known.
            return Ok(true);
        }
        let back: Vec<Id> = self
            .now()
            .servers()
            .map(|(id, ..)| id)
            .filter(|id| id.host == host && !before.contains(id))
            .collect();
        match added {
            Added::Changed => self.tell("초대 링크를 바꿨습니다"),
            Added::Later => self.tell("서버에 연결되면 초대 링크를 바꿉니다"),
            _ if back.is_empty() => self.tell("이미 있는 서버입니다"),
            _ => self.tell_of_new(&back, true),
        }
        Ok(true)
    }
}

#[async_trait]
impl Desk for Work {
    fn shown(&self) -> watch::Receiver<Shown> {
        self.0.shown.subscribe()
    }

    fn look(&self, id: &Id) {
        {
            let mut state = lock(&self.0.state);
            // What the page before has asked for is asked no more.
            if let Some(before) = state.open.replace(id.clone())
                && before != *id
            {
                state.give_up_look(&before);
            }
            state.lists.remove(id);
        }
        self.0.seen.send_replace(Some(id.clone()));
        self.0.follow_the_list();
        self.0.ask_who();
    }

    fn leave(&self, closed: bool) {
        let mut state = lock(&self.0.state);
        if closed {
            // What is waited for is given up with the window, also what a wait does
            // just now. A file that is there goes in all the same, and what comes of it
            // has to be told: until then its line has no button.
            self.0.change(|shown| {
                state.waits.retain(|id, _| {
                    let hand = shown.of.get(id).and_then(|of| of.hand.as_ref());
                    hand.is_some_and(|hand| matches!(hand.stage, HandStage::Came(_)))
                });
                for of in shown.of.values_mut() {
                    of.hand.take_if(|hand| hand.stage == HandStage::Waiting);
                }
            });
        }
        if let Some(left) = state.open.take() {
            state.give_up_look(&left);
        }
        self.0.seen.send_replace(None);
    }

    fn press(&self, id: &Id, big: Big, agreed: Option<&Consent>) {
        // The friend wants there: its manager is not waited for.
        self.0.backend.hurry(Some(id.host));
        self.0.waits_only_for(id);
        let shown = self.0.now();
        if !big.can_be_pressed() || line(&shown, id).big != big {
            return;
        }
        match big {
            Big::SignIn => self.0.begin_sign_in(Some(id)),
            // Nobody has agreed to what was not on the screen.
            Big::Get { .. } if shown.consent(id).as_ref() != agreed => {}
            Big::Get { early } => self.0.begin(Then {
                id: id.clone(),
                plays: !early,
                agreed: agreed.cloned(),
                without: false,
                game: agreed.is_none_or(|agreed| agreed.game),
            }),
            _ => self.0.begin(Then {
                id: id.clone(),
                plays: true,
                agreed: None,
                without: false,
                game: true,
            }),
        }
    }

    fn window_shown(&self) {
        self.0.backend.hurry(None);
        self.0.ask_who();
    }

    fn fronted(&self, front: bool) {
        let is_new = |was: &mut bool| std::mem::replace(was, front) != front;
        // The friend is back at the window, and may have told the owner meanwhile.
        if self.0.front.send_if_modified(is_new) && front {
            self.0.ask_who();
        }
    }

    fn act(&self, id: &Id, act: &Act) {
        let inner = &self.0;
        match act {
            Act::Update | Act::UpdateAgain => self.update(),
            Act::StopUpdate => self.stop_update(),
            Act::Cancel => self.cancel(),
            Act::OpenBrowser | Act::OtherAccount => inner.begin_sign_in(Some(id)),
            Act::StopSignIn
            | Act::OpenProfile
            | Act::OpenXbox
            | Act::OpenFamily
            | Act::GamePass => self.act_on_account(act),
            Act::CopyName => inner.ask_who(),
            Act::OpenPage => inner.open_page(id),
            Act::PutIn => _ = inner.put_in(id, None),
            Act::UpdateWindows => inner.hands.open_windows(Page::Updates),
            Act::FreeSpace => inner.hands.open_windows(Page::Storage),
            Act::OpenFolder => {
                // The files of a loader are of all servers, and in another folder.
                let file = match inner.now().of.get(id).and_then(|of| of.failed.clone()) {
                    Some(Failed::Differs(file)) => Some(file),
                    _ => None,
                };
                match file.as_deref().and_then(std::path::Path::parent) {
                    Some(folder) => inner.hands.open_folder(folder),
                    None => inner
                        .hands
                        .open_folder(&inner.hands.folder(&inner.site(id))),
                }
            }
            Act::Again => self.again(id),
            Act::PlayWithout => {
                inner.waits_only_for(id);
                let id = id.clone();
                inner.goes_on(|inner| async move { inner.play_without(&id).await });
            }
            // The window sees to these.
            Act::GetSetup
            | Act::ChangeFolder
            | Act::AddLink
            | Act::PickFile
            | Act::OpenServer(_)
            | Act::CopyLog
            | Act::ShowLog => {}
        }
    }

    fn act_on_account(&self, act: &Act) {
        let inner = &self.0;
        match act {
            Act::OpenBrowser | Act::OtherAccount => inner.begin_sign_in(None),
            Act::StopSignIn => self.stop_sign_in(),
            Act::GamePass => inner.change(|shown| shown.helped = true),
            Act::OpenProfile | Act::OpenXbox | Act::OpenFamily => {
                inner.hands.browse(match act {
                    Act::OpenXbox => XBOX,
                    Act::OpenFamily => FAMILY,
                    _ => PROFILE,
                });
                inner.change(|shown| shown.helped = true);
            }
            Act::Again => inner.ask_the_account(None),
            _ => {}
        }
    }

    fn reach_again(&self, host: [u8; 32]) {
        self.look_for(host);
    }

    fn cancel(&self) {
        self.0.stop_work();
    }

    fn put_in(&self, id: &Id, file: Option<PathBuf>) {
        let _ = self.0.put_in(id, file);
    }

    fn turn(&self, id: &Id, place: Place, name: &str, on: bool) {
        self.0.set(id, |own| {
            own.off.retain(|(at, off)| *at != place || off != name);
            if !on {
                own.off.push((place, name.to_string()));
            }
        });
        self.0.look_at(id);
        if self.0.now().plays(id) {
            self.0.tell(LATER);
        }
    }

    fn turn_mine(&self, id: &Id, at: &At, on: bool) {
        self.do_mine(id, Change::Turn(at.clone(), on));
    }

    fn turn_all(&self, id: &Id, place: Place, on: bool) {
        self.do_mine(id, Change::All(place, on));
    }

    async fn put_mine(
        &self,
        id: &Id,
        place: Place,
        files: Vec<PathBuf>,
    ) -> (Vec<PathBuf>, Option<u64>) {
        let (inner, id) = (self.0.clone(), id.clone());
        let putting = self.0.putting(&id);
        let put = self.0.handle.spawn(async move {
            let _putting = putting;
            let new = files.iter().map(|file| New {
                file: file.clone(),
                name: name_of(file),
                known: None,
                along: false,
            });
            let change = Change::Put(place, new.collect());
            let Some((done, number)) = inner.do_mine(&id, change).await else {
                return (Vec::new(), None);
            };
            let refused = |file: &PathBuf| {
                let name = name_of(file);
                done.refused.iter().any(|(one, _)| *one == name)
            };
            (
                files.into_iter().filter(|file| !refused(file)).collect(),
                number,
            )
        });
        put.await.unwrap_or_default()
    }

    fn put_found(&self, id: &Id, place: Place, hit: &Found) {
        let wanted = Wanted {
            project: hit.project.clone(),
            slug: hit.slug.clone(),
            title: hit.title.clone(),
        };
        let id = id.clone();
        self.0
            .goes_on(|inner| async move { inner.put_found(&id, place, wanted).await });
    }

    fn take_out_mine(&self, id: &Id, at: &At) {
        self.do_mine(id, Change::TakeOut(at.clone()));
    }

    async fn take_back(&self, number: u64) -> bool {
        let last = lock(&self.0.state)
            .undo
            .take_if(|last| last.number == number);
        let Some(last) = last else {
            return false;
        };
        let inner = self.0.clone();
        let putting = self.0.putting(&last.id);
        let back = self.0.handle.spawn(async move {
            let _putting = putting;
            let done = inner
                .do_mine(&last.id, Change::Back(last.undo.clone()))
                .await;
            let is_back = done.is_some_and(|(done, _)| done.refused.is_empty());
            if !is_back {
                // It is the last still.
                lock(&inner.state).undo.get_or_insert(last);
            }
            is_back
        });
        back.await.unwrap_or(false)
    }

    fn set_memory(&self, id: &Id, mb: Option<u32>) {
        self.0.set(id, |own| own.memory_mb = mb);
    }

    fn set_jvm(&self, id: &Id, options: Option<String>) {
        self.0.set(id, |own| own.jvm = options);
    }

    async fn set_folder(&self, id: &Id, folder: PathBuf) -> Moved {
        let (inner, id) = (self.0.clone(), id.clone());
        // From here on: the server is not to go before that is through.
        inner.moves(&id, true);
        let set = self.0.handle.spawn(async move {
            let moved = inner.change_folder(&id, folder).await;
            inner.moves(&id, false);
            moved
        });
        set.await.unwrap_or(Moved::No)
    }

    fn open_folder(&self, id: &Id, folder: &Path) {
        let (inner, id, folder) = (self.0.clone(), id.clone(), folder.to_path_buf());
        self.0.handle.spawn(async move {
            if inner.hands.folder(&inner.site(&id)) != folder {
                inner.tell("게임 폴더가 바뀌었습니다");
            } else if !inner.hands.open_exactly(&folder).await {
                inner.tell("게임 폴더가 없습니다");
            }
        });
    }

    fn open_place(&self) {
        self.0.hands.open_folder(&self.0.hands.place());
    }

    async fn see_folder(&self, id: &Id) -> Seen {
        let (inner, id) = (self.0.clone(), id.clone());
        let site = inner.site(&id);
        let (folder, chosen) = (inner.hands.folder(&site), site.own.folder.is_some());
        let looked = folder.clone();
        let there = self
            .0
            .handle
            .spawn(async move { inner.hands.there(&looked).await });
        let there = there.await.unwrap_or(OnDisk::Unread);
        Seen {
            folder,
            chosen,
            there,
        }
    }

    fn look_for_folder(&self, id: &Id) {
        self.0.look_for_folder(id);
    }

    fn take_out(&self, id: &Id, bin: Option<Seen>) -> bool {
        // What was asked about can be gone from the list by now.
        if self.0.now().find(id).is_none() {
            return false;
        }
        let Some(seen) = bin else {
            // Nor while its folder is on the way to the bin, which takes it out itself.
            let goes = lock(&self.0.state).to_bin.contains(id);
            let can = !goes && !self.0.is_busy(id);
            if can {
                self.0.hide(id);
            }
            return can;
        };
        {
            // Nothing is begun there from here on.
            let mut state = lock(&self.0.state);
            if self.0.is_busy(id) || !state.to_bin.insert(id.clone()) {
                return false;
            }
        }
        let id = id.clone();
        self.0.goes_on(|inner| async move {
            let whole = inner.clone();
            let gone = inner.to_its_end(async move {
                whole.send_to_bin(&id, seen).await;
                lock(&whole.state).to_bin.remove(&id);
            });
            let _ = gone.await;
        });
        true
    }

    fn put_back(&self, id: &Id) {
        // At once: whoever forgets or saves something from here on sees it.
        if self.0.show_again(id.host, |_| vec![id.clone()]) {
            return;
        }
        // Too late, unless its manager stays after all.
        let id = id.clone();
        self.0.goes_on(|inner| async move {
            let _one = inner.members.lock().await;
            inner.show_again(id.host, |_| vec![id]);
        });
    }

    async fn add_known(&self, invite: Invite) -> Result<bool> {
        let inner = self.0.clone();
        let done = self
            .0
            .handle
            .spawn(async move { inner.add(invite, true).await })
            .await;
        done.map_err(|_| Error::NotWritten)?
    }

    fn change_order(&self, change: LayoutChange) {
        self.0.change(|shown| {
            let mut order = lock(&self.0.order);
            order.ask(change);
            shown.order = order.now();
        });
        self.0.write_order_soon();
    }

    async fn add(&self, invite: Invite) -> Result<()> {
        let inner = self.0.clone();
        let done = self
            .0
            .handle
            .spawn(async move { inner.add(invite, false).await })
            .await;
        done.map_err(|_| Error::NotWritten)?.map(|_| ())
    }

    async fn log(&self, id: &Id) -> String {
        let ran = lock(&self.0.state).last_games.get(id).cloned();
        let Some(ran) = ran else {
            return String::new();
        };
        let hands = self.0.hands.clone();
        let read = async move { hands.log(ran).await };
        self.0.handle.spawn(read).await.unwrap_or_default()
    }

    async fn log_to_send(&self, id: &Id) -> String {
        let ran = lock(&self.0.state).last_games.get(id).cloned();
        let Some(ran) = ran else {
            return String::new();
        };
        let hands = self.0.hands.clone();
        let read = async move { hands.log_to_send(ran).await };
        self.0.handle.spawn(read).await.unwrap_or_default()
    }

    fn sign_in(&self) {
        self.0.begin_sign_in(None);
    }

    fn stop_sign_in(&self) {
        let mut state = lock(&self.0.state);
        state.then = None;
        let Some((_, cancel)) = state.signing.take() else {
            return;
        };
        cancel.cancel();
        self.0.change(|shown| {
            shown.login = Login::Out(match shown.login {
                // Who is signed in is still. Only nobody knows whether it is good.
                Login::Checking => Some(Out::NotNow),
                _ => None,
            });
        });
    }

    fn sign_out(&self) {
        let shown = self.0.now();
        if shown.playing.is_some() || shown.doing.is_some() {
            return;
        }
        {
            let mut state = lock(&self.0.state);
            state.then = None;
            // What is answered from here on is of no account any more.
            if let Some((_, cancel)) = state.signing.take() {
                cancel.cancel();
            }
        }
        // Not ended with the launcher: what it began is to be ended.
        let inner = self.0.clone();
        self.0.handle.spawn(async move {
            if inner.hands.sign_out().await.is_err() {
                inner.tell("로그아웃하지 못했습니다");
                inner.change(|shown| {
                    if shown.login == Login::Checking {
                        shown.login = Login::Out(Some(Out::NotNow));
                    }
                });
                return;
            }
            inner.backend.tell_me(None);
            inner.change(|shown| {
                shown.managers.iter_mut().for_each(forget_let_in);
                shown.player = None;
                shown.login = Login::Out(None);
            });
        });
    }

    fn look_for_update(&self) {
        if let Some(updates) = &self.0.updates {
            updates.look();
        }
    }

    fn update(&self) {
        if let Some(updates) = &self.0.updates {
            updates.fetch();
        }
    }

    fn stop_update(&self) {
        if let Some(updates) = &self.0.updates {
            updates.stop();
        }
    }

    fn saw_fetched(&self) {
        self.0.change(|shown| shown.fetched.clear());
    }

    fn told_tray(&self) {
        lock(&self.0.choices).tell_tray();
        self.0.change(|shown| shown.told_tray = true);
        self.0.save();
    }
}

impl Finds for Work {
    fn search(&self, query: Query) -> Fut<mcsm_core::Result<Results>> {
        let hands = self.0.hands.clone();
        self.answer(async move { hands.search(&query).await })
    }

    fn picture(&self, url: String) -> Fut<mcsm_core::Result<Vec<u8>>> {
        let hands = self.0.hands.clone();
        self.answer(async move { hands.picture(&url).await })
    }
}

impl Downloads for Work {
    fn watch(&self) -> watch::Receiver<Vec<WebFile>> {
        let (tell, told) = watch::channel(Vec::new());
        self.0.goes_on(|inner| async move {
            let Some(mut watching) = inner.watching().await else {
                // Not the folder: its path has the user's name.
                tracing::info!("the downloads folder cannot be watched");
                return;
            };
            loop {
                tokio::select! {
                    () = tell.closed() => return,
                    () = sleep(CAME) => {}
                }
                let Some((found, again)) = inner.came_since(watching).await else {
                    return;
                };
                watching = again;
                tell.send_if_modified(|told| {
                    let other = *told != found;
                    if other {
                        *told = found;
                    }
                    other
                });
            }
        });
        told
    }

    fn gone(&self, files: Vec<PathBuf>) -> Fut<Vec<PathBuf>> {
        let gone = self.0.handle.spawn_blocking(move || gone_of(files));
        Box::pin(async move { gone.await.unwrap_or_default() })
    }
}

/// Ends a task that nobody waits for any more.
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Work {
    /// What comes of `work`, which runs here and is waited for by the window.
    fn answer<T: Send + 'static>(
        &self,
        work: impl Future<Output = mcsm_core::Result<T>> + Send + 'static,
    ) -> Fut<mcsm_core::Result<T>> {
        let mut work = AbortOnDrop(self.0.handle.spawn(work));
        Box::pin(async move {
            let done = (&mut work.0).await;
            done.unwrap_or(Err(mcsm_core::Error::Cancelled))
        })
    }

    fn do_mine(&self, id: &Id, change: Change) {
        let id = id.clone();
        self.0
            .goes_on(|inner| async move { _ = inner.do_mine(&id, change).await });
    }

    /// Looks for a manager that is not reached.
    fn look_for(&self, host: [u8; 32]) {
        let inner = &self.0;
        // The door of a game that runs would be shut for good. So it is only looked
        // for the manager now, which leaves what goes through as it is.
        if inner.now().carried().is_none_or(|id| id.host != host) {
            inner.goes_on(|inner| async move { inner.backend.again(host).await });
        } else {
            inner.backend.hurry(Some(host));
        }
    }

    /// Tries what the line says did not work.
    fn again(&self, id: &Id) {
        let inner = &self.0;
        inner.waits_only_for(id);
        let shown = inner.now();
        let Some((manager, _)) = shown.find(id) else {
            return;
        };
        if matches!(manager.reach, Reach::Away | Reach::Outdated(_)) {
            return self.look_for(id.host);
        }
        if matches!(shown.login, Login::Out(Some(Out::NoNet | Out::NotNow))) {
            return inner.ask_the_account(Some(id));
        }
        inner.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.failed = None;
                of.files = Files::Unknown;
            }
        });
        inner.look_at(id);
    }
}

fn name_of(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// The plan of a server, as the one it has already where that says the same: what is
/// drawn of it is then not made anew.
fn shared(files: &Files, plan: Plan) -> Arc<Plan> {
    match files {
        Files::Known(known) if *known.plan == plan => known.plan.clone(),
        _ => Arc::new(plan),
    }
}

/// Which game each server has, as far as its manager says it now.
fn bases(shown: &Shown) -> HashMap<Id, Base> {
    let all = shown.servers();
    all.filter_map(|(id, _, server)| Some((id, base(server.card.as_ref()?))))
        .collect()
}

/// Which game a server has.
fn base(card: &ServerCard) -> Base {
    (card.game.clone(), card.loader.clone())
}

/// The ways to a server beside the link, of which one is chosen.
fn offer_of(card: &ServerCard) -> (Option<&str>, Option<&str>) {
    (card.address.as_deref(), card.forward.as_deref())
}

/// The address of a server without its port.
fn without_port(address: &str) -> &str {
    match address.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => host,
        _ => address,
    }
}

/// Whether the server may still be of its manager: only one that is there tells all
/// it has.
fn may_have(managers: &[Manager], id: &Id) -> bool {
    managers.iter().any(|manager| {
        let listed = manager.servers.iter().any(|one| one.id == id.server);
        manager.host == id.host && (listed || !matches!(manager.reach, Reach::There { .. }))
    })
}

fn ids(manager: &Manager) -> impl Iterator<Item = Id> {
    let host = manager.host;
    manager.servers.iter().map(move |server| Id {
        host,
        server: server.id.clone(),
    })
}

fn notice(shown: &mut Shown, text: String, front: bool, open: Option<Goto>) {
    let number = shown.notices.last().map_or(1, |last| last.number + 1);
    shown.notices.push(Notice {
        number,
        text,
        front,
        open,
        back: None,
    });
    if shown.notices.len() > NOTICES {
        shown.notices.remove(0);
    }
}

async fn or_stop<T>(cancel: &CancellationToken, work: impl Future<Output = T>) -> Result<T, Stop> {
    let done = cancel.run_until_cancelled(work).await;
    done.ok_or(Stop::Cancelled)
}

/// Shows why the work for a server ended, unless that is of a list it has no more.
fn put_failure(shown: &mut Shown, id: &Id, failed: Failed) {
    let card = shown.find(id).and_then(|(_, server)| server.card.as_ref());
    let is_over = match (&failed, card) {
        (Failed::Gone(_, list), Some(card)) => *list != card.list,
        _ => false,
    };
    if let Some(of) = shown.of.get_mut(id) {
        of.failed = (!is_over).then_some(failed);
    }
}

/// Why a list or a way to the server was not had.
fn not_had(error: &NetError) -> Failed {
    match error {
        NetError::Away | NetError::NoNet => Failed::Away,
        _ => Failed::Files,
    }
}

/// How a game that failed is told of.
fn broke(ran: &Ran) -> Failed {
    match ran.why {
        Some(Why::Graphics) => Failed::Graphics,
        Some(Why::Memory) => Failed::Memory,
        None => Failed::Crash,
    }
}

/// Whether another program keeps a file from being read, written or started: access
/// denied, in use, locked, or taken away by a virus scanner as it was opened.
fn is_held(error: &Error) -> bool {
    let Error::Core(mcsm_core::Error::Io { source, .. }) = error else {
        return false;
    };
    let code = source
        .raw_os_error()
        .and_then(|code| u32::try_from(code).ok());
    source.kind() == std::io::ErrorKind::PermissionDenied
        || code.is_some_and(|code| {
            [
                ERROR_ACCESS_DENIED,
                ERROR_SHARING_VIOLATION,
                ERROR_LOCK_VIOLATION,
                ERROR_VIRUS_INFECTED,
                ERROR_VIRUS_DELETED,
            ]
            .contains(&code)
        })
}

/// What the friend is told of an error. `bytes` is how far the download was.
fn why(error: &Error, bytes: Bytes) -> Stop {
    use mcsm_core::Error as Core;
    Stop::Failed(match error {
        Error::Closed | Error::Core(Core::Cancelled) => return Stop::Cancelled,
        // It is looked at once more, and the line then tells.
        Error::ByHand | Error::Core(Core::Changed { .. }) => return Stop::Ask,
        Error::NoRoom(lacks) => Failed::Disk(Some(*lacks)),
        // It names the size of what did not fit, which is not what is lacking.
        Error::Core(Core::DiskFull { .. }) => Failed::Disk(None),
        error if is_held(error) => Failed::Blocked,
        Error::Core(
            Core::Offline | Core::HttpStatus(_) | Core::TooManyRequests | Core::Request(_),
        ) => Failed::Broken(bytes),
        // Of which list, the work knows.
        Error::Gone(name) => Failed::Gone(name.clone(), 0),
        Error::GameOpen | Error::Core(Core::AlreadyRunning(_)) => Failed::GameOpen,
        Error::LoaderTooOld => Failed::LoaderTooOld,
        Error::LoaderDiffers(file) => Failed::Differs(file.clone()),
        Error::BadFolder => Failed::Folder,
        Error::BadHome => Failed::UserName,
        Error::FolderTaken => Failed::FolderTaken,
        Error::TooLong => Failed::TooLong,
        error => {
            let kind = match error {
                Error::Core(error) => error.kind(),
                _ => "of the launcher",
            };
            tracing::warn!(kind, "the work for a server failed");
            Failed::Files
        }
    })
}

/// The parts of a download, in their order.
const FILES: usize = 0;
const LOADER: usize = 1;
const GAME: usize = 2;
const JAVA: usize = 3;

/// How far a download is that comes in parts, as one.
struct Meter(Mutex<Parts>);

struct Parts {
    all: [u64; 4],
    done: [u64; 4],
    began: Instant,
    /// More is there than was told.
    is_new: bool,
}

impl Meter {
    fn new(files: u64, sizes: Sizes) -> Meter {
        Meter(Mutex::new(Parts {
            all: [files, sizes.loader, sizes.game, sizes.java],
            done: [0; 4],
            began: Instant::now(),
            is_new: false,
        }))
    }

    fn step(&self, plays: bool) -> Step {
        match (self.bytes(), plays) {
            (Bytes { total: 0, .. }, true) => Step::Preparing,
            (Bytes { total: 0, .. }, false) => Step::Checking,
            (bytes, _) => Step::Fetching(bytes),
        }
    }

    /// More came to light that is to be fetched.
    fn grow(&self, part: usize, all: u64) {
        let mut parts = lock(&self.0);
        parts.all[part] = parts.all[part].max(all);
    }

    /// So much of a part is there; never less than before.
    fn put(&self, part: usize, done: u64) {
        let mut parts = lock(&self.0);
        let done = done.min(parts.all[part]);
        if done > parts.done[part] {
            parts.done[part] = done;
            parts.is_new = true;
        }
    }

    /// Whether more is there than when this was asked last.
    fn is_new(&self) -> bool {
        std::mem::take(&mut lock(&self.0).is_new)
    }

    fn over(&self, part: usize) {
        let mut parts = lock(&self.0);
        parts.done[part] = parts.all[part];
    }

    fn bytes(&self) -> Bytes {
        let parts = lock(&self.0);
        let (done, total) = (parts.done.iter().sum::<u64>(), parts.all.iter().sum());
        let time = parts.began.elapsed();
        let left = (time >= RATE && done > 0).then(|| {
            let rest = (total - done) as f64 / done as f64;
            // However slow it is, it is told in less than a hundred hours.
            Duration::from_secs_f64((time.as_secs_f64() * rest).min(359_999.))
        });
        Bytes { done, total, left }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU64};

    use mcsm_link::State as Runs;

    use super::*;

    /// Each comes in the middle of the other: it waits, and then sees what was done.
    #[test]
    fn taking_back_and_going_are_decided_one_after_the_other() {
        let id = Id {
            host: [1; 32],
            server: "lab".into(),
        };
        let held = || std::thread::sleep(Duration::from_millis(200));
        for back_is_first in [true, false] {
            let state = Mutex::new(State::default());
            let hidden = AtomicBool::new(true);
            let show = || hidden.store(false, Ordering::SeqCst);
            let is_hidden = || hidden.load(Ordering::SeqCst);
            let (taken, goes) = std::thread::scope(|scope| {
                if back_is_first {
                    let mut goes = None;
                    let taken = take_back(&state, id.host, |_| {
                        goes = Some(scope.spawn(|| is_going(&state, id.host, |_| is_hidden())));
                        held();
                        show();
                    });
                    (taken, goes.unwrap().join().unwrap())
                } else {
                    let mut taken = None;
                    let goes = is_going(&state, id.host, |_| {
                        let goes = is_hidden();
                        taken = Some(scope.spawn(|| take_back(&state, id.host, |_| show())));
                        held();
                        goes
                    });
                    (taken.unwrap().join().unwrap(), goes)
                }
            });
            assert_eq!((taken, goes), (back_is_first, !back_is_first));
            assert_eq!(is_hidden(), !back_is_first);
        }
    }

    #[tokio::test]
    async fn what_is_told_while_it_settles_is_taken_and_what_comes_later_waits() {
        let (nets, sleeps) = (watch::Sender::new(0), watch::Sender::new(0));
        let (mut net, mut wakes) = (nets.subscribe(), sleeps.subscribe());
        let tell = |of: &watch::Sender<u64>| of.send_modify(|count| *count += 1);
        let of = |net, wake| Came { net, wake };
        for (came, during, taken) in [
            (of(true, false), of(false, true), of(true, true)),
            (of(false, true), of(true, false), of(true, true)),
            (of(true, false), of(true, false), of(true, false)),
            (of(false, true), of(false, false), of(false, true)),
        ] {
            let settles = async {
                if during.net {
                    tell(&nets);
                }
                if during.wake {
                    tell(&sleeps);
                }
            };
            assert_eq!(settled(came, &mut net, &mut wakes, settles).await, taken);
            assert!(!net.has_changed().unwrap() && !wakes.has_changed().unwrap());
            tell(&sleeps);
            assert!(wakes.has_changed().unwrap());
            assert!(is_told(&mut wakes) && !is_told(&mut wakes));
        }
        // Where nothing came there is nothing to wait for.
        tell(&sleeps);
        let never = std::future::pending();
        let none = settled(Came::default(), &mut net, &mut wakes, never).await;
        assert_eq!(none, Came::default());
        assert!(wakes.has_changed().unwrap(), "it is handled next");
    }

    /// Whatever the moment at which it is told: it is taken, or still to be seen.
    #[test]
    fn nothing_that_is_told_is_lost() {
        const ROUNDS: u64 = 200_000;
        let told = watch::Sender::new(0);
        let mut hears = told.subscribe();
        let (round, done) = (AtomicU64::new(0), AtomicU64::new(0));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for now in 1..=ROUNDS {
                    while round.load(Ordering::SeqCst) < now {
                        std::hint::spin_loop();
                    }
                    told.send_replace(now);
                    done.store(now, Ordering::SeqCst);
                }
            });
            let mut lost = 0;
            for now in 1..=ROUNDS {
                round.store(now, Ordering::SeqCst);
                let mut taken = false;
                while done.load(Ordering::SeqCst) < now {
                    taken |= is_told(&mut hears);
                }
                lost += u64::from(!taken && !is_told(&mut hears));
            }
            assert_eq!(lost, 0);
        });
    }

    #[test]
    fn a_failure_of_a_list_that_is_no_more_is_not_shown() {
        let id = Id {
            host: [1; 32],
            server: "lab".into(),
        };
        let card = ServerCard {
            id: "lab".into(),
            name: "lab".into(),
            kind: mcsm_link::Kind::Fabric,
            game: "26.4.1".into(),
            loader: None,
            state: Runs::On,
            online: 0,
            address: None,
            forward: None,
            ports: Vec::new(),
            list: 2,
            let_in: None,
            max: 0,
        };
        let server = crate::backend::Server {
            id: "lab".into(),
            name: "lab".into(),
            kind: card.kind,
            game: card.game.clone(),
            color: None,
            card: Some(card),
        };
        let mut shown = Shown {
            managers: vec![Manager {
                host: id.host,
                reach: Reach::There { relayed: false },
                servers: vec![server],
                told_for: None,
                unsaved: false,
            }],
            ..Shown::default()
        };
        shown.of.insert(id.clone(), Of::default());
        let gone = |list| Failed::Gone("a.jar".into(), list);
        put_failure(&mut shown, &id, gone(1));
        assert_eq!(shown.of[&id].failed, None);
        put_failure(&mut shown, &id, gone(2));
        assert_eq!(shown.of[&id].failed, Some(gone(2)));
    }
}
