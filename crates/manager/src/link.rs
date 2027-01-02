//! The manager's end of the link for friends: what they are told of the servers,
//! who is told that they may join, and where their game goes. Nothing is opened,
//! no socket and no thread, before a link was made.
//!
//! Names of friends, the secret, addresses and paths go into no log.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicU16, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use async_trait::async_trait;
use futures_util::{FutureExt as _, StreamExt as _, stream::FuturesUnordered};
use mcsm_core::{
    CoreCtx, Error, Result,
    config::Properties,
    content::{Archive, Sha512},
    friends::{Asked, Friends, Keys, Noted, Waited},
    model::{Server, ServerKind},
    people::{Account, Gate, Standing},
    reach::{self, Kept, Proto, ServerSays},
    run::{Holders, ProcessId, RunSnapshot, RunState, Supervisor},
    store::{Listed, read_up_to},
};
use mcsm_link::{
    Comers, Door, Games, Host, Invite, Key, Kind, ListWithin, MAX_PORTS, MAX_SERVERS, Net,
    NetError, NetResult, Pack, Player, Port, Reachable, Secret, ServerCard, State, Told, VERSION,
    shown_text,
};
use tokio::{
    runtime::Handle,
    sync::{Notify, watch},
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};
use uuid::Uuid;

use crate::{
    backend::ports_of,
    each::{Each, Read},
    lan::lan_ip,
};
use asking::Asking;

mod asking;
pub mod chosen;

/// How often what friends are told is looked at while anybody is on.
const LOOK: Duration = Duration::from_secs(1);
/// And while nobody is.
const IDLE: Duration = Duration::from_secs(10);
/// Between two looks, however much is said meanwhile.
const BETWEEN: Duration = Duration::from_millis(200);
/// How often the lists of what a friend needs are made anew where nothing was
/// told to have changed.
const LISTS: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// How long one of them is waited for.
const LISTED: Duration = Duration::from_secs(30);
/// The same while nobody is on.
const IDLE_LISTS: Duration = Duration::from_secs(60);
/// How long the file of an old modpack may take to come, from when it is first asked
/// for. Friends wait for one whose server may need it, and then get the list without
/// it.
const PACK_COMES: Duration = match cfg!(test) {
    true => Duration::from_secs(10),
    false => PACK_SETTLED,
};
/// The launcher 1.0.0 asks ten times for a list, for some 218 seconds: this has to end
/// so long before that one of these is still given the list.
const PACK_SETTLED: Duration = Duration::from_secs(3 * 60);
/// How long a friend who asks waits for a list to be made in a test, in place of the
/// time that is given in earnest, see [`ListWithin`].
#[cfg(test)]
const HOLD: Duration = Duration::from_secs(1);
/// Above so many, those whom nothing is told any more are forgotten.
const GUESTS: usize = 128;
/// How long the leave of the friends is waited for.
const LEAVE: Duration = Duration::from_secs(2);
/// How often the door is tried where this PC cannot be connected yet.
const AGAIN: Duration = Duration::from_secs(30);
/// What a server takes where its settings do not say.
const MAX_PLAYERS: u32 = 20;

/// The states of a server, as the backend has them.
pub(crate) type States = Arc<dyn Fn(&str) -> watch::Receiver<RunSnapshot> + Send + Sync>;

/// The process of a run of a server, see [`Supervisor::process_of_server`].
pub(crate) type Processes = Arc<dyn Fn(&str, Option<u64>) -> Option<ProcessId> + Send + Sync>;

/// Whether files of a server are about to be moved, see [`Backups::moves_files`].
///
/// [`Backups::moves_files`]: mcsm_core::backup::Backups::moves_files
pub(crate) type Moves = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Whether a server is being started or worked on, which a download that nobody
/// waits for would slow down.
pub(crate) type Busy = Arc<dyn Fn() -> bool + Send + Sync>;

/// How long an opening waits to be told who has a port.
const ANSWER: Duration = Duration::from_secs(5);

/// How long the link waits at most for whether servers were left on. That is one small file
/// and is known long before, unless it cannot be read just now.
const KNOWN: Duration = Duration::from_secs(2);

/// How long after the opening of the link friends are told no list while a server cannot be
/// read. Then the others are not kept from them any longer.
const UNREAD: Duration = Duration::from_secs(10);

#[cfg(test)]
type Hook = Box<dyn FnOnce() + Send>;

