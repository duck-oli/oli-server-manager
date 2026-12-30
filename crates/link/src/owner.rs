//! Which program of this PC has a port.

use std::collections::HashMap;
use std::{
    ffi::{OsString, c_void},
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{
            AtomicBool,
            Ordering::{Relaxed, SeqCst},
        },
    },
    time::{Duration, SystemTime},
};

use tokio::sync::watch;

use windows_sys::Win32::{
    Foundation::{
        ERROR_INSUFFICIENT_BUFFER, FILETIME, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR, WAIT_OBJECT_0,
    },
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_UDP6ROW_OWNER_MODULE, MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_MODULE,
        MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS, TCP_TABLE_OWNER_PID_LISTENER,
        UDP_TABLE_OWNER_MODULE, UDP_TABLE_OWNER_PID,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
    Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::Threading::{
        GetCurrentProcess, GetProcessTimes, INFINITE, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
        RegisterWaitForSingleObject, UnregisterWaitEx, WT_EXECUTEONLYONCE, WaitForSingleObject,
    },
};

pub(crate) use crate::udp::Stamp;
#[cfg(test)]
pub(crate) use crate::udp::{AHEAD, day};
use crate::words::{Port, Proto};

/// The number of a process.
#[derive(Debug, PartialEq)]
pub(crate) struct Owner(u32);

/// Windows does not tell who has which port.
#[derive(Debug, PartialEq)]
pub(crate) struct Unknown;

/// Who has this port where 127.0.0.1 comes to. Windows would let two programs have
/// it when one of them listens at every address, and what goes to 127.0.0.1 would no
/// longer come to that one.
pub(crate) fn of(port: Port) -> Result<Option<Owner>, Unknown> {
    // One that listens for both families is listed for each of them, so the old one is
    // enough.
    find(listed(port.proto, AF_INET, false), port.number)
}

/// Whether the program that came from its port `from` of this PC to the port `to` of
/// the launcher runs as the Windows user the launcher runs as. Another account of
/// the PC gets into 127.0.0.1 as well, and would go on to the friend's server with
/// what this user was let in for. `false` also where Windows does not tell whose
/// the port is.
///
/// Only a socket that can be the one counts: for TCP the one connection between
/// these two, for UDP one of the family the datagram came by. A socket of somebody
/// else that only has the same number must not keep the user's game out.
pub(crate) fn is_ours(from: SocketAddr, to: SocketAddr, proto: Proto) -> bool {
    let owners = match proto {
        // A program that speaks both families, as Java does, is listed with the new
        // one.
        Proto::Tcp => connected(from, to, connections(AF_INET), connections(AF_INET6)),
        Proto::Udp => return sent_by_user(from),
    };
    same_user(owners, user_of)
}

/// How old what Windows said of the socket of a flow may be: nothing goes either
/// way on an older answer. Counted from before Windows was asked.
pub(crate) const GOOD: Duration = Duration::from_millis(500);
/// How often Windows is asked while a flow carries, from one beginning to the
/// next: early enough that nothing waits for the answer. One look is for all
/// flows, and took up to 113 millionths of a second of a processor for one flow
/// and up to 190 for sixteen in a release build here: with this it stays below
/// 0.05 % of one core. See `how_much_a_look_costs_for_many_flows`.
const EVERY: Duration = Duration::from_millis(400);
/// After a look the thread rests this long at the least, however many new
/// programs send: a flood of them does not keep it busy.
const APART: Duration = Duration::from_millis(10);
/// A thread that has not come back from Windows after this has hung.
const HUNG: Duration = Duration::from_secs(2);

/// A UDP socket: the process that has it and when it was opened, as Windows counts.
pub(crate) type Socket = (u32, u64);

/// The time of the day that Windows counts as `time`.
fn day_of(time: u64) -> SystemTime {
    // In tenths of a microsecond since 1601.
    const TO_1970: u64 = 116_444_736_000_000_000;
    let since = time.saturating_sub(TO_1970);
    let since = Duration::new(since / 10_000_000, (since % 10_000_000) as u32 * 100);
    // What cannot be told is the latest there is.
    let latest = || SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(u32::MAX) * 2);
    SystemTime::UNIX_EPOCH
        .checked_add(since)
        .unwrap_or_else(latest)
}

/// What is known of the sockets that a flow's datagrams come from.
#[derive(Debug, Clone, Default)]
pub(crate) enum Answer {
    /// Windows has not said anything yet.
    #[default]
    Asked,
    /// They are the user's.
    Ours(Arc<Ours>),
    /// They are gone, others, or not the user's, or a process that had one has
    /// ended.
    Lost,
}

#[derive(Debug)]
pub(crate) struct Ours {
    /// Taken before Windows was asked: the answer is as old as this.
    pub taken: Stamp,
    /// When the answer was there. What came before may be of a socket that was
    /// there before the one the answer is about.
    pub there: Stamp,
    /// When the last of the sockets was opened.
    pub opened: SystemTime,
    /// Set by Windows, on a thread of its own, when a process that has one of the
    /// sockets of this very answer ends.
    pub ended: Arc<AtomicBool>,
}

impl Answer {
    /// The answer, if it says that the sockets are the user's, is young enough at
    /// this moment, and no process has ended.
    pub(crate) fn good(&self) -> Option<&Ours> {
        match self {
            Answer::Ours(ours) if !ours.ended.load(SeqCst) && ours.taken.age() < GOOD => Some(ours),
            _ => None,
        }
    }

    /// Whether the flow is over.
    pub(crate) fn lost(&self) -> bool {
        match self {
            Answer::Asked => false,
            Answer::Ours(ours) => ours.ended.load(SeqCst),
            Answer::Lost => true,
        }
    }
}

/// What a flow wants of the keeper.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Want {
    /// To have Windows asked now: something waits for the answer.
    Look,
    /// To have it asked again in time: something was carried.
    Carried,
    /// Nothing more: the flow has ended.
    Gone,
}

/// The place of a flow among those that go at a time. It is free when this is
/// dropped.
pub(crate) type Place = Box<dyn std::any::Any + Send>;

/// The answers for one flow, for as long as it is kept.
pub(crate) struct Kept {
    pub answers: watch::Receiver<Answer>,
    wants: Box<dyn Fn(Want) + Send + Sync>,
    gives: Box<dyn Fn(Place) + Send + Sync>,
}

impl Kept {
    pub(crate) fn new(
        answers: watch::Receiver<Answer>,
        wants: Box<dyn Fn(Want) + Send + Sync>,
        gives: Box<dyn Fn(Place) + Send + Sync>,
    ) -> Kept {
        Kept {
            answers,
            wants,
            gives,
        }
    }

    pub(crate) fn look(&self) {
        (self.wants)(Want::Look);
    }

    pub(crate) fn carried(&self) {
        (self.wants)(Want::Carried);
    }

    /// The place of the flow is the keeper's from here on: it is given back once
    /// the flow has ended and what was held of Windows for it is taken down. So
    /// there is never more to take down than there are places.
    pub(crate) fn give(&self, place: Place) {
        (self.gives)(place);
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        (self.wants)(Want::Gone);
    }
}

/// Who asks Windows whose the sockets of the flows are. The tests have their own.
pub(crate) trait Keeps: Send + Sync {
    /// From here on it is told whose the sockets are that a datagram from `from`
    /// can have come from: asked at once, and again as the flow wants it.
    fn keep(&self, from: SocketAddr) -> Kept;
}

/// The one that asks Windows, for all flows of this program.
pub(crate) fn keeper() -> Arc<dyn Keeps> {
    static KEEPER: LazyLock<Arc<Keeper<Windows>>> = LazyLock::new(|| Keeper::new(Windows));
    KEEPER.clone()
}

/// Called when a process that has a socket of a flow ends.
type Ended = Arc<dyn Fn() + Send + Sync>;

/// What is seen of the sockets of this PC. The tests have their own.
pub(crate) trait Sight: Send + Sync + 'static {
    /// What is held of the processes of a flow.
    type Held: Send + 'static;

    /// The UDP sockets of a family.
    fn opened(&self, family: u16) -> Opened;

    /// Holds the processes that have these sockets, if all are the user's and each
    /// can be the one that opened its socket: `None` if not. `ended` is called once
    /// one ends. Nothing is held for sockets of this program alone.
    fn hold(&self, sockets: &[Socket], ended: Ended) -> Option<Option<Self::Held>>;

    /// Whether a process that is held has ended, as far as is known now.
    fn over(held: &Self::Held) -> bool;
}

/// One thread that asks for all flows, from one look at the sockets of the PC. It
/// is there only while there are flows. The handles of the processes and what
/// waits for their end belong to it, and are taken down by it: never on a thread
/// that carries.
///
/// If it hangs, with Windows or with taking something down, no flow gets a new
/// answer, so all stand still, and one thread more, at the most, takes its place
/// as soon as a flow asks.
pub(crate) struct Keeper<S: Sight>(Arc<Shared<S>>);

struct Shared<S: Sight> {
    sight: S,
    state: Mutex<State<S::Held>>,
    wake: Condvar,
    /// Whether a flow carried something since Windows was last asked.
    carried: AtomicBool,
}

/// All of it is read and written under the one lock, and nothing of Windows is
/// called while that is held, but for `Sight::over`, which does not wait.
struct State<H> {
    flows: HashMap<u64, Entry<H>>,
    /// The number of the flow that came last.
    last: u64,
    /// Whether a flow waits for an answer.
    wanted: bool,
    /// Flows that have ended and hold something of Windows, until the thread has
    /// taken that down. One that was let in has its place still, so those are no
    /// more than places. One that was answered after its time, or when no place
    /// was left, has none: of those there are no more than one look answered, as
    /// the thread that asks takes them down before it asks again.
    gone: Vec<Entry<H>>,
    /// Which thread is the one that asks: the others end when they see it.
    runs: Option<u64>,
    turn: u64,
    /// How many threads there are, each until all it had is taken down.
    threads: usize,
    /// Since when the thread that asks is away with Windows, asking or taking
    /// down.
    began: Option<std::time::Instant>,
}

/// The fields are dropped in this order: the place is free only once what was
/// held is taken down.
struct Entry<H> {
    from: SocketAddr,
    tell: Arc<watch::Sender<Answer>>,
    /// What the flow is let in for. None before the first answer.
    sockets: Vec<Socket>,
    held: Option<H>,
    /// Set when a process ends that is held for the answer the flow has.
    ended: Arc<AtomicBool>,
    place: Option<Place>,
    lost: bool,
}

/// What a look found of one flow.
enum Found<H> {
    /// The very sockets it was let in for.
    Same(SystemTime),
    /// The first time: these, of the user's processes, with what is held of them
    /// and what tells that one of them ended.
    New(Vec<Socket>, Option<H>, Arc<AtomicBool>),
    Lost,
}

/// When the last of them was opened.
fn opened_last(sockets: &[Socket]) -> SystemTime {
    let last = sockets.iter().map(|(_, since)| *since).max();
    day_of(last.unwrap_or(u64::MAX))
}

/// What tells that a process has ended, for one try to hold the processes of a
/// flow: the mark, and what Windows calls. It ends the flow only if the answer the
/// flow has is the one of this try: a try of a thread that hung, and that
/// another took the place of, is nobody's answer.
fn ended_of(tell: &Arc<watch::Sender<Answer>>) -> (Arc<AtomicBool>, Ended) {
    let mark = Arc::<AtomicBool>::default();
    let (ended, tell) = (mark.clone(), tell.clone());
    let told: Ended = Arc::new(move || {
        ended.store(true, SeqCst);
        tell.send_if_modified(|answer| {
            let its = matches!(answer, Answer::Ours(ours) if Arc::ptr_eq(&ours.ended, &ended));
            if its {
                *answer = Answer::Lost;
            }
            its
        });
    });
    (mark, told)
}

/// How long is left of `span` after `since`. Nothing if there was no such moment.
fn left(since: Option<std::time::Instant>, span: Duration) -> Duration {
    since.map_or(Duration::ZERO, |since| span.saturating_sub(since.elapsed()))
}

/// A thread of the keeper counts until this is dropped. Never under the lock.
struct Counted<'a, S: Sight>(&'a Shared<S>, u64);

impl<S: Sight> Drop for Counted<'_, S> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.threads -= 1;
        // One that broke off is not the one that asks any more: the next that
        // wants something has another begun.
        if std::thread::panicking() && state.runs == Some(self.1) {
            state.runs = None;
            state.began = None;
        }
    }
}

impl<S: Sight> Keeper<S> {
    pub(crate) fn new(sight: S) -> Arc<Keeper<S>> {
        let state = State {
            flows: HashMap::new(),
            last: 0,
            wanted: false,
            gone: Vec::new(),
            runs: None,
            turn: 0,
            threads: 0,
            began: None,
        };
        Arc::new(Keeper(Arc::new(Shared {
            sight,
            state: Mutex::new(state),
            wake: Condvar::new(),
            carried: AtomicBool::new(false),
        })))
    }
}

impl<S: Sight> Keeps for Keeper<S> {
    fn keep(&self, from: SocketAddr) -> Kept {
        let (tell, answers) = watch::channel(Answer::Asked);
        let shared = self.0.clone();
        let mut state = shared.state();
        state.last += 1;
        let id = state.last;
        let entry = Entry {
            from,
            tell: Arc::new(tell),
            sockets: Vec::new(),
            held: None,
            ended: Arc::default(),
            place: None,
            lost: false,
        };
        state.flows.insert(id, entry);
        state.wanted = true;
        shared.runs(&mut state);
        drop(state);
        shared.wake.notify_all();
        let gives = shared.clone();
        Kept::new(
            answers,
            Box::new(move |want| shared.wants(id, want)),
            Box::new(move |place| gives.gives(id, place)),
        )
    }
}

impl<S: Sight> Shared<S> {
    fn state(&self) -> MutexGuard<'_, State<S::Held>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wants(self: &Arc<Self>, id: u64, want: Want) {
        // Told for each datagram: only the first since the last look is passed on.
        if want == Want::Carried && self.carried.load(Relaxed) {
            return;
        }
        let mut state = self.state();
        let mut gone = None;
        match want {
            Want::Look => state.wanted = true,
            Want::Carried => self.carried.store(true, Relaxed),
            Want::Gone => match state.flows.remove(&id) {
                // What holds something of Windows is taken down by the thread.
                Some(entry) if entry.held.is_some() => state.gone.push(entry),
                // What holds nothing is let go here and now: it does not pile up
                // if the thread hangs.
                entry => gone = entry,
            },
        }
        self.runs(&mut state);
        drop(state);
        drop(gone);
        self.wake.notify_all();
    }

    fn gives(&self, id: u64, place: Place) {
        let mut state = self.state();
        let spare = match state.flows.get_mut(&id) {
            Some(entry) => entry.place.replace(place),
            None => Some(place),
        };
        drop(state);
        drop(spare);
    }

    /// Sees to it that a thread asks if there is something to do: a new one if
    /// there is none, or if the one there is has hung and no other has taken its
    /// place yet.
    fn runs(self: &Arc<Self>, state: &mut State<S::Held>) {
        let hung = state.began.is_some_and(|began| began.elapsed() >= HUNG);
        let idle = state.flows.is_empty() && state.gone.is_empty();
        if idle || (state.runs.is_some() && !hung) || state.threads >= 2 {
            return;
        }
        state.turn += 1;
        let turn = state.turn;
        let shared = self.clone();
        let thread = std::thread::Builder::new().name("udp owners".to_string());
        // Counted before it runs, and until it has let go of all it had: `run`
        // comes back only then. If it breaks off, it counts no longer either, and
        // is taken for hung by the next that asks.
        let run = move || {
            let _counted = Counted(&shared, turn);
            shared.run(turn);
        };
        match thread.spawn(run) {
            Ok(_) => {
                state.threads += 1;
                state.runs = Some(turn);
                state.began = None;
            }
            // There is none to ask: the flows stand still until the next asks.
            Err(_) => tracing::warn!("no thread to ask whose the UDP sockets are"),
        }
    }

    /// The thread that asks is away with Windows from now on.
    fn away(&self, state: &mut State<S::Held>) {
        state.began = Some(std::time::Instant::now());
    }

    /// It is back, if it is still the one that asks.
    fn back(&self, turn: u64) -> MutexGuard<'_, State<S::Held>> {
        let mut state = self.state();
        if state.runs == Some(turn) {
            state.began = None;
        }
        state
    }

    fn run(self: &Arc<Self>, turn: u64) {
        // When the last look began, and when it was over.
        let mut last: Option<(std::time::Instant, std::time::Instant)> = None;
        loop {
            let mut state = self.state();
            loop {
                if state.runs != Some(turn) {
                    return;
                }
                if !state.gone.is_empty() {
                    let gone = std::mem::take(&mut state.gone);
                    // Taking a wait back can wait for Windows: not under the lock,
                    // and one that is stuck there is stuck as with a look.
                    self.away(&mut state);
                    drop(state);
                    drop(gone);
                    state = self.back(turn);
                    continue;
                }
                if state.flows.is_empty() {
                    state.runs = None;
                    return;
                }
                let rested = left(last.map(|(_, over)| over), APART);
                let rest = if state.wanted {
                    rested
                } else if self.carried.load(Relaxed) {
                    // From one beginning to the next, however long a look takes.
                    left(last.map(|(began, _)| began), EVERY).max(rested)
                } else {
                    // Nothing is carried and nothing waits: Windows is not asked.
                    state = self
                        .wake
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                    continue;
                };
                if rest.is_zero() {
                    break;
                }
                let waited = self.wake.wait_timeout(state, rest);
                state = waited.unwrap_or_else(PoisonError::into_inner).0;
            }
            state.wanted = false;
            self.carried.store(false, Relaxed);
            let began = std::time::Instant::now();
            self.away(&mut state);
            let known =
                |entry: &Entry<S::Held>| (entry.from, entry.sockets.clone(), entry.tell.clone());
            let flows = state.flows.iter().filter(|(_, entry)| !entry.lost);
            let flows: Vec<_> = flows.map(|(id, entry)| (*id, known(entry))).collect();
            drop(state);

            let taken = Stamp::now();
            let found = self.look(flows);

            let mut state = self.state();
            if state.runs != Some(turn) {
                // It hung, and another has its place: what it found is too old.
                // What it holds is taken down before it counts no longer.
                drop(state);
                drop(found);
                return;
            }
            let there = Stamp::now();
            let mut spare = Vec::new();
            for (id, found) in found {
                let Some(entry) = state.flows.get_mut(&id) else {
                    spare.push(found);
                    continue;
                };
                let opened = match found {
                    Found::Same(opened) => Some(opened),
                    Found::New(sockets, held, ended) => {
                        let opened = opened_last(&sockets);
                        entry.sockets = sockets;
                        // Nothing is taken down under the lock.
                        spare.push(Found::New(
                            Vec::new(),
                            entry.held.take(),
                            entry.ended.clone(),
                        ));
                        entry.held = held;
                        entry.ended = ended;
                        Some(opened)
                    }
                    Found::Lost => None,
                };
                // Windows tells the end of a process by itself. Should that come
                // late, it is seen here, with each look.
                let over = entry.ended.load(SeqCst) || entry.held.as_ref().is_some_and(S::over);
                let answer = match opened.filter(|_| !over) {
                    Some(opened) => Answer::Ours(Arc::new(Ours {
                        taken,
                        there,
                        opened,
                        ended: entry.ended.clone(),
                    })),
                    None => {
                        entry.lost = true;
                        Answer::Lost
                    }
                };
                entry.tell.send_replace(answer);
            }
            drop(state);
            drop(spare);
            drop(self.back(turn));
            last = Some((began, std::time::Instant::now()));
        }
    }

    /// One look at the sockets of the PC, for all flows.
    #[allow(clippy::type_complexity)]
    fn look(
        &self,
        flows: Vec<(u64, (SocketAddr, Vec<Socket>, Arc<watch::Sender<Answer>>))>,
    ) -> Vec<(u64, Found<S::Held>)> {
        let mut seen = Seen::new(&self.sight);
        let mut found = Vec::new();
        let mut held = Vec::new();
        for (id, (from, sockets, tell)) in flows {
            let now = seen.senders(from).filter(|now| !now.is_empty());
            let one = match now {
                None => Found::Lost,
                Some(now) if !sockets.is_empty() => match now == sockets {
                    true => Found::Same(opened_last(&now)),
                    false => Found::Lost,
                },
                Some(now) => {
                    let (mark, ended) = ended_of(&tell);
                    match self.sight.hold(&now, ended) {
                        Some(hold) => {
                            held.push((id, from, now, hold, mark));
                            continue;
                        }
                        None => Found::Lost,
                    }
                }
            };
            found.push((id, one));
        }
        if held.is_empty() {
            return found;
        }
        // Each process is held now, so its number is nobody else's: if the sockets
        // are still its own, it is the process that Windows meant the first time.
        let mut seen = Seen::new(&self.sight);
        for (id, from, sockets, hold, mark) in held {
            let still = seen.senders(from).is_some_and(|now| now == sockets);
            let one = match still {
                true => Found::New(sockets, hold, mark),
                false => Found::Lost,
            };
            found.push((id, one));
        }
        found
    }
}