/// Friends come over the internet. Tests keep to this PC, with no relay and
/// nobody looked up. `port` is the one that stays, or 0.
fn net(port: u16) -> Net {
    if cfg!(test) {
        Net::Here { host: 0 }
    } else {
        Net::Real { relay: None, port }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing behind these is left half done by a panic.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn broke_off() -> Error {
    Error::Io {
        path: Default::default(),
        source: std::io::Error::other("the task broke off"),
    }
}

#[cfg(test)]
type Slow = Option<Arc<Mutex<()>>>;

/// What all of the link works with.
#[derive(Clone)]
struct Core {
    ctx: CoreCtx,
    supervisor: Arc<Supervisor>,
    states: States,
    processes: Processes,
    moves: Moves,
    busy: Busy,
    runtime: Handle,
    /// The one place that Windows is asked about ports through.
    asking: Arc<Asking<Holders>>,
    /// How often that was.
    #[cfg(test)]
    questions: Arc<std::sync::atomic::AtomicUsize>,
    /// What a test holds while Windows is to be slow to answer.
    #[cfg(test)]
    slow: Arc<Mutex<Slow>>,
    /// What a test holds while it is to be slow to read which servers friends see.
    #[cfg(test)]
    slow_scan: Arc<Mutex<Slow>>,
    /// What a test holds while each look at the servers is to be slow.
    #[cfg(test)]
    slow_look: Arc<Mutex<Slow>>,
    /// What a test has in place of [`UNREAD`].
    #[cfg(test)]
    unread: Arc<Mutex<Option<Duration>>>,
    /// The server whose drive does not answer as long as a test holds this.
    #[cfg(test)]
    slow_server: Arc<Mutex<Option<SlowServer>>>,
    /// The same of its list, and how many of those were begun.
    #[cfg(test)]
    slow_list: Arc<Mutex<Option<(SlowServer, usize)>>>,
    /// What a test has done before the host is closed.
    #[cfg(test)]
    closing: Arc<Mutex<Option<Hook>>>,
    /// What waits to be written down of friends.
    notes: Arc<Notes>,
    /// Changes when friends may see other servers than before.
    shows: Arc<watch::Sender<u64>>,
    /// What a test has done once the next list that a friend asked for is made.
    #[cfg(test)]
    listed: Arc<Mutex<Option<Hook>>>,
    /// How long a friend waits for a list to be made.
    #[cfg(test)]
    hold: Arc<Mutex<Duration>>,
    /// How often something of friends was written to their record.
    #[cfg(test)]
    writes: Arc<std::sync::atomic::AtomicUsize>,
}

/// What is to be written down of friends, put together until the one writer
/// takes it: however much comes, one task writes it.
#[derive(Default)]
struct Notes {
    waiting: Mutex<Noted>,
    /// Held while it is written, so that it is written in the order it came.
    writing: Mutex<()>,
    wake: Notify,
}

impl Core {
    fn friends(&self) -> Friends {
        Friends::open(&self.ctx.paths)
    }

    /// Asks Windows, of its tables alone. Only through [`Core::asking`].
    fn holders(&self) -> Holders {
        #[cfg(test)]
        {
            self.questions
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let slow = locked(&self.slow).clone();
            drop(slow.as_ref().map(|slow| slow.lock()));
        }
        Holders::read()
    }

    /// Waits until it is known of all servers that friends see whether they were left on, or
    /// for [`KNOWN`], within which it is also read which these are. There is no word for not
    /// knowing it: a friend would be told that the server is off.
    async fn until_known(&self) {
        let ids = self.blocking(|core| {
            #[cfg(test)]
            {
                let slow = locked(&core.slow_scan).clone();
                drop(slow.as_ref().map(|slow| slow.lock()));
            }
            let friends = core.friends();
            let ids = core.ctx.store.ids().into_iter();
            Ok(ids.filter(|id| friends.shown(id)).collect::<Vec<_>>())
        });
        let all = async {
            let Ok(ids) = ids.await else {
                return;
            };
            for id in ids {
                let mut states = (self.states)(&id);
                let _ = states.wait_for(|now| now.state != RunState::Unknown).await;
            }
        };
        let _ = tokio::time::timeout(KNOWN, all).await;
    }

    /// Whether friends see the server, which is there. Reads the disk.
    fn shows(&self, id: &str) -> bool {
        self.ctx.store.ids().iter().any(|listed| listed == id) && self.friends().shown(id)
    }

    /// The same, and `None` where that could not be read just now.
    fn shows_if_read(&self, id: &str) -> Option<bool> {
        match self.ctx.store.ids().iter().any(|listed| listed == id) {
            true => self.friends().shown_if_read(id),
            false => Some(false),
        }
    }

    /// The run and the process of a server that friends see and that runs. Reads
    /// the disk, of this server alone.
    fn server_of(&self, id: &str) -> Option<(u64, ProcessId)> {
        if !self.shows(id) {
            return None;
        }
        let (running, run) = {
            // Let go before the supervisor is asked for anything.
            let states = (self.states)(id);
            let now = states.borrow();
            (runs(&now.state), now.run)
        };
        let process = running.then(|| (self.processes)(id, run)).flatten()?;
        Some((run.unwrap_or(0), process))
    }

    fn write_later(&self, add: impl FnOnce(&mut Noted)) {
        add(&mut locked(&self.notes.waiting));
        self.notes.wake.notify_one();
    }

    /// Writes down what waits. Writes to the disk.
    fn write_noted(&self) {
        let _one = locked(&self.notes.writing);
        let noted = std::mem::take(&mut *locked(&self.notes.waiting));
        if noted.is_empty() {
            return;
        }
        #[cfg(test)]
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Not of a server that was deleted meanwhile.
        let listed = |id: &str| self.ctx.store.ids().iter().any(|one| one == id);
        let written = self.friends().write_down(&noted, SystemTime::now(), listed);
        if written.is_err() {
            // Tried again with what comes next.
            locked(&self.notes.waiting).keep(noted);
        }
        note(written);
    }

    #[cfg(test)]
    async fn held_list(&self, id: &str) {
        let slow = {
            let mut slow = locked(&self.slow_list);
            let slow = slow.as_mut().filter(|((of, _), _)| of == id);
            slow.map(|((_, slow), begun)| {
                *begun += 1;
                slow.clone()
            })
        };
        let held = tokio::task::spawn_blocking(move || drop(slow.as_ref().map(|slow| slow.lock())));
        let _ = held.await;
    }

    /// Runs what reads or writes the disk.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(Core) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let core = self.clone();
        let done = self.runtime.spawn_blocking(move || work(core));
        done.await.unwrap_or_else(|_| Err(broke_off()))
    }
}

pub(crate) struct Link {
    core: Core,
    /// How many are on.
    count: Arc<watch::Sender<usize>>,
    /// Who has the game of a server open through this, and whether more may.
    games: Arc<Games>,
    open: tokio::sync::Mutex<Option<Open>>,
    /// The door that is open, without holding it.
    door: Mutex<Weak<ServerDoor>>,
    /// How often this PC was seen to come from another address: before that was opened, and
    /// since.
    moves: Mutex<(u64, Arc<AtomicU64>)>,
    /// Whether the start of the app is through with it.
    started: watch::Sender<bool>,
    /// Why nothing was opened then, until it is asked for.
    trouble: Mutex<Option<Error>>,
    /// The port that friends come to, 0 while it is shut.
    listens: AtomicU16,
}

/// The door while it is open.
struct Open {
    host: Host,
    door: Arc<ServerDoor>,
    /// What tells the friends, which ends with this.
    _tasks: JoinSet<()>,
}

impl Link {
    pub(crate) fn new(
        ctx: CoreCtx,
        supervisor: Arc<Supervisor>,
        states: States,
        processes: Processes,
        moves: Moves,
        busy: Busy,
        runtime: Handle,
    ) -> Arc<Link> {
        Arc::new(Link {
            core: Core {
                ctx,
                supervisor,
                states,
                processes,
                moves,
                busy,
                runtime,
                asking: Default::default(),
                #[cfg(test)]
                questions: Default::default(),
                #[cfg(test)]
                slow: Default::default(),
                #[cfg(test)]
                slow_scan: Default::default(),
                #[cfg(test)]
                slow_look: Default::default(),
                #[cfg(test)]
                unread: Default::default(),
                #[cfg(test)]
                slow_server: Default::default(),
                #[cfg(test)]
                slow_list: Default::default(),
                #[cfg(test)]
                closing: Default::default(),
                notes: Default::default(),
                shows: Default::default(),
                #[cfg(test)]
                listed: Default::default(),
                #[cfg(test)]
                hold: Arc::new(Mutex::new(HOLD)),
                #[cfg(test)]
                writes: Default::default(),
            },
            count: Arc::new(watch::Sender::new(0)),
            games: Arc::default(),
            open: Default::default(),
            door: Mutex::default(),
            moves: Default::default(),
            started: watch::Sender::new(false),
            trouble: Mutex::default(),
            listens: AtomicU16::new(0),
        })
    }

    /// Opens the door if a link was made in an earlier run.
    pub(crate) async fn start(&self) {
        loop {
            let Err(error) = self.open_as_kept().await else {
                break;
            };
            let later = matches!(error, Error::Offline);
            tracing::warn!(kind = error.kind(), "friends cannot come");
            if !later {
                *locked(&self.trouble) = Some(error);
                break;
            }
            self.started.send_replace(true);
            sleep(AGAIN).await;
        }
        self.started.send_replace(true);
    }

    async fn open_as_kept(&self) -> Result<()> {
        // Held from the reading on: a link made anew meanwhile is not undone.
        let mut open = self.open.lock().await;
        let kept = self.core.blocking(|core| {
            let keys = core.friends().keys()?;
            // What has waited too long goes from the file also where nobody comes.
            if keys.is_some() {
                note(core.friends().tidy(SystemTime::now()));
            }
            Ok(keys)
        });
        match kept.await? {
            Some(keys) => self.ensure_open(&mut open, keys).await,
            None => Ok(()),
        }
    }

    /// The start of the app is through without the door: there is no trouble to
    /// tell of.
    pub(crate) fn stay_shut(&self) {
        self.started.send_replace(true);
    }

    /// Why friends cannot come, as the start of the app found it.
    pub(crate) async fn trouble(&self) -> Option<Error> {
        let mut started = self.started.subscribe();
        // The sender is ours, so it does not end.
        let _ = started.wait_for(|started| *started).await;
        locked(&self.trouble).take()
    }

    /// The link that all friends are given, made now if there was none.
    pub(crate) async fn invite(&self) -> Result<String> {
        let mut open = self.open.lock().await;
        let keys = self.core.blocking(|core| core.friends().invite()).await?;
        self.ensure_open(&mut open, keys).await?;
        Ok(link_of(keys))
    }

    /// A link in the place of the one before, by which nobody comes any more.
    pub(crate) async fn renew(&self) -> Result<String> {
        let mut open = self.open.lock().await;
        // Saved before it counts.
        let keys = self.core.blocking(|core| core.friends().renew()).await?;
        match &*open {
            Some(open) => {
                *locked(&open.door.secret) = keys.secret;
                // With the new one in place: who is back with the old one is not let in.
                open.host.cut_all();
            }
            None => self.ensure_open(&mut open, keys).await?,
        }
        Ok(link_of(keys))
    }

    /// See [`Host::moves`].
    pub(crate) fn moves(&self) -> u64 {
        let moves = locked(&self.moves);
        moves.0 + moves.1.load(Ordering::SeqCst)
    }

    /// Whether friends come to this port of the PC, as far as is known: another program can
    /// have had it when the door was opened, which is at another one then.
    pub(crate) fn listens_at(&self, port: u16) -> bool {
        let listens = self.listens.load(Ordering::SeqCst);
        listens == 0 || listens == port
    }

    /// How many friends are on.
    pub(crate) fn count(&self) -> watch::Receiver<usize> {
        self.count.subscribe()
    }

    /// Who has the game of a server open through this, and whether more may.
    pub(crate) fn games(&self) -> &Games {
        &self.games
    }

    /// The name in the game that this friend has said on the connection they have now.
    pub(crate) fn name_of(&self, friend: &[u8; 32]) -> Option<String> {
        let door = locked(&self.door).upgrade()?;
        let seen = locked(&door.seen);
        Some(seen.guests.get(friend)?.me.as_ref()?.name.clone())
    }

    /// Has it seen at once which servers friends may see now: who waits for a list of
    /// one that they may not is refused.
    pub(crate) fn shows_others(&self) {
        self.core.shows.send_modify(|times| *times += 1);
    }

    /// Those who came to the server and still are not on its whitelist. Reads the
    /// disk.
    pub(crate) fn asked(&self, id: &str) -> Vec<Asked> {
        self.core.write_noted();
        let friends = self.core.friends();
        let Ok(mut asked) = friends.asked(id, SystemTime::now()) else {
            return Vec::new();
        };
        // Put on the list since, also while they are not on.
        if let Some(gate) = gate_of(&self.core.ctx, id) {
            let lets = |one: &Asked| gate.standing(&one.name, one.claimed) == Standing::Let;
            let answered: Vec<String> = asked
                .iter()
                .filter(|one| lets(one))
                .map(|one| one.name.clone())
                .collect();
            if !answered.is_empty() {
                asked.retain(|one| !lets(one));
                note(friends.answered(id, &answered));
            }
        }
        asked
    }

    /// Drops what waits to be written of a server that is removed. In one order
    /// with the writer: a batch that it cannot write is back by then.
    pub(crate) fn forget_server(&self, id: &str) {
        self.shows_others();
        let _one = locked(&self.core.notes.writing);
        locked(&self.core.notes.waiting).forget(id);
    }

    /// Takes one off the list of those who came, and gives what puts them back.
    pub(crate) fn forget_asked(&self, id: &str, name: &str) -> Result<Option<Waited>> {
        // Not while a batch is written: one that fails is put back.
        let _one = locked(&self.core.notes.writing);
        // What waits goes too, also where the record cannot be written now.
        locked(&self.core.notes.waiting).answered(id, name);
        self.core.friends().take_asked(id, name)
    }

    pub(crate) fn restore_asked(&self, waited: &Waited) -> Result<()> {
        let _one = locked(&self.core.notes.writing);
        self.core.friends().restore_asked(waited)
    }

    /// Takes leave of the friends, so that they know at once.
    pub(crate) async fn close(&self) {
        // From the first try on, also while the link is opened or made anew.
        let leave = async {
            let open = self.open.lock().await.take();
            let Some(Open { host, .. }) = open else {
                return;
            };
            self.listens.store(0, Ordering::SeqCst);
            // First: the leave may take all of the time that is left.
            let written = self.core.blocking(|core| {
                core.write_noted();
                Ok(())
            });
            note(written.await);
            #[cfg(test)]
            if let Some(hook) = locked(&self.core.closing).take() {
                hook();
            }
            host.close().await;
        };
        let _ = timeout(LEAVE, leave).await;
        self.count.send_replace(0);
    }

    /// The port the door listens on, 0 while it is shut.
    #[cfg(test)]
    pub(crate) async fn port(&self) -> u16 {
        let open = self.open.lock().await;
        open.as_ref().map_or(0, |open| open.host.port())
    }

    #[cfg(test)]
    pub(crate) fn after_next_list(&self, hook: impl FnOnce() + Send + 'static) {
        *locked(&self.core.listed) = Some(Box::new(hook));
    }

    #[cfg(test)]
    pub(crate) fn hold_lists(&self, made: Duration) {
        *locked(&self.core.hold) = made;
    }

    #[cfg(test)]
    pub(crate) fn writes(&self) -> usize {
        self.core.writes.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn before_the_host_closes(&self, hook: impl FnOnce() + Send + 'static) {
        *locked(&self.core.closing) = Some(Box::new(hook));
    }

    #[cfg(test)]
    pub(crate) fn note_later(&self, add: impl FnOnce(&mut Noted)) {
        self.core.write_later(add);
    }

    /// Windows does not answer as long as the test holds `slow`.
    #[cfg(test)]
    pub(crate) fn slow_windows(&self, slow: Arc<Mutex<()>>) {
        *locked(&self.core.slow) = Some(slow);
    }

    /// It is not read which servers friends see as long as the test holds `slow`.
    #[cfg(test)]
    pub(crate) fn slow_scan(&self, slow: Arc<Mutex<()>>) {
        *locked(&self.core.slow_scan) = Some(slow);
    }

    /// No look at the servers comes through as long as the test holds `slow`.
    #[cfg(test)]
    pub(crate) fn slow_look(&self, slow: Arc<Mutex<()>>) {
        *locked(&self.core.slow_look) = Some(slow);
    }

    /// How long friends are told no list while a server cannot be read.
    #[cfg(test)]
    pub(crate) fn unread_for(&self, long: Duration) {
        *locked(&self.core.unread) = Some(long);
    }

    /// This server cannot be read as long as the test holds `slow`.
    #[cfg(test)]
    pub(crate) fn slow_server(&self, id: &str, slow: Arc<Mutex<()>>) {
        *locked(&self.core.slow_server) = Some((id.to_string(), slow));
    }

    /// The list of this server is not made as long as the test holds `slow`.
    #[cfg(test)]
    pub(crate) fn slow_list(&self, id: &str, slow: Arc<Mutex<()>>) {
        *locked(&self.core.slow_list) = Some(((id.to_string(), slow), 0));
    }

    #[cfg(test)]
    pub(crate) fn slow_lists(&self) -> usize {
        locked(&self.core.slow_list)
            .as_ref()
            .map_or(0, |(_, begun)| *begun)
    }

    #[cfg(test)]
    pub(crate) async fn until_known(&self) {
        self.core.until_known().await;
    }

    /// How often Windows was asked about ports.
    #[cfg(test)]
    pub(crate) fn questions(&self) -> usize {
        self.core
            .questions
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// What holds up whoever opens or closes the link, as long as it is kept.
    #[cfg(test)]
    pub(crate) async fn hold(&self) -> impl Drop + '_ {
        self.open.lock().await
    }

    #[cfg(test)]
    pub(crate) async fn door(&self) -> Arc<dyn Door> {
        let open = self.open.lock().await;
        open.as_ref().expect("the link is open").door.clone()
    }

    async fn ensure_open(&self, open: &mut Option<Open>, keys: Keys) -> Result<()> {
        if open.is_some() {
            return Ok(());
        }
        let core = self.core.clone();
        let addresses = core.blocking(|core| core.friends().addresses()).await?;
        let door = Arc::new(ServerDoor {
            core: core.clone(),
            secret: Mutex::new(keys.secret),
            addresses: Mutex::new(addresses),
            seen: Mutex::default(),
            looked: watch::Sender::new(false),
            began: Instant::now(),
            changed: Notify::new(),
            stale: Notify::new(),
            fetches: Fetches::default(),
            reads: Default::default(),
            making: Mutex::default(),
        });
        let mut tasks = JoinSet::new();
        tasks.spawn_on(tell(door.clone(), self.count()), &core.runtime);
        // Where the drive hangs the link opens all the same, and a friend is told once the
        // look came through.
        let _ = timeout(KNOWN, door.looked()).await;
        // Without the text of what went wrong, which can hold an address.
        let (key, games) = (Key::new(keys.key), self.games.clone());
        // Any does where it cannot be read or kept.
        let port = core.blocking(|core| core.friends().port(true)).await;
        let net = net(port.ok().flatten().unwrap_or(0));
        let host = Host::open_with(key, door.clone(), net, games).await;
        let host = host.map_err(|_| Error::Offline)?;
        tasks.spawn_on(lists(door.clone(), self.count()), &core.runtime);
        *locked(&self.door) = Arc::downgrade(&door);
        {
            let mut moves = locked(&self.moves);
            // Nobody has seen whether the net is the one of before: it counts as another.
            let before = moves.0 + moves.1.load(Ordering::SeqCst);
            *moves = (before + 1, host.moves());
        }
        self.listens.store(host.port(), Ordering::SeqCst);
        let (on, count) = (host.friends(), self.count.clone());
        tasks.spawn_on(counted(on, count, door.clone()), &core.runtime);
        tasks.spawn_on(fetches(door.clone()), &core.runtime);
        tasks.spawn_on(writer(core.clone()), &core.runtime);
        *open = Some(Open {
            host,
            door,
            _tasks: tasks,
        });
        Ok(())
    }
}

fn link_of(keys: Keys) -> String {
    let invite = Invite {
        host: Key::new(keys.key).id(),
        secret: keys.secret,
    };
    invite.link()
}

/// What could not be written down, without the text of why.
fn note(written: Result<()>) {
    if let Err(error) = written {
        tracing::warn!(kind = error.kind(), "cannot note something of the friends");
    }
}

/// Writes down what is noted of friends, what comes meanwhile together.
async fn writer(core: Core) {
    loop {
        core.notes.wake.notified().await;
        sleep(BETWEEN).await;
        let written = core.blocking(|core| {
            core.write_noted();
            Ok(())
        });
        note(written.await);
    }
}

/// Passes on how many are on.
async fn counted(
    mut on: watch::Receiver<usize>,
    count: Arc<watch::Sender<usize>>,
    door: Arc<ServerDoor>,
) {
    loop {
        count.send_replace(*on.borrow_and_update());
        door.changed.notify_one();
        door.stale.notify_one();
        if on.changed().await.is_err() {
            return;
        }
    }
}

/// Looks at the servers again and again, and tells each friend what has changed.
async fn tell(door: Arc<ServerDoor>, count: watch::Receiver<usize>) {
    // So that what a friend is told first is right.
    door.core.until_known().await;
    loop {
        note(door.look().await);
        let waited_for = *count.borrow() > 0 || !*door.looked.borrow();
        let wait = if waited_for { LOOK } else { IDLE };
        tokio::select! {
            () = sleep(wait) => {}
            () = door.changed.notified() => {}
        }
        sleep(BETWEEN).await;
    }
}

/// Keeps the numbers of the lists of what friends need. A list that cannot be
/// made now, as while a backup is put back, is made later.
async fn lists(door: Arc<ServerDoor>, count: watch::Receiver<usize>) {
    let mut content = door.core.ctx.contents.changed();
    loop {
        for id in door.listed() {
            // One whose drive does not answer keeps the others from nothing.
            if !door.reads.hangs(&id) && door.making(&id).try_lock().is_ok() {
                let _ = timeout(LISTED, door.list(&id)).await;
            }
        }
        let wait = if *count.borrow() > 0 {
            LISTS
        } else {
            IDLE_LISTS
        };
        tokio::select! {
            () = sleep(wait) => {}
            () = door.stale.notified() => {}
            changed = content.changed() => {
                if changed.is_err() {
                    sleep(LISTS).await;
                }
            }
        }
        sleep(BETWEEN).await;
    }
}

/// The files of old modpacks that are on their way: one task for each, however many
/// friends wait for it, and also while none of them does between two requests. All of
/// them end with the link.
#[derive(Default)]
struct Fetches(Mutex<OnTheirWay>);

#[derive(Default)]
struct OnTheirWay {
    files: HashMap<Sha512, Fetch>,
    /// Which one each server wants, as it was told last. A file that none of them
    /// wants is given up.
    wants: HashMap<String, Sha512>,
}

struct Fetch {
    task: JoinHandle<()>,
    /// Whether a friend waits for it, or nobody has yet.
    asked: bool,
}

impl Drop for Fetch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl OnTheirWay {
    fn tidy(&mut self) {
        let wants = &self.wants;
        self.files.retain(|file, fetch| {
            !fetch.task.is_finished() && wants.values().any(|wanted| wanted == file)
        });
    }
}

impl Fetches {
    /// Has the file for this server, unless it is known by now or was tried a moment
    /// ago. One that a friend has asked for takes the place of those that nobody waits
    /// for.
    fn hold(&self, core: &Core, id: &str, archive: &Archive, asked: bool) {
        let mut now = locked(&self.0);
        now.wants.insert(id.to_string(), archive.sha512);
        now.tidy();
        if let Some(fetch) = now.files.get_mut(&archive.sha512) {
            fetch.asked |= asked;
        } else {
            let comes = core.ctx.contents.fetch_archive(archive, PACK_COMES);
            if comes.clone().now_or_never().is_some() {
                return;
            }
            let task = core.runtime.spawn(comes);
            now.files.insert(archive.sha512, Fetch { task, asked });
        }
        if asked {
            now.files.retain(|_, fetch| fetch.asked);
        }
    }

    /// The server is known to want this one now, or none.
    fn wants(&self, id: &str, file: Option<Sha512>) {
        let mut now = locked(&self.0);
        match file {
            Some(file) => now.wants.insert(id.to_string(), file),
            None => now.wants.remove(id),
        };
        now.tidy();
    }

    /// The servers of which it is known that they want one.
    fn wanting(&self) -> Vec<String> {
        locked(&self.0).wants.keys().cloned().collect()
    }

    fn is_idle(&self) -> bool {
        let mut now = locked(&self.0);
        now.tidy();
        now.files.is_empty()
    }
}

/// Sees to the files of old modpacks: one that no server which friends see wants any
/// more is given up, and those that no friend has asked for are had ahead, one after
/// another. None of these is begun while a server is being started or worked on.
async fn fetches(door: Arc<ServerDoor>) {
    let (core, contents) = (&door.core, &door.core.ctx.contents);
    let (mut content, mut shows) = (contents.changed(), core.shows.subscribe());
    loop {
        content.borrow_and_update();
        shows.borrow_and_update();
        // Those that come from here on are of a server that is shown.
        let wanting = door.fetches.wanting();
        let shown = core.blocking(|core| {
            let mut ids = core.ctx.store.ids();
            ids.retain(|id| core.shows(id));
            Ok(ids)
        });
        let shown = shown.await.unwrap_or_default();
        for id in wanting.iter().filter(|id| !shown.contains(id)) {
            door.fetches.wants(id, None);
        }
        // Each by itself: one that takes long, or cannot tell, holds up no other, and
        // keeps what it wanted before.
        let look = async |id: &String| (id.clone(), contents.archive_of(id).await);
        let mut looks: FuturesUnordered<_> = shown.iter().map(look).collect();
        let mut lacks = false;
        let looked = async {
            while let Some((id, archive)) = looks.next().await {
                let Ok(archive) = archive else {
                    continue;
                };
                door.fetches
                    .wants(&id, archive.as_ref().map(|one| one.sha512));
                let Some(archive) = archive else {
                    continue;
                };
                lacks = true;
                if door.fetches.is_idle() && !(core.busy)() {
                    door.fetches.hold(core, &id, &archive, false);
                }
            }
        };
        let is_through = tokio::select! {
            () = looked => true,
            _ = shows.changed() => false,
        };
        if is_through {
            let wait = if lacks { LISTS } else { IDLE_LISTS };
            tokio::select! {
                () = sleep(wait) => {}
                _ = content.changed() => {}
                _ = shows.changed() => {}
            }
        }
        sleep(BETWEEN).await;
    }
}

#[cfg(test)]
type SlowServer = (String, Arc<Mutex<()>>);

/// A server as it was read: `None` where it could not be just now, and `Some(None)` of
/// one that friends are not told of.
type Found = Option<Option<Arc<Served>>>;

/// One server as the last look found it.
struct Served {
    /// Without what is each friend's own, and the number of its list.
    card: ServerCard,
    /// Where friends go to, and the run that it is of, while it runs.
    way: Option<(u64, Reachable)>,
    /// `None` if its lists cannot be read at all.
    gate: Option<Gate>,
}

/// A friend who has been told something.
struct Guest {
    /// The number of the connection that all of this is of.
    connection: u64,
    told: watch::Sender<Told>,
    /// Who they say plays on their launcher.
    me: Option<Account>,
    /// Whether they have said so since the last look.
    said: bool,
    /// They said the same again, which asks to be told anew: what was told may
    /// not have come.
    asked: bool,
    /// The number of the last thing they said of who plays.
    heard: u64,
    /// How they stood with each server at the last look.
    stood: HashMap<String, Standing>,
}

#[derive(Default)]
struct Seen {
    servers: Vec<Arc<Served>>,
    /// The number of the last list that was made for each server.
    lists: HashMap<String, u64>,
    /// Servers a friend was refused the list of, which could not be made.
    refused: HashSet<String>,
    guests: HashMap<[u8; 32], Guest>,
}

impl Seen {
    /// The servers as `me` is told of them, and how they stand with each.
    fn told(&self, me: Option<&Account>) -> (Told, HashMap<String, Standing>) {
        let mut stood = HashMap::new();
        let servers = self.servers.iter().map(|served| {
            let mut card = served.card.clone();
            card.list = self.lists.get(&card.id).copied().unwrap_or(0);
            let standing = me
                .zip(served.gate.as_ref())
                .map(|(me, gate)| gate.standing(&me.name, me.uuid));
            card.let_in = standing.and_then(|standing| match standing {
                Standing::Let => Some(true),
                Standing::Banned | Standing::NotListed => Some(false),
                Standing::Unknown => None,
            });
            if let Some(standing) = standing {
                stood.insert(card.id.clone(), standing);
            }
            card
        });
        let told = Told {
            version: VERSION,
            servers: servers.collect(),
            left_out: 0,
            sees: true,
        };
        (told, stood)
    }

    /// The friend as they are on this connection, which begins without a name.
    /// `None` for one that a later connection has taken the place of.
    fn guest(&mut self, friend: [u8; 32], connection: u64) -> Option<&mut Guest> {
        let known = self.guests.get(&friend).map(|guest| guest.connection);
        if known.is_some_and(|known| known > connection) {
            return None;
        }
        if known != Some(connection) {
            if self.guests.len() >= GUESTS {
                self.guests
                    .retain(|_, guest| guest.told.receiver_count() > 0);
            }
            let (told, _) = self.told(None);
            let guest = Guest {
                connection,
                told: watch::Sender::new(told),
                me: None,
                said: false,
                asked: false,
                heard: 0,
                stood: HashMap::new(),
            };
            self.guests.insert(friend, guest);
        }
        self.guests.get_mut(&friend)
    }
}

/// What is to be noted of who came, found by a look.
enum Came {
    /// The launcher says it is this one.
    Says([u8; 32], String),
    /// To a server whose whitelist they are not on.
    Refused(String, [u8; 32], Account),
    /// To one that lets them in.
    Let(String, String),
}

struct ServerDoor {
    core: Core,
    secret: Mutex<Secret>,
    addresses: Mutex<HashMap<[u8; 32], Ipv4Addr>>,
    seen: Mutex<Seen>,
    /// Whether there was a first look to which nothing was unknown, or [`UNREAD`] is over.
    looked: watch::Sender<bool>,
    /// When the link was begun to be opened.
    began: Instant,
    /// Something of what friends are told may have changed.
    changed: Notify,
    /// The same of the lists of what they need.
    stale: Notify,
    /// The files of old modpacks, see [`fetches`].
    fetches: Fetches,
    /// What was read of each server.
    reads: Arc<Each<Found>>,
    /// Held for each server from when its list is begun until that has come back, also
    /// where nobody waits for it any more.
    making: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl ServerDoor {
    /// The servers that friends were told of last.
    fn listed(&self) -> Vec<String> {
        let seen = locked(&self.seen);
        let ids = seen.servers.iter().map(|served| served.card.id.clone());
        ids.collect()
    }

    /// Reads how the servers are now and tells each friend. Each server is read for
    /// itself: of one whose drive does not answer they are told what was read last.
    async fn look(self: &Arc<Self>) -> Result<()> {
        #[cfg(test)]
        {
            let held = self.core.blocking(|core| {
                let slow = locked(&core.slow_look).clone();
                drop(slow.as_ref().map(|slow| slow.lock()));
                Ok(())
            });
            held.await?;
        }
        let named = locked(&self.seen)
            .guests
            .values()
            .any(|guest| guest.me.is_some());
        let (door, lan) = (self.clone(), Mutex::new(None));
        let read = move |id: &str| door.read(id, named, &lan);
        // What it was late with is told at the next look.
        let door = self.clone();
        let late = move || door.changed.notify_one();
        let ids = self.core.ctx.store.ids();
        let read = self.reads.read(ids, read, late).await;
        let door = self.clone();
        let tell = move |_| {
            door.tell(read);
            Ok(())
        };
        self.core.blocking(tell).await
    }

    /// One server as friends are told of it, and `None` of one that could not be read
    /// just now. One that is broken, gone or hidden is known. Reads the disk.
    fn read(&self, id: &str, named: bool, lan: &Mutex<Option<Option<Ipv4Addr>>>) -> Found {
        #[cfg(test)]
        {
            let slow = locked(&self.core.slow_server).clone();
            let slow = slow.filter(|(of, _)| of == id);
            drop(slow.as_ref().map(|(_, slow)| slow.lock()));
        }
        let friends = self.core.friends();
        match self.core.ctx.store.server(id) {
            Some(Listed::Ok(server)) => {
                let shown = friends.shown_if_read(id)?;
                let served = shown.then(|| self.served(&server, named, lan)).flatten();
                Some(served.map(Arc::new))
            }
            Some(Listed::Broken { unread, .. }) => {
                let known = !unread || friends.shown_if_read(id) == Some(false);
                known.then_some(None)
            }
            None => Some(None),
        }
    }

    /// Tells each friend what was read of the servers. Reads the disk of this app alone.
    fn tell(&self, read: Read<Found>) {
        let mut all_known = true;
        let friends = self.core.friends();
        let servers: Vec<Arc<Served>> = read
            .each
            .into_iter()
            .filter_map(|(id, found)| {
                let Some(found) = found.flatten() else {
                    all_known &= friends.shown_if_read(&id) == Some(false);
                    return None;
                };
                // What was read last may be from before it was hidden.
                let now = !self.reads.hangs(&id) || friends.shown(&id);
                found.filter(|_| now)
            })
            .take(MAX_SERVERS)
            .collect();

        let mut came = Vec::new();
        {
            let mut seen = locked(&self.seen);
            let known: HashSet<&str> = seen
                .servers
                .iter()
                .map(|one| one.card.id.as_str())
                .collect();
            let new = servers
                .iter()
                .any(|one| !known.contains(one.card.id.as_str()));
            seen.servers = servers;
            if new {
                self.stale.notify_one();
            }
            let mut guests = std::mem::take(&mut seen.guests);
            for (&friend, guest) in &mut guests {
                let (told, stood) = seen.told(guest.me.as_ref());
                let said = std::mem::take(&mut guest.said);
                // Who has left does not come again because a list was changed.
                let is_on = guest.told.receiver_count() > 0;
                if let Some(me) = &guest.me
                    && (said || is_on)
                {
                    if said {
                        came.push(Came::Says(friend, me.name.clone()));
                    }
                    for (id, &standing) in &stood {
                        // Once as they come, not at each look.
                        if !said && guest.stood.get(id) == Some(&standing) {
                            continue;
                        }
                        match standing {
                            Standing::NotListed => {
                                came.push(Came::Refused(id.clone(), friend, me.clone()));
                            }
                            Standing::Let => came.push(Came::Let(id.clone(), me.name.clone())),
                            Standing::Banned | Standing::Unknown => {}
                        }
                    }
                }
                guest.stood = stood;
                let asked = std::mem::take(&mut guest.asked);
                guest.told.send_if_modified(|before| {
                    let is_new = *before != told;
                    if is_new {
                        *before = told;
                    }
                    is_new || asked
                });
            }
            seen.guests = guests;
        }
        #[cfg(not(test))]
        let unread = UNREAD;
        #[cfg(test)]
        let unread = locked(&self.core.unread).unwrap_or(UNREAD);
        if all_known || self.began.elapsed() >= unread {
            let before = self.looked.send_replace(true);
            if !before && !all_known {
                tracing::warn!("friends are told a list without what cannot be read");
            }
        }
        if came.is_empty() {
            return;
        }
        let now = SystemTime::now();
        self.core.write_later(|noted| {
            for came in came {
                match came {
                    Came::Says(friend, name) => noted.says(friend, &name),
                    Came::Refused(id, friend, who) => noted.came(&id, friend, &who, now),
                    Came::Let(id, name) => noted.answered(&id, &name),
                }
            }
        });
    }

    /// One server as it is told. `None` for one that no friend could be told of.
    fn served(
        &self,
        server: &Server,
        named: bool,
        lan: &Mutex<Option<Option<Ipv4Addr>>>,
    ) -> Option<Served> {
        let ctx = &self.core.ctx;
        let (config, id) = (&server.config, server.config.id.as_str());
        let (state, run) = {
            // Let go before the supervisor is asked for anything.
            let states = (self.core.states)(id);
            let now = states.borrow();
            (now.state.clone(), now.run)
        };
        let runs = runs(&state);
        let kept = ctx.reach.get(id);
        // Of one that does not run its files say all: the supervisor would read
        // every server's to say the same.
        let listens = runs
            .then(|| self.core.supervisor.listening(id).ok())
            .flatten();
        let of_server = match listens {
            Some(_) => ports_of(server, &kept, &self.core.supervisor),
            None => reach::ports(&server.dir, &kept),
        };
        let (game, ip) = match listens {
            Some(listens) => listens,
            None => (of_server.first().map_or(0, |port| port.number), None),
        };
        let mut ports: Vec<Port> = Vec::new();
        for port in of_server {
            let proto = match port.proto {
                Proto::Tcp => mcsm_link::Proto::Tcp,
                Proto::Udp => mcsm_link::Proto::Udp,
            };
            let port_of = Port {
                number: port.number,
                proto,
            };
            if port.open && !ports.contains(&port_of) && ports.len() < MAX_PORTS {
                ports.push(port_of);
            }
        }
        let way = runs.then(|| {
            // One that was left by an earlier run has no number of a run.
            let number = run.unwrap_or(0);
            let at = Reachable::new(number, ip, Vec::new()).at();
            // Only what the server's own process has. Asked again at each look,
            // so that what is open ends when that is another. The process
            // first, then who has the ports as of after that.
            let server = (self.core.processes)(id, run);
            let holders = self.core.asking.ask_now(|| self.core.holders());
            let held = ports.iter().filter(|port| {
                let address = SocketAddr::new(at, port.number);
                server.is_some_and(|server| holders.takes(server, address, proto_of(port.proto)))
            });
            (number, Reachable::new(number, ip, held.cloned().collect()))
        });
        let players = match runs {
            true => self.core.supervisor.players(id),
            false => Default::default(),
        };
        let max = match players.max {
            0 => max_players(server),
            max => max,
        };
        let (address, forward) = address_of(&kept, server, game, ip, lan);
        let card = ServerCard {
            id: id.to_string(),
            name: shown_text(&config.name),
            kind: kind(config.kind),
            game: config.game.clone(),
            loader: ctx.contents.friends_loader(id).ok().flatten(),
            state: match state {
                RunState::Starting { .. } => State::Starting,
                RunState::Running { .. } | RunState::Left { .. } => State::On,
                _ => State::Off,
            },
            online: players.online,
            address,
            forward,
            ports,
            // Each friend is told these, in `Seen::told`.
            list: 0,
            let_in: None,
            max,
        };
        Some(Served {
            card: sendable(card)?,
            way,
            gate: named
                .then(|| Gate::read(&server.dir, &config.game).ok())
                .flatten(),
        })
    }

    /// Whether friends see the server, by what is saved alone: this asks Windows
    /// nothing.
    async fn shown(&self, id: &str) -> bool {
        let id = id.to_string();
        let shown = self.core.blocking(move |core| Ok(core.shows(&id)));
        shown.await.unwrap_or(false)
    }

    fn making(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        locked(&self.making)
            .entry(id.to_string())
            .or_default()
            .clone()
    }

    /// Makes the list of what a friend needs of a server, and notes its number. With
    /// it, whether something is still to come that it may lack.
    async fn list(&self, id: &str) -> Option<(Pack, bool)> {
        let one = self.making(id).lock_owned().await;
        let (core, of) = (self.core.clone(), id.to_string());
        // It may hang on a drive. Who waits lets go of it then, and no second one begins.
        let made = self.core.runtime.spawn(async move {
            let _one = one;
            #[cfg(test)]
            core.held_list(&of).await;
            core.ctx.contents.for_a_friend(&of).await
        });
        let (pack, awaits) = made
            .await
            .ok()?
            .inspect_err(|error| {
                tracing::debug!(kind = error.kind(), "a list cannot be made now");
            })
            .ok()?;
        let mut seen = locked(&self.seen);
        if seen.lists.insert(id.to_string(), pack.list) != Some(pack.list) {
            self.changed.notify_one();
        }
        // Who was told "not now" is told again that it is there.
        if seen.refused.remove(id) {
            for guest in seen.guests.values() {
                guest.told.send_modify(|_| {});
            }
        }
        Some((pack, awaits))
    }
}

#[async_trait]
impl Door for ServerDoor {
    fn secret(&self) -> Secret {
        *locked(&self.secret)
    }

    fn servers(&self, friend: [u8; 32], connection: u64) -> watch::Receiver<Told> {
        let mut seen = locked(&self.seen);
        if let Some(guest) = seen.guest(friend, connection) {
            return guest.told.subscribe();
        }
        // Of a connection that is being cut off: told once, and no more.
        watch::channel(seen.told(None).0).1
    }

    async fn looked(&self) {
        // The sender is ours, so it does not end.
        let _ = self.looked.subscribe().wait_for(|looked| *looked).await;
    }

    fn me(&self, friend: [u8; 32], connection: u64, number: u64, who: Option<&Player>) {
        let me = who.map(|who| Account {
            name: who.name.clone(),
            uuid: Uuid::from_bytes(who.id),
        });
        let mut seen = locked(&self.seen);
        let Some(guest) = seen.guest(friend, connection) else {
            return;
        };
        // Each is said on a stream of its own: one may come after a later one.
        if number <= guest.heard {
            return;
        }
        guest.heard = number;
        // The same again changes nothing, and is answered by the next look: the
        // lists are read anew for it, and it is told how it stands though that
        // be as before. However often it is said, that is one look at a time.
        if guest.me == me {
            guest.asked = true;
        } else {
            guest.said = me.is_some();
            guest.me = me;
        }
        drop(seen);
        self.changed.notify_one();
    }

    fn list_within(&self) -> ListWithin {
        #[cfg(test)]
        return {
            let made = *locked(&self.core.hold);
            let sent = made * 2;
            ListWithin { made, sent }
        };
        #[cfg(not(test))]
        ListWithin::default()
    }

    async fn withdrawn(&self, id: &str) {
        let mut shows = self.core.shows.subscribe();
        loop {
            shows.borrow_and_update();
            if !self.shown(id).await {
                return;
            }
            // The sender is ours, so it does not end.
            let _ = shows.changed().await;
        }
    }

    async fn ready(&self, id: &str) {
        let contents = &self.core.ctx.contents;
        let mut content = contents.changed();
        if !self.shown(id).await {
            return;
        }
        loop {
            content.borrow_and_update();
            let archive = contents.archive_of(id).await.ok().flatten();
            let Some(archive) = archive.filter(|archive| archive.awaited) else {
                return;
            };
            let comes = contents.fetch_archive(&archive, PACK_COMES);
            // It goes on there when this one is refused.
            self.fetches.hold(&self.core, id, &archive, true);
            tokio::select! {
                () = comes => {}
                _ = content.changed() => {}
            }
        }
    }

    async fn pack(&self, id: &str) -> Option<Pack> {
        if !self.shown(id).await {
            return None;
        }
        let made = self.list(id).await;
        #[cfg(test)]
        if let Some(hook) = locked(&self.core.listed).take() {
            hook();
        }
        let pack = match made {
            // The launcher asks again by itself.
            Some((_, true)) => return None,
            Some((pack, false)) => Some(pack),
            None => {
                locked(&self.seen).refused.insert(id.to_string());
                None
            }
        };
        // Making it takes a while: not of a server that was hidden meanwhile.
        self.shown(id).await.then_some(pack).flatten()
    }

    fn bytes(&self, sha512: [u8; 64]) -> Option<(File, String)> {
        let may = |id: &str| !(self.core.moves)(id);
        self.core.ctx.contents.friends_bytes_from(sha512, may)
    }

    /// Asked while a file goes to a friend. One that is open would keep its
    /// folder from being moved: the friend takes the rest of it later.
    async fn shows(&self, id: &str) -> bool {
        !(self.core.moves)(id) && self.shown(id).await
    }

    async fn reaches(
        &self,
        id: &str,
        run: u64,
        from: SocketAddr,
        to: SocketAddr,
        proto: mcsm_link::Proto,
    ) -> bool {
        // Of this server alone and before the turn: a folder that is slow holds
        // up only who asks for its server.
        let of = id.to_string();
        let server = self.core.blocking(move |core| Ok(core.server_of(&of)));
        let Ok(Some((now, server))) = server.await else {
            return false;
        };
        if now != run {
            return false;
        }
        let core = self.core.clone();
        let question = move || core.holders();
        let asked = self.core.asking.ask(&self.core.runtime, question);
        // Given up, it leaves its place in the turn.
        let Ok(Some(holders)) = timeout(ANSWER, asked).await else {
            return false;
        };
        match proto {
            // Of this very connection, whose server end has `to`.
            mcsm_link::Proto::Tcp => holders.serves(server, to, from),
            // There is none to speak of: whoever takes what is sent there.
            mcsm_link::Proto::Udp => holders.takes(server, to, Proto::Udp),
        }
    }

    async fn came(&self, id: &str) -> Option<Comers> {
        let of = id.to_string();
        let server = self.core.blocking(move |core| Ok(core.server_of(&of)));
        let (run, server) = server.await.ok().flatten()?;
        let port = self.ports(id)?.game()?;
        let core = self.core.clone();
        let asked = self
            .core
            .asking
            .ask(&self.core.runtime, move || core.holders());
        let holders = timeout(ANSWER, asked).await.ok().flatten()?;
        let from = holders.come_to(server, port)?.into_iter().collect();
        Some(Comers { run, port, from })
    }

    async fn offer(&self, id: &str) -> NetResult<Option<u64>> {
        // The last look at the servers can be from before it was hidden.
        let of = id.to_string();
        let shown = self.core.blocking(move |core| Ok(core.shows_if_read(&of)));
        let shown = shown.await.ok().flatten().ok_or(NetError::NotThere)?;
        if !shown {
            return Ok(None);
        }
        let seen = locked(&self.seen);
        let mut served = seen.servers.iter();
        let served = served.find(|served| served.card.id == id);
        Ok(served.map(|served| served.card.offer()))
    }

    fn ports(&self, id: &str) -> Option<Reachable> {
        let (run, reachable) = {
            let seen = locked(&self.seen);
            let served = seen.servers.iter().find(|served| served.card.id == id)?;
            served.way.clone()?
        };
        // The look can be a moment old: that run may have ended since.
        let states = (self.core.states)(id);
        let now = states.borrow();
        (now.run.unwrap_or(0) == run && runs(&now.state)).then_some(reachable)
    }

    fn addresses(&self) -> HashMap<[u8; 32], Ipv4Addr> {
        locked(&self.addresses).clone()
    }

    fn keep_address(&self, friend: [u8; 32], address: Ipv4Addr) {
        locked(&self.addresses).insert(friend, address);
        // Nothing waits for the disk here.
        self.core
            .write_later(|noted| noted.address(friend, address));
    }
}

/// Where the game gets to the server without this link: as the user had it checked, or
/// else as the app found it by itself, which only newer launchers are told.
fn address_of(
    kept: &Kept,
    server: &Server,
    port: u16,
    ip: Option<IpAddr>,
    lan: &Mutex<Option<Option<Ipv4Addr>>>,
) -> (Option<String>, Option<String>) {
    // Nothing was ever confirmed of one that was never checked.
    if kept.last.is_none() && kept.itself.is_none() {
        return (None, None);
    }
    let only_here = match ip {
        Some(ip) => ip.to_canonical().is_loopback(),
        None => ServerSays::of(&server.dir).only_here,
    };
    if port == 0 || only_here {
        return (None, None);
    }
    // Windows is asked once for all servers, and only where it is of use.
    let lan = *locked(lan).get_or_insert_with(lan_ip);
    let address = kept.confirmed_by_hand(port, lan);
    let forward = address.is_none().then(|| kept.offered(port, lan));
    (address, forward.flatten())
}

/// Whether there is a server for friends to go to.
fn runs(state: &RunState) -> bool {
    state.is_ours() || matches!(state, RunState::Left { .. })
}

fn gate_of(ctx: &CoreCtx, id: &str) -> Option<Gate> {
    match ctx.store.server(id)? {
        Listed::Ok(server) => Gate::read(&server.dir, &server.config.game).ok(),
        Listed::Broken { .. } => None,
    }
}

fn proto_of(proto: mcsm_link::Proto) -> Proto {
    match proto {
        mcsm_link::Proto::Tcp => Proto::Tcp,
        mcsm_link::Proto::Udp => Proto::Udp,
    }
}

fn kind(kind: ServerKind) -> Kind {
    match kind {
        ServerKind::Vanilla => Kind::Vanilla,
        ServerKind::Fabric => Kind::Fabric,
        ServerKind::Forge => Kind::Forge,
        ServerKind::NeoForge => Kind::NeoForge,
        ServerKind::Quilt => Kind::Quilt,
        ServerKind::Paper => Kind::Paper,
        ServerKind::Spigot => Kind::Spigot,
        ServerKind::Purpur => Kind::Purpur,
        ServerKind::Arclight => Kind::Arclight,
    }
}

/// How many the settings of a server let on it.
fn max_players(server: &Server) -> u32 {
    let bytes = read_up_to(&server.dir.join("server.properties"), 1 << 20);
    let said = bytes.ok().and_then(|bytes| {
        let properties = Properties::parse(&bytes);
        properties.get("max-players")?.parse().ok()
    });
    said.unwrap_or(MAX_PLAYERS)
}

/// The card as a friend's launcher takes it: one that it would not makes it refuse
/// the whole list. What is not needed to play is left off first.
fn sendable(card: ServerCard) -> Option<ServerCard> {
    let takes = |card: &ServerCard| {
        let told = Told {
            version: VERSION,
            servers: vec![card.clone()],
            left_out: 0,
            sees: false,
        };
        told.frame().is_ok()
    };
    let without_address = ServerCard {
        address: None,
        forward: None,
        ..card.clone()
    };
    let without_loader = ServerCard {
        loader: None,
        ..without_address.clone()
    };
    let taken = [card, without_address, without_loader]
        .into_iter()
        .find(|card| takes(card));
    if taken.is_none() {
        tracing::warn!("a server cannot be told to friends");
    }
    taken
}

#[cfg(test)]
mod tests;