/// The sockets of the PC as they are at one moment: each family is asked for once,
/// and only if a flow needs it.
struct Seen<'a, S: Sight> {
    sight: &'a S,
    old: Option<Opened>,
    new: Option<Opened>,
}

impl<'a, S: Sight> Seen<'a, S> {
    fn new(sight: &'a S) -> Seen<'a, S> {
        Seen {
            sight,
            old: None,
            new: None,
        }
    }

    fn senders(&mut self, from: SocketAddr) -> Option<Vec<Socket>> {
        let family = family(from);
        let opened = match family {
            AF_INET6 => &mut self.new,
            _ => &mut self.old,
        };
        let opened = opened.get_or_insert_with(|| self.sight.opened(family));
        senders(from, opened.as_deref())
    }
}

/// What Windows tells.
pub(crate) struct Windows;

impl Sight for Windows {
    type Held = Watch;

    fn opened(&self, family: u16) -> Opened {
        opened(family)
    }

    fn hold(&self, sockets: &[Socket], ended: Ended) -> Option<Option<Watch>> {
        let own = user_of(std::process::id())?;
        let mut known = Vec::new();
        let mut processes = Vec::new();
        for (pid, since) in sockets {
            if known.contains(pid) {
                continue;
            }
            known.push(*pid);
            let began = if *pid == std::process::id() {
                // SAFETY: takes no pointers. The handle of this process itself needs
                // no closing: it is a number that means it.
                began(unsafe { GetCurrentProcess() })?
            } else {
                let process = open(*pid)?;
                if user_of_process(process.as_raw_handle())? != own {
                    return None;
                }
                let began = began(process.as_raw_handle())?;
                processes.push(process);
                began
            };
            // Windows goes on listing a socket under the number of the process that
            // opened it after that has ended, if another inherited the socket, and
            // the number can be a new process' by then: this program's, too. One
            // that began after the socket was opened is not the one that opened it.
            if began > *since {
                // So that it can be told from one that is simply not the user's.
                // Not for each try: a program goes on sending.
                static TOLD: Mutex<Option<std::time::Instant>> = Mutex::new(None);
                let mut told = TOLD.lock().unwrap_or_else(PoisonError::into_inner);
                if told.is_none_or(|told| told.elapsed() >= Duration::from_secs(60)) {
                    *told = Some(std::time::Instant::now());
                    tracing::warn!(
                        "a UDP program is not let in: its process began after its socket \
                         was opened, as it is after the clock was set back"
                    );
                }
                return None;
            }
        }
        if processes.is_empty() {
            return Some(None);
        }
        Watch::of(processes, ended).ok().map(Some)
    }

    fn over(held: &Watch) -> bool {
        held.over()
    }
}

/// Whether what can have sent a datagram from `from` are sockets of the user, at
/// this moment.
fn sent_by_user(from: SocketAddr) -> bool {
    let now = || senders(from, opened(family(from)).as_deref());
    let Some(sockets) = now().filter(|sockets| !sockets.is_empty()) else {
        return false;
    };
    let Some(_held) = Windows.hold(&sockets, Arc::new(|| ())) else {
        return false;
    };
    now() == Some(sockets)
}

/// Tells when one of some processes ends, for as long as it is kept.
pub(crate) struct Watch {
    /// What Windows waits with for each process.
    waits: Vec<HANDLE>,
    /// Called by Windows, on a thread of its own. Shared with it until the waits
    /// are taken back.
    ended: *mut Ended,
    /// Open as long as they are waited for.
    processes: Vec<OwnedHandle>,
}

// SAFETY: the handles are used only to take the waits back, which any thread may
// do, and what `ended` points to may be called from any thread.
unsafe impl Send for Watch {}

impl Watch {
    fn of(processes: Vec<OwnedHandle>, ended: Ended) -> io::Result<Watch> {
        let mut watch = Watch {
            waits: Vec::new(),
            ended: Box::into_raw(Box::new(ended)),
            processes,
        };
        for process in &watch.processes {
            let mut wait = std::ptr::null_mut();
            // SAFETY: the process is open as long as `watch` lives, which takes the
            // wait back before it closes it, and `ended` is valid until then.
            let waits = unsafe {
                RegisterWaitForSingleObject(
                    &mut wait,
                    process.as_raw_handle(),
                    Some(ended_process),
                    watch.ended.cast(),
                    INFINITE,
                    WT_EXECUTEONLYONCE,
                )
            };
            if waits == 0 {
                return Err(io::Error::last_os_error());
            }
            watch.waits.push(wait);
        }
        Ok(watch)
    }

    /// Whether one of the processes has ended. Does not wait.
    fn over(&self) -> bool {
        // SAFETY: the process is open as long as this value lives.
        let ended = |process: &OwnedHandle| unsafe {
            WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_OBJECT_0
        };
        self.processes.iter().any(ended)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        for wait in &self.waits {
            // SAFETY: the wait is this value's own. With this handle Windows returns
            // only once it calls `ended_process` no more.
            unsafe { UnregisterWaitEx(*wait, INVALID_HANDLE_VALUE) };
        }
        // SAFETY: it was made by `Box::into_raw`, and nobody else has it any more.
        drop(unsafe { Box::from_raw(self.ended) });
    }
}

/// Called by Windows when a process has ended.
unsafe extern "system" fn ended_process(ended: *mut c_void, _: bool) {
    // SAFETY: it is the `Ended` of a `Watch`, which lives until its waits are
    // taken back.
    unsafe { (*ended.cast::<Ended>())() };
}

/// The process `pid`, to ask whose it is and to see it end.
fn open(pid: u32) -> Option<OwnedHandle> {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: takes no pointers.
    let process = unsafe { OpenProcess(access, 0, pid) };
    // SAFETY: the handle is new and belongs to no one else.
    (!process.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(process) })
}

/// When a process began, as Windows counts time.
fn began(process: HANDLE) -> Option<u64> {
    let mut times = [FILETIME::default(); 4];
    let [began, ended, kernel, user] = &mut times;
    // SAFETY: the process is open, and what is filled in outlives the call.
    let told = unsafe { GetProcessTimes(process, began, ended, kernel, user) };
    (told != 0)
        .then(|| u64::from(times[0].dwHighDateTime) << 32 | u64::from(times[0].dwLowDateTime))
}

/// The SID of the user of a process, as bytes. `None` if Windows does not tell.
type UserOf = fn(u32) -> Option<Vec<u8>>;

/// A TCP connection of this PC, from the side of the process `pid`.
#[derive(Debug, Clone, Copy)]
struct Connection {
    from: SocketAddr,
    to: SocketAddr,
    /// It is there and not yet over: also one of which one side has said all.
    stands: bool,
    pid: u32,
}

/// `None` if Windows does not tell.
type Connections = Option<Vec<Connection>>;

/// An address as it is compared: Windows writes an old one that a socket for both
/// families has as a new one.
fn plain(at: SocketAddr) -> SocketAddr {
    SocketAddr::new(at.ip().to_canonical(), at.port())
}

/// The processes that can have the connection from `from` to `to`. `None` if
/// Windows does not tell of one of the families.
fn connected(
    from: SocketAddr,
    to: SocketAddr,
    old: Connections,
    new: Connections,
) -> Option<Vec<u32>> {
    let (from, to) = (plain(from), plain(to));
    let both = old?.into_iter().chain(new?);
    let its = both.filter(|one| one.stands && plain(one.from) == from && plain(one.to) == to);
    Some(its.map(|one| one.pid).collect())
}

/// The family that a datagram from `from` came by. Windows lists a socket for both
/// families, as Java has, with the old ones too, and one of the new family alone
/// cannot send from an old address: so only the sockets of that family count.
fn family(from: SocketAddr) -> u16 {
    if plain(from).is_ipv4() {
        AF_INET
    } else {
        AF_INET6
    }
}

/// Where the UDP sockets of a family are, with the process that has each and when
/// it was opened. `None` if Windows does not tell.
type Opened = Option<Vec<(SocketAddr, u32, u64)>>;

/// The sockets that can have sent a datagram that came from `from`, among `opened`
/// of its family: those at that address or at every one. Each with its process and
/// when it was opened, in order. `None` if Windows does not tell.
fn senders(from: SocketAddr, opened: Option<&[(SocketAddr, u32, u64)]>) -> Option<Vec<Socket>> {
    let from = plain(from);
    let there = |ip: IpAddr| ip.is_unspecified() || ip == from.ip();
    let its = opened?.iter();
    let its = its.filter(|(at, _, _)| at.port() == from.port() && there(at.ip()));
    let mut its: Vec<Socket> = its.map(|(_, pid, since)| (*pid, *since)).collect();
    its.sort_unstable();
    Some(its)
}

/// Whether all of `owners` run as the user of this process, and there is one.
fn same_user(owners: Option<Vec<u32>>, user_of: UserOf) -> bool {
    let (Some(owners), Some(own)) = (owners, user_of(std::process::id())) else {
        return false;
    };
    // Each that could be it: where two have it, both are to be the user's.
    let ours = |pid: &u32| *pid == std::process::id() || user_of(*pid).as_ref() == Some(&own);
    !owners.is_empty() && owners.iter().all(ours)
}

/// The SID of the user that the process `pid` runs as.
fn user_of(pid: u32) -> Option<Vec<u8>> {
    if pid == std::process::id() {
        // SAFETY: takes no pointers. The handle of this process itself needs no
        // closing: it is a number that means it.
        return user_of_process(unsafe { GetCurrentProcess() });
    }
    user_of_process(open(pid)?.as_raw_handle())
}

/// The SID of the user that a process runs as, which is open to be asked.
fn user_of_process(process: HANDLE) -> Option<Vec<u8>> {
    let mut token = std::ptr::null_mut();
    // SAFETY: the process is open, and `token` outlives the call.
    let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
    if opened == 0 {
        return None;
    }
    // SAFETY: as above.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // A SID has at most 68 bytes. Of `u64` to be aligned.
    let mut user = [0u64; 32];
    let mut size = 0;
    // SAFETY: the room is as large as is said. What is filled in is a `TOKEN_USER`
    // whose SID lies in the same room, and is valid.
    unsafe {
        let told = GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut size,
        );
        if told == 0 {
            return None;
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        // Its length: eight bytes and four for each of the numbers it counts.
        let length = 8 + 4 * usize::from(*sid.cast::<u8>().add(1));
        Some(std::slice::from_raw_parts(sid.cast::<u8>(), length).to_vec())
    }
}

/// Where something listens, with the number of the process that does. `None` if
/// Windows does not tell.
type Listed = Option<Vec<(SocketAddr, u32)>>;

fn find(owners: Listed, port: u16) -> Result<Option<Owner>, Unknown> {
    let here = |ip: IpAddr| ip.is_unspecified() || ip == Ipv4Addr::LOCALHOST;
    let mut owners = owners.ok_or(Unknown)?.into_iter();
    let owner = owners.find(|(at, _)| at.port() == port && here(at.ip()));
    Ok(owner.map(|(_, pid)| Owner(pid)))
}

/// What listens, or with `connected` the TCP connections there are. For UDP it is
/// the same.
fn listed(proto: Proto, family: u16, connected: bool) -> Listed {
    const TCP4: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    const TCP6: usize = size_of::<MIB_TCP6ROW_OWNER_PID>() / 4;
    const UDP4: usize = size_of::<MIB_UDPROW_OWNER_PID>() / 4;
    const UDP6: usize = size_of::<MIB_UDP6ROW_OWNER_PID>() / 4;
    // The rows are made of numbers of four bytes: here are the places of the address
    // and the port, and the process is the last.
    match (proto, family) {
        (Proto::Tcp, AF_INET6) => rows::<TCP6>(proto, family, connected, 0, 5),
        (Proto::Udp, AF_INET6) => rows::<UDP6>(proto, family, connected, 0, 5),
        (Proto::Tcp, _) => rows::<TCP4>(proto, family, connected, 1, 2),
        (Proto::Udp, _) => rows::<UDP4>(proto, family, connected, 0, 1),
    }
}

fn rows<const N: usize>(
    proto: Proto,
    family: u16,
    connected: bool,
    address: usize,
    port: usize,
) -> Listed {
    let owner = |row: [u32; N]| (at(family, &row[address..], row[port]), row[N - 1]);
    let kind = match (proto, connected) {
        (Proto::Tcp, true) => TCP_TABLE_OWNER_PID_CONNECTIONS,
        (Proto::Tcp, false) => TCP_TABLE_OWNER_PID_LISTENER,
        (Proto::Udp, _) => UDP_TABLE_OWNER_PID,
    };
    Some(
        table::<N>(proto, family, kind, 1)?
            .into_iter()
            .map(owner)
            .collect(),
    )
}

/// An address of a row: the numbers of the IP, and the port, which is in the byte
/// order of the network, in the lower half.
fn at(family: u16, ip: &[u32], port: u32) -> SocketAddr {
    let ip = if family == AF_INET6 {
        let mut bytes = [0; 16];
        for (bytes, number) in bytes.chunks_mut(4).zip(ip) {
            bytes.copy_from_slice(&number.to_ne_bytes());
        }
        IpAddr::from(bytes)
    } else {
        IpAddr::from(ip[0].to_ne_bytes())
    };
    SocketAddr::new(ip, u16::from_be(port as u16))
}

/// The UDP sockets of a family, each with when it was opened.
fn opened(family: u16) -> Opened {
    const UDP4: usize = size_of::<MIB_UDPROW_OWNER_MODULE>() / 4;
    const UDP6: usize = size_of::<MIB_UDP6ROW_OWNER_MODULE>() / 4;
    // The time is a number of eight bytes, after the process and a gap; the new rows
    // have a number for the network card after the address.
    let since = |low: u32, high: u32| u64::from(high) << 32 | u64::from(low);
    Some(if family == AF_INET6 {
        let rows = table::<UDP6>(Proto::Udp, family, UDP_TABLE_OWNER_MODULE, 2)?;
        let one = |row: [u32; UDP6]| (at(family, &row[0..], row[5]), row[6], since(row[8], row[9]));
        rows.into_iter().map(one).collect()
    } else {
        let rows = table::<UDP4>(Proto::Udp, family, UDP_TABLE_OWNER_MODULE, 2)?;
        let one = |row: [u32; UDP4]| (at(family, &row[0..], row[1]), row[2], since(row[4], row[5]));
        rows.into_iter().map(one).collect()
    })
}

/// The TCP connections of a family, each with both of its ends.
fn connections(family: u16) -> Connections {
    const TCP4: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    const TCP6: usize = size_of::<MIB_TCP6ROW_OWNER_PID>() / 4;
    // `MIB_TCP_STATE`: from established to waiting for the other side to close.
    let stands = |state: u32| (5..=8).contains(&state);
    // The old rows begin with the state; the new ones have it before the process,
    // and a number for the network card after each address.
    Some(if family == AF_INET6 {
        let rows = table::<TCP6>(Proto::Tcp, family, TCP_TABLE_OWNER_PID_CONNECTIONS, 1)?;
        let one = |row: [u32; TCP6]| Connection {
            from: at(family, &row[0..], row[5]),
            to: at(family, &row[6..], row[11]),
            stands: stands(row[12]),
            pid: row[13],
        };
        rows.into_iter().map(one).collect()
    } else {
        let rows = table::<TCP4>(Proto::Tcp, family, TCP_TABLE_OWNER_PID_CONNECTIONS, 1)?;
        let one = |row: [u32; TCP4]| Connection {
            from: at(family, &row[1..], row[2]),
            to: at(family, &row[3..], row[4]),
            stands: stands(row[0]),
            pid: row[5],
        };
        rows.into_iter().map(one).collect()
    })
}

/// The rows of a table of Windows, which are made of numbers of four bytes.
///
/// `kind` is which table of the protocol, and `first` where its first row begins:
/// the number of rows comes first, and rows with a number of eight bytes begin at
/// the next place that such a number can have.
fn table<const N: usize>(
    proto: Proto,
    family: u16,
    kind: i32,
    first: usize,
) -> Option<Vec<[u32; N]>> {
    let mut table: Vec<u32> = vec![0; 4096];
    // It can grow between two calls.
    for _ in 0..10 {
        let mut size = (table.len() * 4) as u32;
        let (to, family) = (table.as_mut_ptr().cast(), u32::from(family));
        // SAFETY: the table is as large as `size` says, and both outlive the call.
        let result = unsafe {
            match proto {
                Proto::Tcp => GetExtendedTcpTable(to, &mut size, 0, family, kind, 0),
                Proto::Udp => GetExtendedUdpTable(to, &mut size, 0, family, kind, 0),
            }
        };
        match result {
            NO_ERROR => {
                let (all, _) = table[first..].as_chunks::<N>();
                return Some(all.iter().take(table[0] as usize).copied().collect());
            }
            ERROR_INSUFFICIENT_BUFFER => table.resize(size as usize / 4 + 256, 0),
            _ => break,
        }
    }
    None
}

/// Whether this program still has any of these UDP ports. `Unknown` also where another
/// program has one by now.
pub(crate) fn has_any(sockets: &[SocketAddr]) -> Result<bool, Unknown> {
    let listed = |family| listed(Proto::Udp, family, false);
    any(sockets, std::process::id(), listed)
}

fn any(sockets: &[SocketAddr], this: u32, listed: impl Fn(u16) -> Listed) -> Result<bool, Unknown> {
    let mut owners = Vec::new();
    for (family, bound) in [
        (AF_INET, sockets.iter().any(SocketAddr::is_ipv4)),
        (AF_INET6, sockets.iter().any(SocketAddr::is_ipv6)),
    ] {
        if bound {
            owners.extend(listed(family).ok_or(Unknown)?);
        }
    }
    let meets = |one: &SocketAddr, other: &SocketAddr| {
        let (ip, others) = (one.ip(), other.ip());
        let same = ip == others || ip.is_unspecified() || others.is_unspecified();
        one.port() == other.port() && one.is_ipv4() == other.is_ipv4() && same
    };
    owners.retain(|(at, _)| sockets.iter().any(|socket| meets(at, socket)));
    if owners.iter().any(|(_, pid)| *pid == this) {
        Ok(true)
    } else if owners.is_empty() && !sockets.is_empty() {
        Ok(false)
    } else {
        Err(Unknown)
    }
}

impl Owner {
    /// The file name of the program, or `None` if Windows does not tell it.
    pub fn program(&self) -> Option<String> {
        // SAFETY: takes no pointers.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, self.0) };
        if process.is_null() {
            return None;
        }
        // SAFETY: the handle is new and belongs to no one else.
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        let mut path = vec![0u16; 32768];
        let mut length = path.len() as u32;
        // SAFETY: the process is open, and `path` is as long as `length` says.
        let done = unsafe {
            QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
        };
        if done == 0 {
            return None;
        }
        let path = OsString::from_wide(&path[..length as usize]);
        let name = Path::new(&path).file_name()?;
        Some(name.to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn a_port_is_taken_by_who_listens_where_127_0_0_1_comes_to() {
        let rows = |ip: [u8; 4]| Some(vec![(SocketAddr::new(ip.into(), 5), 77)]);
        assert_eq!(find(rows([0, 0, 0, 0]), 5), Ok(Some(Owner(77))));
        assert_eq!(find(rows([127, 0, 0, 1]), 5), Ok(Some(Owner(77))));
        assert_eq!(find(rows([127, 0, 0, 2]), 5), Ok(None));
        assert_eq!(find(rows([0, 0, 0, 0]), 6), Ok(None));
        // Not free, but not known.
        assert_eq!(find(None, 5), Err(Unknown));
    }

    #[test]
    fn a_port_is_free_only_if_every_family_was_seen_to_be() {
        let at = |text: &str| text.parse::<SocketAddr>().unwrap();
        let both = [at("0.0.0.0:5"), at("[::]:6")];
        let look = |old: Listed, new: Listed| {
            any(&both, 1, |family| match family {
                AF_INET => old.clone(),
                _ => new.clone(),
            })
        };
        let none = || Some(vec![]);
        let one = |text: &str, pid| Some(vec![(at(text), pid)]);
        assert_eq!(look(none(), none()), Ok(false));
        assert_eq!(look(one("0.0.0.0:7", 1), one("[::]:5", 1)), Ok(false));
        assert_eq!(look(one("0.0.0.0:5", 1), none()), Ok(true));
        assert_eq!(look(none(), one("[::]:6", 1)), Ok(true));
        // Not told, for the one or the other.
        assert_eq!(look(None, none()), Err(Unknown));
        assert_eq!(look(none(), None), Err(Unknown));
        // Another program was faster, at every address or at one.
        assert_eq!(look(one("0.0.0.0:5", 2), none()), Err(Unknown));
        assert_eq!(look(none(), one("[::1]:6", 2)), Err(Unknown));
        // Only what was bound is looked at, and nothing is known of nothing.
        let old = |family| if family == AF_INET { none() } else { None };
        assert_eq!(any(&both[..1], 1, old), Ok(false));
        assert_eq!(any(&[], 1, |_| none()), Err(Unknown));
    }

    /// The process 7 is another account's, 8 is this user's, and of 9 nothing is told.
    const USER_OF: UserOf = |pid| match pid {
        7 => Some(vec![1, 1, 7]),
        9 => None,
        _ => Some(vec![1, 1, 8]),
    };

    fn at(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn only_a_program_of_the_same_user_is_let_in() {
        let me = std::process::id();
        let let_in = |owners: &[u32]| same_user(Some(owners.to_vec()), USER_OF);
        assert!(let_in(&[me]));
        assert!(let_in(&[8]));
        assert!(let_in(&[8, me]));
        // It could be either.
        assert!(!let_in(&[8, 7]));
        assert!(!let_in(&[7]));
        assert!(!let_in(&[9]));
        // Nobody has it, or Windows does not tell.
        assert!(!let_in(&[]));
        assert!(!same_user(None, USER_OF));
    }

    #[test]
    fn only_the_connection_between_the_two_counts_for_tcp() {
        let (from, to) = (at("127.0.0.1:5"), at("127.0.0.1:25565"));
        const STANDS: bool = true;
        let found = |old: &[(&str, &str, bool, u32)], new: &[(&str, &str, bool, u32)]| {
            let rows = |rows: &[(&str, &str, bool, u32)]| {
                let one = |(from, to, stands, pid): &(&str, &str, bool, u32)| Connection {
                    from: at(from),
                    to: at(to),
                    stands: *stands,
                    pid: *pid,
                };
                Some(rows.iter().map(one).collect())
            };
            connected(from, to, rows(old), rows(new)).unwrap()
        };
        assert_eq!(
            found(&[("127.0.0.1:5", "127.0.0.1:25565", STANDS, 8)], &[]),
            [8]
        );
        // As Java has its sockets.
        let java = (
            "[::ffff:127.0.0.1]:5",
            "[::ffff:127.0.0.1]:25565",
            STANDS,
            8,
        );
        assert_eq!(found(&[], &[java]), [8]);
        // What only shares the port it came from is another connection: one of the
        // new family, one to another port or address, the launcher's own end of it,
        // and one that is over.
        let others = [
            ("127.0.0.1:5", "127.0.0.1:80", STANDS, 7),
            ("127.0.0.1:5", "127.0.0.2:25565", STANDS, 7),
            ("127.0.0.2:5", "127.0.0.1:25565", STANDS, 7),
            ("127.0.0.1:25565", "127.0.0.1:5", STANDS, 7),
            ("127.0.0.1:5", "127.0.0.1:25565", !STANDS, 7),
        ];
        let new = [
            ("[::1]:5", "[::1]:25565", STANDS, 7),
            ("[::1]:5", "[::1]:80", STANDS, 7),
        ];
        assert_eq!(found(&others, &new), [0u32; 0]);
        let mut all = others.to_vec();
        all.push(("127.0.0.1:5", "127.0.0.1:25565", STANDS, 8));
        assert_eq!(found(&all, &new), [8]);
        // Windows does not tell.
        assert_eq!(connected(from, to, None, Some(vec![])), None);
        assert_eq!(connected(from, to, Some(vec![]), None), None);
    }

    #[test]
    fn only_a_socket_that_can_have_sent_it_counts_for_udp() {
        let rows = |rows: &[(&str, u32, u64)]| -> Opened {
            let one = |(text, pid, since): &(&str, u32, u64)| (at(text), *pid, *since);
            Some(rows.iter().map(one).collect())
        };
        let sent = |from: &str, opened: &[(&str, u32, u64)]| {
            senders(at(from), rows(opened).as_deref()).unwrap()
        };
        let old = "127.0.0.1:5";
        assert_eq!(sent(old, &[("127.0.0.1:5", 8, 1)]), [(8, 1)]);
        assert_eq!(sent(old, &[("0.0.0.0:5", 8, 1)]), [(8, 1)]);
        // Another port, or another address of this PC, is not what came.
        let others = [("127.0.0.1:6", 7, 1), ("127.0.0.2:5", 7, 1)];
        assert_eq!(sent(old, &others), [(0u32, 0u64); 0]);
        // Two that could be it are both told, in an order that is always the same.
        let two = [("127.0.0.1:5", 8, 2), ("0.0.0.0:5", 7, 1)];
        assert_eq!(sent(old, &two), [(7, 1), (8, 2)]);
        assert_eq!(
            sent(
                "[::1]:5",
                &[("[::1]:5", 8, 1), ("[::]:5", 8, 2), ("[::2]:5", 7, 3)]
            ),
            [(8, 1), (8, 2)]
        );
        // Windows does not tell.
        assert_eq!(senders(at(old), None), None);
        // What came by the old family is looked for among the old sockets, where
        // Windows lists one for both families too: one of the new family alone, of
        // whomever, cannot have sent it. And the other way round.
        assert_eq!(family(at(old)), AF_INET);
        assert_eq!(family(at("[::ffff:127.0.0.1]:5")), AF_INET);
        assert_eq!(family(at("[::1]:5")), AF_INET6);
    }

    /// What the keeper says next of a flow.
    async fn told(kept: &mut Kept) -> Answer {
        let limit = Duration::from_secs(3);
        let changed = tokio::time::timeout(limit, kept.answers.changed()).await;
        changed.expect("no answer").unwrap();
        kept.answers.borrow().clone()
    }

    /// Whether nothing is said of a flow for so long.
    async fn quiet(kept: &mut Kept, millis: u64) -> bool {
        let limit = Duration::from_millis(millis);
        tokio::time::timeout(limit, kept.answers.changed())
            .await
            .is_err()
    }

    /// A door that is waited at while it is shut.
    #[derive(Default)]
    struct Gate {
        shut: Mutex<bool>,
        moved: Condvar,
    }

    impl Gate {
        fn shut(&self) {
            *self.shut.lock().unwrap() = true;
        }

        fn open(&self) {
            *self.shut.lock().unwrap() = false;
            self.moved.notify_all();
        }

        fn pass(&self) {
            let mut shut = self.shut.lock().unwrap();
            while *shut {
                shut = self.moved.wait(shut).unwrap();
            }
        }
    }

    /// Sockets that are made up, all of this program. Counts how often it is
    /// looked at, and can hang.
    #[derive(Default)]
    struct MadeUp {
        sockets: Mutex<Vec<(SocketAddr, u32, u64)>>,
        looks: AtomicUsize,
        /// When each look began.
        began: Mutex<Vec<std::time::Instant>>,
        /// How long each look takes.
        slow: Mutex<Duration>,
        /// The look of this number does not come back while `hung` is shut.
        hangs_at: AtomicUsize,
        hung: Gate,
        /// The threads that took down what was held.
        taken_down: Arc<Mutex<Vec<std::thread::ThreadId>>>,
        /// What is held cannot be taken down while this is shut.
        down: Arc<Gate>,
        /// What the sockets are once a process was held.
        then: Mutex<Option<Vec<(SocketAddr, u32, u64)>>>,
        /// The sockets are this program's own: nothing is held for them.
        holds_nothing: AtomicBool,
        /// What is to be called when a process ends, of each time one was held.
        ended: Mutex<Vec<Ended>>,
        /// The processes have ended, and nobody was told.
        over: Arc<AtomicBool>,
    }

    struct Held {
        taken_down: Arc<Mutex<Vec<std::thread::ThreadId>>>,
        down: Arc<Gate>,
        over: Arc<AtomicBool>,
    }

    impl Drop for Held {
        fn drop(&mut self) {
            self.down.pass();
            let taken_down = self.taken_down.lock();
            taken_down.unwrap().push(std::thread::current().id());
        }
    }

    impl MadeUp {
        fn with_ports(ports: std::ops::RangeInclusive<u16>) -> MadeUp {
            let made_up = MadeUp::default();
            let one = |port| (SocketAddr::from((Ipv4Addr::LOCALHOST, port)), 7, 1);
            *made_up.sockets.lock().unwrap() = ports.map(one).collect();
            made_up
        }

        /// The look that is the `nth` from now hangs.
        fn hang_at(&self, nth: usize) {
            self.hung.shut();
            self.hangs_at.store(self.looks.load(SeqCst) + nth, SeqCst);
        }
    }

    impl Sight for MadeUp {
        type Held = Held;

        fn opened(&self, _: u16) -> Opened {
            let look = self.looks.fetch_add(1, SeqCst) + 1;
            self.began.lock().unwrap().push(std::time::Instant::now());
            let slow = *self.slow.lock().unwrap();
            std::thread::sleep(slow);
            if self.hangs_at.load(SeqCst) == look {
                self.hung.pass();
            }
            Some(self.sockets.lock().unwrap().clone())
        }

        fn hold(&self, _: &[Socket], ended: Ended) -> Option<Option<Held>> {
            if let Some(then) = self.then.lock().unwrap().take() {
                *self.sockets.lock().unwrap() = then;
            }
            if self.holds_nothing.load(SeqCst) {
                return Some(None);
            }
            self.ended.lock().unwrap().push(ended);
            Some(Some(Held {
                taken_down: self.taken_down.clone(),
                down: self.down.clone(),
                over: self.over.clone(),
            }))
        }

        fn over(held: &Held) -> bool {
            held.over.load(SeqCst)
        }
    }

    /// Until so many threads of the keeper are left.
    async fn threads(keeper: &Keeper<MadeUp>, left: usize) {
        let since = std::time::Instant::now();
        while keeper.0.state().threads != left {
            assert!(since.elapsed() < Duration::from_secs(3), "the threads stay");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn program(port: u16) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, port))
    }

    #[tokio::test]
    async fn a_socket_that_is_opened_anew_is_not_the_one_that_was_let_in() {
        let bind = |at: SocketAddr| {
            let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None);
            let socket = socket.unwrap();
            socket.bind(&at.into()).unwrap();
            socket
        };
        let keeper = Keeper::new(Windows);
        let first = bind(at("127.0.0.1:0"));
        let from = first.local_addr().unwrap().as_socket().unwrap();
        let mut kept = keeper.keep(from);
        let Answer::Ours(ours) = told(&mut kept).await else {
            panic!("the socket of this program is not let in");
        };
        // The answer is as old as the look, and the socket older than that.
        assert!(ours.taken.age() < GOOD && ours.opened <= day());
        kept.look();
        assert!(told(&mut kept).await.good().is_some());
        // Closed, and then nobody's.
        drop(first);
        kept.look();
        assert!(told(&mut kept).await.lost());
        // The same program opens the port again, as another could.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _second = bind(from);
        let mut anew = keeper.keep(from);
        let Answer::Ours(new) = told(&mut anew).await else {
            panic!("the new socket is not let in");
        };
        assert!(new.opened > ours.opened);
        // The flow of the old one is over for good.
        kept.look();
        assert!(quiet(&mut kept, 100).await && kept.answers.borrow().lost());
        // A port that nobody has.
        let mut nobody = keeper.keep(at("127.0.0.1:1"));
        assert!(told(&mut nobody).await.lost());
    }

    /// One socket, of a process that there really is.
    struct Program(u32, u64);

    impl Sight for Program {
        type Held = Watch;

        fn opened(&self, _: u16) -> Opened {
            Some(vec![(program(5), self.0, self.1)])
        }

        fn hold(&self, sockets: &[Socket], ended: Ended) -> Option<Option<Watch>> {
            Windows.hold(sockets, ended)
        }

        fn over(held: &Watch) -> bool {
            Windows::over(held)
        }
    }

    #[tokio::test]
    async fn it_is_told_at_once_when_the_program_ends() {
        use std::os::windows::process::CommandExt;
        // Without a window, and for longer than this test.
        let mut child = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .unwrap();
        // It began before now, and is this user's.
        let process = open(child.id()).unwrap();
        assert!(began(process.as_raw_handle()).unwrap() > 0);
        assert_eq!(
            user_of_process(process.as_raw_handle()),
            user_of(std::process::id())
        );
        // A socket that was opened before its process began was opened by
        // another, which had the same number: it is not let in.
        let keeper = Keeper::new(Program(child.id(), 1));
        let mut kept = keeper.keep(program(5));
        assert!(told(&mut kept).await.lost());
        let keeper = Keeper::new(Program(child.id(), u64::MAX));
        let mut kept = keeper.keep(program(5));
        let Answer::Ours(ours) = told(&mut kept).await else {
            panic!("a program of this user is not let in");
        };
        assert!(quiet(&mut kept, 200).await);
        // Nobody asks: Windows tells it by itself.
        child.kill().unwrap();
        assert!(told(&mut kept).await.lost());
        assert!(ours.ended.load(SeqCst));
        // And what was good is good no more, for one that has not looked yet.
        assert!(Answer::Ours(ours).good().is_none());
        child.wait().unwrap();
    }

    #[tokio::test]
    async fn a_socket_that_was_opened_before_this_program_began_is_not_its_own() {
        // Windows lists it under the number that this program has now: another
        // opened it, which had that number before, and somebody inherited it.
        let keeper = Keeper::new(Program(std::process::id(), 1));
        let mut kept = keeper.keep(program(5));
        assert!(told(&mut kept).await.lost());
        let keeper = Keeper::new(Program(std::process::id(), u64::MAX));
        let mut kept = keeper.keep(program(5));
        assert!(told(&mut kept).await.good().is_some());
    }

    #[tokio::test]
    async fn one_thread_looks_once_for_all_flows_and_is_gone_with_them() {
        let keeper = Keeper::new(MadeUp::with_ports(1..=16));
        let looks = || keeper.0.sight.looks.load(SeqCst);
        let mut flows: Vec<Kept> = (1..=16).map(|port| keeper.keep(program(port))).collect();
        for kept in &mut flows {
            assert!(told(kept).await.good().is_some());
        }
        // Not once for each: all that had come by then were answered together,
        // each time by a look before and one after their processes were held.
        assert!(looks() <= 6, "{}", looks());
        tokio::time::sleep(Duration::from_millis(50)).await;
        let before = looks();
        for kept in &flows {
            kept.look();
        }
        for kept in &mut flows {
            assert!(told(kept).await.good().is_some());
        }
        // One look for all, or two if it began before all had asked.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let asked = looks() - before;
        assert!((1..=2).contains(&asked), "{asked}");
        // Nothing is carried and nothing waits: Windows is not asked.
        let before = looks() - 1;
        tokio::time::sleep(EVERY + Duration::from_millis(200)).await;
        assert_eq!(looks() - before, 1);
        // While something is carried it is asked again in time, by itself. What the
        // second of the looks above had to say is not taken for that.
        flows[3].answers.borrow_and_update();
        flows[0].carried();
        assert!(told(&mut flows[3]).await.good().is_some());
        let since = std::time::Instant::now();
        while since.elapsed() < 3 * EVERY {
            flows[0].carried();
            assert!(flows[3].answers.borrow().good().is_some());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!((3..=5).contains(&(looks() - before - 1)), "{}", looks());
        // With the last flow the thread goes, and what was held was taken down by
        // it, not by the one that let go of the flow.
        drop(flows);
        let since = std::time::Instant::now();
        while keeper.0.state().threads > 0 {
            assert!(since.elapsed() < Duration::from_secs(2));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let taken_down = keeper.0.sight.taken_down.lock().unwrap().clone();
        assert_eq!(taken_down.len(), 16);
        assert!(!taken_down.contains(&std::thread::current().id()));
        // And it is there again for the next.
        let mut next = keeper.keep(program(3));
        assert!(told(&mut next).await.good().is_some());
    }

    #[tokio::test]
    async fn a_socket_that_is_another_once_its_process_is_held_is_not_let_in() {
        // Between the look and the opening of the process the socket was closed,
        // and the port is that of another socket, or of another process.
        for then in [(program(1), 7, 2), (program(1), 8, 1)] {
            let keeper = Keeper::new(MadeUp::with_ports(1..=1));
            *keeper.0.sight.then.lock().unwrap() = Some(vec![then]);
            let mut kept = keeper.keep(program(1));
            assert!(told(&mut kept).await.lost());
            // What was held for it is taken down, by the keeper.
            drop(kept);
            let since = std::time::Instant::now();
            while keeper.0.sight.taken_down.lock().unwrap().is_empty() {
                assert!(since.elapsed() < Duration::from_secs(2));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    #[tokio::test]
    async fn a_look_that_hangs_gives_no_answer_and_one_thread_takes_its_place() {
        let keeper = Keeper::new(MadeUp::with_ports(1..=8));
        let sight = &keeper.0.sight;
        let hung = HUNG.as_millis() as u64 + 100;
        sight.hang_at(1);
        let mut first = keeper.keep(program(1));
        assert!(quiet(&mut first, hung).await);
        assert!(first.answers.borrow().good().is_none());
        // The next that comes has another thread begun, which answers for both.
        let mut second = keeper.keep(program(2));
        assert!(told(&mut second).await.good().is_some());
        assert!(first.answers.borrow().good().is_some());
        assert_eq!(keeper.0.state().threads, 2);
        // That one hangs too: there is no third.
        sight.hang_at(1);
        let mut third = keeper.keep(program(3));
        assert!(quiet(&mut third, hung).await);
        let mut fourth = keeper.keep(program(4));
        assert!(quiet(&mut fourth, 300).await);
        assert_eq!(keeper.0.state().threads, 2);
        // What was good has run out meanwhile: all stand still.
        assert!(first.answers.borrow().good().is_none());
        // Both come back. The first is too late to say anything, and ends.
        sight.hung.open();
        assert!(told(&mut fourth).await.good().is_some());
        assert!(third.answers.borrow().good().is_some());
        threads(&keeper, 1).await;
    }

    #[tokio::test]
    async fn a_flow_that_asks_again_has_the_place_of_a_stuck_thread_taken() {
        let keeper = Keeper::new(MadeUp::with_ports(1..=8));
        let sight = &keeper.0.sight;
        let hung = HUNG.as_millis() as u64 + 100;
        let mut first = keeper.keep(program(1));
        assert!(told(&mut first).await.good().is_some());
        // What was held for it cannot be taken down: the thread is stuck there.
        sight.down.shut();
        drop(first);
        let mut second = keeper.keep(program(2));
        assert!(quiet(&mut second, hung).await);
        // No new flow is needed: the one that waits asks again, and with that
        // another thread begins.
        second.look();
        assert!(told(&mut second).await.good().is_some());
        assert_eq!(keeper.0.state().threads, 2);
        // That one hangs with Windows, with a process held: there is no third.
        sight.hang_at(2);
        let mut third = keeper.keep(program(3));
        assert!(quiet(&mut third, hung).await);
        third.look();
        assert!(quiet(&mut third, 300).await);
        assert_eq!(keeper.0.state().threads, 2);
        // The first gets through and ends. Now one may take the place of the
        // second.
        sight.down.open();
        threads(&keeper, 1).await;
        third.look();
        assert!(told(&mut third).await.good().is_some());
        assert_eq!(keeper.0.state().threads, 2);
        // The second comes back from Windows, too late, and what it holds cannot
        // be taken down: it is still there, and counted.
        sight.down.shut();
        sight.hung.open();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(keeper.0.state().threads, 2);
        sight.down.open();
        threads(&keeper, 1).await;
    }

    #[tokio::test]
    async fn what_holds_nothing_is_let_go_at_once_and_what_does_keeps_its_place() {
        struct Place(Arc<Mutex<Vec<std::thread::ThreadId>>>);
        impl Drop for Place {
            fn drop(&mut self) {
                self.0.lock().unwrap().push(std::thread::current().id());
            }
        }
        let freed = Arc::<Mutex<Vec<std::thread::ThreadId>>>::default();
        let place = || Box::new(Place(freed.clone()));
        let free = || freed.lock().unwrap().clone();
        let here = std::thread::current().id();
        let keeper = Keeper::new(MadeUp::with_ports(1..=1));
        let sight = &keeper.0.sight;
        // The thread does not come back. Flows that come and go meanwhile leave
        // nothing behind for it.
        sight.hang_at(1);
        for _ in 0..100 {
            let kept = keeper.keep(program(1));
            kept.give(place());
            drop(kept);
        }
        assert!(keeper.0.state().gone.is_empty() && keeper.0.state().flows.is_empty());
        assert_eq!(free(), vec![here; 100]);
        sight.hung.open();
        // One that something is held for has its place until that is taken down,
        // by the thread of the keeper.
        let mut kept = keeper.keep(program(1));
        assert!(told(&mut kept).await.good().is_some());
        kept.give(place());
        sight.down.shut();
        drop(kept);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(free().len(), 100);
        sight.down.open();
        let since = std::time::Instant::now();
        while free().len() == 100 {
            assert!(since.elapsed() < Duration::from_secs(3));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_ne!(free()[100], here);
        // What was held for it, and what the thread that hung may have held for
        // a flow that left meanwhile: taken down by a thread of the keeper.
        let taken_down = sight.taken_down.lock().unwrap().clone();
        assert!(!taken_down.is_empty() && !taken_down.contains(&here));
        // Sockets of this program itself: nothing is held, and nothing waits.
        sight.holds_nothing.store(true, SeqCst);
        let mut kept = keeper.keep(program(1));
        assert!(told(&mut kept).await.good().is_some());
        kept.give(place());
        drop(kept);
        assert_eq!(free().len(), 102);
        assert_eq!(free()[101], here);
    }

    #[tokio::test]
    async fn the_end_of_a_process_counts_only_for_the_answer_it_was_held_for() {
        let keeper = Keeper::new(MadeUp::with_ports(1..=1));
        let sight = &keeper.0.sight;
        // The first thread holds a process, and then hangs with Windows.
        sight.hang_at(2);
        let mut kept = keeper.keep(program(1));
        assert!(quiet(&mut kept, HUNG.as_millis() as u64 + 100).await);
        // Another takes its place, and holds a process for the answer it gives.
        kept.look();
        let Answer::Ours(ours) = told(&mut kept).await else {
            panic!("no answer of the second thread");
        };
        let ended = sight.ended.lock().unwrap().clone();
        assert_eq!(ended.len(), 2);
        // The process that the first held ends: that is nobody's answer.
        ended[0]();
        assert!(quiet(&mut kept, 100).await);
        assert!(!kept.answers.borrow().lost());
        kept.look();
        assert!(told(&mut kept).await.good().is_some());
        // The one of the answer ends.
        ended[1]();
        assert!(told(&mut kept).await.lost());
        assert!(ours.ended.load(SeqCst));
        sight.hung.open();
    }

    #[tokio::test]
    async fn the_end_of_a_process_that_was_not_told_is_seen_with_the_next_look() {
        let keeper = Keeper::new(MadeUp::with_ports(1..=1));
        let mut kept = keeper.keep(program(1));
        assert!(told(&mut kept).await.good().is_some());
        keeper.0.sight.over.store(true, SeqCst);
        kept.look();
        assert!(told(&mut kept).await.lost());
    }

    #[tokio::test]
    async fn the_next_look_is_counted_from_the_beginning_of_the_last() {
        let keeper = Keeper::new(MadeUp::with_ports(1..=1));
        let sight = &keeper.0.sight;
        let mut kept = keeper.keep(program(1));
        assert!(told(&mut kept).await.good().is_some());
        // Windows is slow.
        *sight.slow.lock().unwrap() = Duration::from_millis(250);
        let since = std::time::Instant::now();
        while since.elapsed() < Duration::from_millis(3000) {
            kept.carried();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let began = sight.began.lock().unwrap().clone();
        // Without the two looks of the first answer.
        let mut apart: Vec<Duration> = began[2..].windows(2).map(|two| two[1] - two[0]).collect();
        assert!(apart.len() >= 4, "{apart:?}");
        apart.sort_unstable();
        let middle = apart[apart.len() / 2];
        let near = Duration::from_millis(100);
        assert!(middle + near > EVERY && middle < EVERY + near, "{apart:?}");
    }

    #[tokio::test]
    async fn a_flood_of_new_ports_does_not_delay_the_answers_of_a_flow_that_runs() {
        let keeper = Keeper::new(MadeUp::with_ports(1..=1));
        let mut flow = keeper.keep(program(1));
        assert!(told(&mut flow).await.good().is_some());
        let since = std::time::Instant::now();
        let mut oldest = Duration::ZERO;
        while since.elapsed() < Duration::from_millis(1500) {
            flow.carried();
            // Programs that nobody knows, each from a port of its own.
            for port in 100..150 {
                drop(keeper.keep(program(port)));
            }
            let Answer::Ours(ours) = flow.answers.borrow().clone() else {
                panic!("the flow that runs is lost");
            };
            oldest = oldest.max(ours.taken.age());
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(oldest < GOOD, "{oldest:?}");
        // And the flood had Windows asked no more often than a look in `APART`.
        let most = 1500 / APART.as_millis() as usize * 2 + 4;
        assert!(keeper.0.sight.looks.load(SeqCst) <= most);
    }

    #[test]
    fn a_pc_that_slept_counts_what_was_said_before_as_old() {
        let stamp = Stamp::now();
        assert!(stamp.age() < Duration::from_millis(100));
        // The clock that only goes on has not counted the sleep; the one of the
        // day has.
        AHEAD.set(Duration::from_secs(600));
        assert!(stamp.age() >= Duration::from_secs(600));
        // Set back, it says nothing: the other one counts.
        AHEAD.set(Duration::ZERO);
        let later = Stamp {
            at: stamp.at,
            day: stamp.day + Duration::from_secs(600),
        };
        assert!(later.age() < Duration::from_millis(100));
        // What Windows counts, as the time of the day.
        let day = day_of(116_444_736_000_000_000 + 15_000_000);
        assert_eq!(day, SystemTime::UNIX_EPOCH + Duration::from_millis(1500));
        assert!(day_of(u64::MAX) > SystemTime::now());
        assert_eq!(day_of(0), SystemTime::UNIX_EPOCH);
    }

    /// What the processors have done for this program, in cycles.
    fn cycles() -> u64 {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryProcessCycleTime(process: *mut c_void, cycles: *mut u64) -> i32;
        }
        let mut cycles = 0u64;
        // SAFETY: the handle of this process needs no closing, and `cycles`
        // outlives the call.
        assert_ne!(
            unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut cycles) },
            0
        );
        cycles
    }

    /// What one look of the keeper costs with 1, 16 and 100 flows: how much of a
    /// processor, which `EVERY` is set by, and how long by the clock until the
    /// answer is there. Prints every time in microseconds, for the record of the
    /// measurement.
    #[tokio::test]
    #[ignore = "measures, and says nothing of right or wrong"]
    async fn how_much_a_look_costs_for_many_flows() {
        const LOOKS: u32 = 2000;
        // How many cycles a microsecond of work is: this thread works for a while.
        let (since, before) = (std::time::Instant::now(), cycles());
        while since.elapsed() < Duration::from_millis(300) {
            std::hint::spin_loop();
        }
        let a_microsecond = (cycles() - before) as f64 / since.elapsed().as_micros() as f64;
        // As between two looks: the thread that asks has gone to rest.
        let rest = Duration::from_millis(12);
        // The same without asking, to take away what the waiting alone costs.
        let before = cycles();
        for _ in 0..LOOKS {
            tokio::time::sleep(rest).await;
        }
        let waiting = cycles() - before;
        println!("cycles: {a_microsecond:.0} a microsecond, {waiting} for {LOOKS} waits");
        for flows in [1, 16, 100] {
            let keeper = Keeper::new(Windows);
            let sockets: Vec<_> = (0..flows)
                .map(|_| std::net::UdpSocket::bind("127.0.0.1:0").unwrap())
                .collect();
            let mut kept: Vec<Kept> = sockets
                .iter()
                .map(|socket| keeper.keep(socket.local_addr().unwrap()))
                .collect();
            for kept in &mut kept {
                while kept.answers.borrow().good().is_none() {
                    told(kept).await;
                }
            }
            let rows = opened(AF_INET).unwrap().len();
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut took = Vec::new();
            let before = cycles();
            for _ in 0..LOOKS {
                let since = std::time::Instant::now();
                kept[0].answers.borrow_and_update();
                kept[0].look();
                assert!(told(&mut kept[0]).await.good().is_some());
                took.push(since.elapsed().as_nanos() / 100);
                tokio::time::sleep(rest).await;
            }
            let asking = cycles() - before;
            let each = asking.saturating_sub(waiting) as f64 / f64::from(LOOKS) / a_microsecond;
            println!(
                "{flows} flows, {rows} UDP sockets of the old family on this PC: \
                 {asking} cycles for {LOOKS} waits with a look each"
            );
            println!("{flows} flows: a look, of a processor, us: {each:.1}");
            let tenths = |took: &u128| format!("{:.1}", *took as f64 / 10.0);
            let all: Vec<String> = took.iter().map(tenths).collect();
            println!("{flows} flows: a look, by the clock, us: {}", all.join(" "));
            took.sort_unstable();
            let at = |part: usize| tenths(&took[(took.len() * part / 100).min(took.len() - 1)]);
            let mean = took.iter().sum::<u128>() as f64 / took.len() as f64 / 10.0;
            println!(
                "{flows} flows: a look, by the clock, us: mean {mean:.1}, median {}, P95 {}, \
                 P99 {}, highest {}",
                at(50),
                at(95),
                at(99),
                at(100)
            );
        }
    }

    #[test]
    fn windows_tells_whose_a_port_is_that_something_came_from() {
        // As a game written in Java comes: one socket for both families.
        let both = |kind| {
            let socket = socket2::Socket::new(socket2::Domain::IPV6, kind, None).unwrap();
            socket.set_only_v6(false).unwrap();
            socket
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let to = listener.local_addr().unwrap();
        let plain = std::net::TcpStream::connect(to).unwrap();
        let (kept, from) = listener.accept().unwrap();
        assert!(is_ours(from, to, Proto::Tcp));
        // Not to another port.
        assert!(!is_ours(from, SocketAddr::new(to.ip(), 1), Proto::Tcp));
        // To such a socket the old addresses are written as new ones.
        let mapped = |at: SocketAddr| match at.ip() {
            IpAddr::V4(ip) => SocketAddr::from((ip.to_ipv6_mapped(), at.port())).into(),
            IpAddr::V6(_) => socket2::SockAddr::from(at),
        };
        let game = both(socket2::Type::STREAM);
        game.connect(&mapped(to)).unwrap();
        let (_kept, from) = listener.accept().unwrap();
        assert!(is_ours(from, to, Proto::Tcp), "{from}");
        // One side has said all: the connection is still there.
        let gone = plain.local_addr().unwrap();
        drop(plain);
        assert!(is_ours(gone, to, Proto::Tcp));
        // It is over, and nobody has the port any more.
        drop((kept, listener));
        assert!(!is_ours(gone, to, Proto::Tcp));

        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = socket.local_addr().unwrap();
        let voice = both(socket2::Type::DGRAM);
        voice.bind(&at_any()).unwrap();
        voice.send_to(b"x", &mapped(to)).unwrap();
        let (_, from) = socket.recv_from(&mut [0; 1]).unwrap();
        assert!(is_ours(from, to, Proto::Udp), "{from}");
        assert!(is_ours(to, from, Proto::Udp));
        // The socket for both families is told by the old one, with when it was opened.
        let java = senders(from, opened(family(from)).as_deref()).unwrap();
        assert_eq!(java.len(), 1);
        assert!(java[0].1 > 0);
        // A socket of the new family alone with the same number changes nothing.
        let other = both(socket2::Type::DGRAM);
        other.set_only_v6(true).unwrap();
        let same = SocketAddr::from((Ipv6Addr::LOCALHOST, to.port()));
        if other.bind(&same.into()).is_ok() {
            assert!(is_ours(to, from, Proto::Udp));
            assert!(is_ours(same, from, Proto::Udp));
        }
        assert_eq!(user_of(std::process::id()).unwrap().len() % 4, 0);
        // The process that is none.
        assert_eq!(user_of(0), None);
    }

    /// What it costs to ask Windows whose a UDP socket is: the first time, with the
    /// process and its user, and each time after, by the table alone. Prints every
    /// time in microseconds, for the record of the measurement.
    #[test]
    #[ignore = "measures, and says nothing of right or wrong"]
    fn how_long_windows_takes_to_tell_whose_a_udp_socket_is() {
        let voice = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let from = voice.local_addr().unwrap();
        let let_in = senders(from, opened(AF_INET).as_deref()).unwrap();
        let rows = opened(AF_INET).unwrap().len();
        println!("UDP sockets of the old family on this PC: {rows}");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let to = listener.local_addr().unwrap();
        let _game = std::net::TcpStream::connect(to).unwrap();
        let (_kept, came) = listener.accept().unwrap();
        let first = || assert!(sent_by_user(from));
        let again = || {
            assert_eq!(
                senders(from, opened(AF_INET).as_deref()),
                Some(let_in.clone())
            )
        };
        let tcp = || assert!(is_ours(came, to, Proto::Tcp));
        let looks: [(&str, &dyn Fn()); 3] = [("first", &first), ("again", &again), ("tcp", &tcp)];
        for (name, look) in looks {
            let mut took = Vec::new();
            for _ in 0..2000 {
                let since = std::time::Instant::now();
                look();
                took.push(since.elapsed().as_nanos() / 100);
            }
            let tenths: Vec<String> = took
                .iter()
                .map(|it| format!("{:.1}", *it as f64 / 10.0))
                .collect();
            println!("{name} us: {}", tenths.join(" "));
            took.sort_unstable();
            let at =
                |part: usize| took[(took.len() * part / 100).min(took.len() - 1)] as f64 / 10.0;
            let mean = took.iter().sum::<u128>() as f64 / took.len() as f64 / 10.0;
            println!(
                "{name} us: mean {mean:.1}, median {}, P95 {}, P99 {}, highest {}",
                at(50),
                at(95),
                at(99),
                at(100)
            );
        }
    }

    fn at_any() -> socket2::SockAddr {
        SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)).into()
    }

    #[test]
    fn windows_tells_of_both_families() {
        for at in ["127.0.0.1:0", "[::1]:0"] {
            let socket = std::net::UdpSocket::bind(at).unwrap();
            let bound = [socket.local_addr().unwrap()];
            assert_eq!(has_any(&bound), Ok(true), "{at}");
            drop(socket);
            assert_eq!(has_any(&bound), Ok(false), "{at}");
        }
    }
}
