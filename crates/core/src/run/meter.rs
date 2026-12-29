//! What there is to see of a server beside its console: what it uses, who is there
//! and how large its folder is.
//!
//! Each server that runs or is looked at has a thread of its own for that, so that
//! one that does not answer, or whose drive hangs, holds up no other. It ends when
//! there is no more need for it, or with the supervisor.
//!
//! The thread keeps two times. What a process uses is read at the pace the user
//! chose if they look at that server, and else at one of its own. All else, which
//! bothers the server or the drives, is looked at every so often whatever the pace.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use tokio::runtime::Runtime;
use tokio::sync::watch;

use super::counter::count;
use super::log::LogEvent;
use super::preflight::AtStart;
use super::process::{Process, awake, processors};
use super::record::Record;
use super::slot::{Shared, Slot};
use crate::metrics::{FolderSize, History, MarkKind, NetRead, Overview, Space, Usage, cpu_share};
use crate::net_agent::{Counted, NetAgent, NetState, NoNet, net_since};
use crate::ping::{self, Players};

/// How many names are kept, whatever the log says.
const MAX_NAMES: usize = 1000;
/// How long the end of the app waits for the last lines of the records.
const LAST_LINES: Duration = Duration::from_secs(1);

pub(super) struct Meter {
    /// Held for a moment only: the server's output is read by someone who needs it.
    state: Mutex<State>,
    /// Woken when there is a reason to look at once.
    woken: Condvar,
    overview: watch::Sender<Overview>,
}

#[derive(Default)]
struct State {
    history: History,
    /// What is written of the readings into the folder of the server.
    record: Record,
    /// How often it is read now.
    pace: Duration,
    usage: Option<Usage>,
    /// The PC's time awake, as `awake` counts it, when `usage` was read.
    awake_at_read: Option<u64>,
    space: Space,
    run: Option<Run>,
    /// When someone was on it last, unless someone is.
    left: Option<SystemTime>,
    /// How many processes it has had.
    runs: u64,
    /// Whether it has its thread.
    watched: bool,
    /// Whether someone has asked for the thread since it last made sure that it is
    /// needed.
    needed: bool,
    /// Whether someone has wanted to see it.
    asked: bool,
    /// Whether it is to be looked at at once.
    wake: bool,
    /// When its folder was last to be counted, or else when it first ran.
    counted: Option<Instant>,
}

/// The process it has.
struct Run {
    /// Which of the server's processes this is, counted from one.
    number: u64,
    process: Arc<Process>,
    dir: PathBuf,
    settings: AtStart,
    attendance: Attendance,
    /// What hears of its network, or why nothing does.
    net: Result<NetAgent, NoNet>,
}

/// Who is on a server, out of its log and its answers.
struct Attendance {
    /// In the order they came.
    names: Vec<String>,
    /// The last answer, if the server gave one when it was last asked, with those
    /// who came and went since.
    answer: Option<Players>,
    max: u32,
}

impl Attendance {
    fn new(max: u32) -> Attendance {
        Attendance {
            names: Vec::new(),
            answer: None,
            max,
        }
    }

    fn heard(&mut self, event: &LogEvent) {
        match event {
            LogEvent::Ready => {}
            LogEvent::Joined(name) => {
                if self.names.contains(name) || self.names.len() == MAX_NAMES {
                    return;
                }
                self.names.push(name.clone());
                // The answer may have counted them already without naming them. That
                // is wrong until the next one, and rarer than a number that does not
                // fit the names after every join.
                if let Some(answer) = &mut self.answer
                    && !answer.names.contains(name)
                {
                    answer.online = answer.online.saturating_add(1);
                }
            }
            LogEvent::Left(name) => {
                let Some(at) = self.names.iter().position(|known| known == name) else {
                    return;
                };
                self.names.remove(at);
                if let Some(answer) = &mut self.answer {
                    answer.online = answer.online.saturating_sub(1);
                    answer.names.retain(|known| known != name);
                }
            }
        }
    }

    fn is_anyone(&self) -> bool {
        let answer = self.answer.as_ref();
        !self.names.is_empty() || answer.is_some_and(|answer| answer.online > 0)
    }

    fn players(&self) -> Players {
        let answer = self.answer.as_ref();
        // Also those of a server that hides them: it does so from others, and who
        // sees this owns the server and reads the names in its console.
        let names = match answer {
            Some(answer) if self.names.is_empty() => &answer.names,
            _ => &self.names,
        };
        Players {
            online: answer.map_or(self.names.len() as u32, |answer| answer.online),
            max: answer.map_or(self.max, |answer| answer.max),
            names: names.clone(),
        }
    }
}

impl Meter {
    pub(super) fn new() -> Meter {
        Meter {
            state: Mutex::default(),
            woken: Condvar::new(),
            overview: watch::Sender::new(Overview::default()),
        }
    }

    /// A process of the server has been started in `dir`. Gives the number of this
    /// run.
    ///
    /// The history begins anew with each run: nothing of the last is kept, neither a
    /// value nor a mark. Until then the curve of the last goes on to the left.
    pub(super) fn begin(
        &self,
        process: &Arc<Process>,
        dir: &Path,
        settings: AtStart,
        net: Result<NetAgent, NoNet>,
    ) -> u64 {
        let mut state = self.lock();
        state.history = History::since(Instant::now());
        state.usage = None;
        state.record.start(dir);
        state.counted.get_or_insert_with(Instant::now);
        state.runs += 1;
        let number = state.runs;
        state.run = Some(Run {
            number,
            process: process.clone(),
            dir: dir.to_path_buf(),
            attendance: Attendance::new(settings.max_players),
            settings,
            net,
        });
        self.publish(&state);
        self.wake(state);
        number
    }

    /// The process has ended.
    pub(super) fn end(&self, process: &Arc<Process>, crashed: bool) {
        let mut state = self.lock();
        if state.run_of(process).is_none() {
            return;
        }
        state.note_who_left(|run| run.attendance = Attendance::new(0));
        let run = state.run.take();
        state.record.end();
        state.usage = None;
        if crashed {
            state.history.mark(Instant::now(), MarkKind::Crashed);
        }
        self.publish(&state);
        self.wake(state);
        drop(run);
    }

    /// A backup was made, also of a server that does not run.
    pub(super) fn backed_up(&self, manual: bool) {
        let mut state = self.lock();
        state
            .history
            .mark(Instant::now(), MarkKind::Backup { manual });
        self.publish(&state);
    }

    /// What was last heard of the network of the process.
    fn counted_net(&self, process: &Arc<Process>) -> Option<Counted> {
        let mut state = self.lock();
        state.run_of(process)?.net.as_ref().ok()?.last()
    }

    /// No one is to hear of the network any more, and nothing looks. The process goes
    /// on. Gives what `Record::close` gives.
    fn close(&self) -> Option<Receiver<()>> {
        let mut state = self.lock();
        let written = state.record.close();
        let run = state.run.as_mut();
        let net = run.map(|run| std::mem::replace(&mut run.net, Err(NoNet::Failed)));
        self.wake(state);
        drop(net);
        written
    }

    /// The process printed this.
    pub(super) fn heard(&self, process: &Arc<Process>, event: LogEvent) {
        let mut state = self.lock();
        if state.run_of(process).is_none() {
            return;
        }
        state.note_who_left(|run| run.attendance.heard(&event));
        if let LogEvent::Joined(name) = event {
            state.history.mark(Instant::now(), MarkKind::Joined(name));
        }
        self.publish(&state);
    }

    /// The process was asked who is there. `None` if it gave no answer.
    fn answered(&self, process: &Arc<Process>, answer: Option<Players>) {
        let mut state = self.lock();
        if state.run_of(process).is_some() {
            state.note_who_left(|run| run.attendance.answer = answer);
            self.publish(&state);
        }
    }

    /// The process was found to have used this over the time `over`, and the PC to
    /// have so much memory left.
    fn used(
        &self,
        process: &Arc<Process>,
        usage: Usage,
        over: Duration,
        net: NetRead,
        memory_mb: Option<u32>,
    ) {
        let mut state = self.lock();
        if let Some(run) = state.run_of(process) {
            let players = run.attendance.players().online;
            state.record.read(usage, over, net, players);
            state.history.push(Instant::now(), usage, over, net);
            state.usage = state.history.readings().last().map(|last| last.usage);
            state.awake_at_read = awake();
            let free = &mut state.space.pc_memory_free_mb;
            *free = memory_mb.unwrap_or(*free);
            self.publish(&state);
        }
    }

    /// It is read this often from now on.
    fn is_read_every(&self, pace: Duration) {
        self.lock().pace = pace;
    }

    /// Whether the curve of a server that is off still has something to show, which
    /// goes on to the left.
    fn flows(&self) -> bool {
        let overview = self.overview.borrow();
        overview.lately().next().is_some() || !overview.marks.is_empty()
    }

    /// Tells how it is by now.
    fn go_on(&self) {
        self.publish(&self.lock());
    }

    /// Whether someone is told how it is.
    fn is_seen(&self) -> bool {
        self.overview.receiver_count() > 0
    }

    /// Has the thread see at once whether there is something to do now.
    pub(super) fn wake_up(&self) {
        self.wake(self.lock());
    }

    /// Takes the room there is. What cannot be told stays as it was.
    fn has_room(&self, memory_mb: Option<u32>, drive: Option<u64>) {
        let mut state = self.lock();
        let space = &mut state.space;
        space.pc_memory_free_mb = memory_mb.unwrap_or(space.pc_memory_free_mb);
        space.drive_free = drive.or(space.drive_free);
        // Also when neither has changed: time goes on.
        self.publish(&state);
    }

    /// Its folder is to be counted from now on.
    pub(super) fn count_begins(&self) {
        self.lock().counted = Some(Instant::now());
    }

    pub(super) fn counted(&self, folder: FolderSize) {
        let mut state = self.lock();
        state.space.folder = folder;
        self.publish(&state);
    }

    /// Those the log of the server has said to be there.
    pub(super) fn heard_there(&self) -> Vec<String> {
        let state = self.lock();
        let run = state.run.as_ref();
        run.map(|run| run.attendance.names.clone())
            .unwrap_or_default()
    }

    /// When someone was last on the server, which is now if someone is.
    pub(super) fn seen_online(&self) -> Option<SystemTime> {
        let state = self.lock();
        let is_anyone = state
            .run
            .as_ref()
            .is_some_and(|run| run.attendance.is_anyone());
        if is_anyone {
            Some(SystemTime::now())
        } else {
            state.left
        }
    }

    /// Whether the process said who is there when it was last asked. The log alone
    /// does not tell: a plugin can keep it from naming who comes.
    pub(super) fn tells_who_is_there(&self) -> bool {
        let state = self.lock();
        let run = state.run.as_ref();
        run.is_some_and(|run| run.attendance.answer.is_some())
    }

    /// The `level-name` the process was started with.
    pub(super) fn world(&self) -> Option<String> {
        let state = self.lock();
        state.run.as_ref().map(|run| run.settings.world.clone())
    }

    /// The port and the address the process was told to listen at.
    pub(super) fn listening(&self) -> Option<(u16, Option<IpAddr>)> {
        let state = self.lock();
        let settings = &state.run.as_ref()?.settings;
        Some((settings.port, settings.address.map(|address| address.ip())))
    }

    /// Whether the process answers a ping once it is ready, as far as is known.
    pub(super) fn answers(&self) -> bool {
        let state = self.lock();
        state.run.as_ref().is_none_or(|run| run.settings.answers)
    }

    /// The folder of the process and the `level-name` it was started with.
    pub(super) fn place(&self) -> Option<(PathBuf, String)> {
        let state = self.lock();
        let run = state.run.as_ref()?;
        Some((run.dir.clone(), run.settings.world.clone()))
    }

    /// The process there is, where it is and where it listens.
    fn target(&self) -> Option<(Arc<Process>, PathBuf, Option<SocketAddr>)> {
        let state = self.lock();
        let run = state.run.as_ref()?;
        Some((run.process.clone(), run.dir.clone(), run.settings.address))
    }

    /// The thread is about to look whether it is still needed.
    fn asks_need(&self) {
        self.lock().needed = false;
    }

    /// Whether the thread is to end, after which the server has none. `is_listed`
    /// was found out after `asks_need`: who asked for the thread since then may
    /// know better, and has not started another.
    fn lets_go(&self, is_listed: bool) -> bool {
        let mut state = self.lock();
        let is_seen = is_listed && self.is_seen();
        if state.run.is_some() || state.needed || is_seen {
            return false;
        }
        state.watched = false;
        true
    }

    /// Whether the folder of a running server is to be counted again.
    fn is_count_due(&self, interval: Duration) -> bool {
        let state = self.lock();
        let over = |counted: Instant| counted.elapsed() >= interval;
        state.run.is_some() && state.counted.is_none_or(over)
    }

    /// Waits until `next`, or until there is a reason to look before.
    fn sleep(&self, next: Instant) {
        let mut state = self.lock();
        while !state.wake {
            let left = next.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let woken = self.woken.wait_timeout(state, left);
            state = woken.unwrap_or_else(PoisonError::into_inner).0;
        }
        state.wake = false;
    }

    fn wake(&self, mut state: MutexGuard<'_, State>) {
        state.wake = true;
        drop(state);
        self.woken.notify_all();
    }

    /// Tells the watchers how it is now, if that is new. Under the lock, so that
    /// the last to change something also tells it last.
    fn publish(&self, state: &State) {
        let now = Instant::now();
        let run = state.run.as_ref();
        let history = &state.history;
        // Windows counts it in units of 100 ns.
        let awake = state
            .awake_at_read
            .zip(awake())
            .map(|(then, now)| Duration::from_nanos(now.saturating_sub(then).saturating_mul(100)));
        // Until the next reading comes, that of now is the last there was.
        let is_read = run.is_some()
            && state.usage.is_some()
            && awake.is_some_and(|awake| history.is_up_to_date(now, state.pace, awake));
        let history_now = history
            .last()
            .filter(|_| is_read)
            .unwrap_or_else(|| history.time(now));
        let overview = Overview {
            run: run.map(|run| run.number),
            usage: state.usage,
            space: state.space,
            history: history.readings().clone(),
            marks: history.marks(history_now),
            history_run: state.runs,
            history_now,
            players: run.map_or_else(Players::default, |run| run.attendance.players()),
            net: run.map_or(NetState::Waiting, |run| match &run.net {
                Ok(net) => *net.state().borrow(),
                Err(why) => NetState::Unsupported(*why),
            }),
        };
        self.overview.send_if_modified(|told| {
            let is_new = *told != overview;
            if is_new {
                *told = overview;
            }
            is_new
        });
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Whole whatever a panic interrupts.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    /// Does something after which nobody may be there any more, and notes when that
    /// was.
    fn note_who_left(&mut self, change: impl FnOnce(&mut Run)) {
        let Some(run) = &mut self.run else {
            return;
        };
        let was_anyone = run.attendance.is_anyone();
        change(run);
        if was_anyone && !run.attendance.is_anyone() {
            self.left = Some(SystemTime::now());
        }
    }

    /// What runs, if it is still this process.
    fn run_of(&mut self, process: &Arc<Process>) -> Option<&mut Run> {
        let run = self.run.as_mut();
        run.filter(|run| Arc::ptr_eq(&run.process, process))
    }
}

/// What there is to see of a server from now on.
pub(super) fn overview(slot: &Arc<Slot>) -> watch::Receiver<Overview> {
    let meter = &slot.meter;
    // First of all, since a thread that no one listens to ends.
    let receiver = meter.overview.subscribe();
    if meter.target().is_some() || slot.shared.store.dir(&slot.id).is_some() {
        if !std::mem::replace(&mut meter.lock().asked, true) {
            count(slot);
        }
        // It may be long since anyone told how it is.
        meter.publish(&meter.lock());
        look_after(slot);
        meter.wake_up();
    }
    receiver
}

/// Gives a server its thread, if it has none. Without one it can do all but be
/// looked at.
pub(super) fn look_after(slot: &Arc<Slot>) {
    let mut state = slot.meter.lock();
    state.needed = true;
    if std::mem::replace(&mut state.watched, true) {
        return;
    }
    drop(state);
    let of = slot.clone();
    if !spawn(format!("look at {}", slot.id), move || keep_looking(&of)) {
        slot.meter.lock().watched = false;
    }
}

pub(super) fn spawn(name: String, work: impl FnOnce() + Send + 'static) -> bool {
    let thread = std::thread::Builder::new().name(name).spawn(work);
    if let Err(error) = &thread {
        tracing::warn!(kind = %error.kind(), "cannot start a thread that looks at servers");
    }
    thread.is_ok()
}

fn keep_looking(slot: &Arc<Slot>) {
    let (shared, meter) = (&slot.shared, &slot.meter);
    // The process that was read last, and how it was then.
    let mut last: Option<(Arc<Process>, Look)> = None;
    // Whether the process is being asked who is there.
    let mut asking = Arc::new(AtomicBool::new(false));
    // When a process was read, and when all else was looked at: each has its own
    // time. And the process there was then.
    let (mut read, mut looked) = (None::<Instant>, None::<Instant>);
    let mut known: Option<Arc<Process>> = None;
    let is_due = |at: Option<Instant>, interval| at.is_none_or(|at| at.elapsed() >= interval);
    while !shared.over.load(Ordering::SeqCst) {
        meter.asks_need();
        let target = meter.target();
        // The list is not asked for one that runs: it can be held up by a drive.
        let dir = match &target {
            Some((_, dir, _)) => Some(dir.clone()),
            None => shared.store.dir(&slot.id),
        };
        if meter.lets_go(dir.is_some()) {
            return;
        }
        // One that has ended uses nothing, which is not to be taken for a value.
        let target = target.filter(|(process, ..)| !process.has_ended());
        last = last.filter(|(old, _)| {
            let same = |(process, ..): &(Arc<Process>, _, _)| Arc::ptr_eq(process, old);
            target.as_ref().is_some_and(same)
        });
        let interval = shared.interval_of(&slot.id);
        meter.is_read_every(interval);
        // A new process is read at once, to have something to compare with.
        if let Some((process, ..)) = &target
            && (last.is_none() || is_due(read, interval))
        {
            read = Some(Instant::now());
            if let Some(mut look) = Look::at(process) {
                let counted = meter.counted_net(process);
                match &last {
                    Some((_, before)) => {
                        // Else Windows' clock has not gone on yet.
                        if let Some((usage, over)) = look.since(before) {
                            look.net = before.net;
                            let net = net_since(&mut look.net, counted, Instant::now());
                            let free = (shared.free_memory_mb)();
                            meter.used(process, usage, over, net, free);
                            last = Some((process.clone(), look));
                        }
                    }
                    None => {
                        look.net = counted;
                        last = Some((process.clone(), look));
                    }
                }
            }
        }

        // The curve of one that is off goes on to the left as time does.
        let flows = target.is_none() && shared.is_looked_at(&slot.id) && meter.flows();
        if flows && is_due(read, interval) {
            read = Some(Instant::now());
            meter.go_on();
        }

        let process = target.as_ref().map(|(process, ..)| process);
        let is_other = known.as_ref().map(Arc::as_ptr) != process.map(Arc::as_ptr);
        if is_other || is_due(looked, shared.look_interval) {
            looked = Some(Instant::now());
            known = process.cloned();
            if meter.is_count_due(shared.count_interval) {
                count(slot);
            }

            // One that hangs holds up only what is shown of the servers on it.
            let drive = dir.and_then(|dir| (shared.free_disk)(&dir));
            meter.has_room((shared.free_memory_mb)(), drive);

            if is_other {
                asking = Arc::default();
            }
            if let Some((process, _, Some(address))) = &target
                && !asking.swap(true, Ordering::SeqCst)
            {
                // One that is slow to answer does not hold up what is read of it.
                let (of, process, address) = (slot.clone(), process.clone(), *address);
                let is_asking = asking.clone();
                let asks = spawn(format!("ask {}", slot.id), move || {
                    ask_who_is_there(&of, &process, address);
                    is_asking.store(false, Ordering::SeqCst);
                });
                if !asks {
                    asking.store(false, Ordering::SeqCst);
                }
            }
        }

        let mut next = looked.unwrap_or_else(Instant::now) + shared.look_interval;
        if (target.is_some() || flows)
            && let Some(read) = read
        {
            next = next.min(read + interval);
        }
        drop(target);
        meter.sleep(next);
    }
}

fn ask_who_is_there(slot: &Slot, process: &Arc<Process>, address: SocketAddr) {
    let listened = slot.starts_at(process, address);
    let answer = ask(&mut None, address);
    // One that has ended since did not give it, or is not there any more.
    if !process.has_ended() {
        let answers = answer.is_some();
        slot.meter.answered(process, answer.flatten());
        // It may have gone unnoticed that it is ready.
        if listened {
            slot.look_if_ready(process, address, answers);
        }
    }
}

/// What a process had used at one moment.
struct Look {
    computed: u64,
    memory: u64,
    at: u64,
    /// Up to which report the network has been told of.
    net: Option<Counted>,
}

impl Look {
    fn at(process: &Process) -> Option<Look> {
        Some(Look {
            computed: process.computed().ok()?,
            memory: process.memory().ok()?,
            at: awake()?,
            net: None,
        })
    }

    /// Without the network, and over how long it is. `None` if no time has passed.
    fn since(&self, before: &Look) -> Option<(Usage, Duration)> {
        let busy = self.computed.saturating_sub(before.computed);
        let elapsed = self.at.saturating_sub(before.at);
        let usage = Usage {
            cpu: cpu_share(busy, elapsed, processors())?,
            memory_mb: u32::try_from(self.memory / (1024 * 1024)).unwrap_or(u32::MAX),
            net: None,
        };
        // Windows counts both in units of 100 ns.
        Some((usage, Duration::from_nanos(elapsed.saturating_mul(100))))
    }
}

/// Asks the server that listens at `address` who is there, in this thread. `None` if
/// it does not answer, and in it if the answer does not say who.
pub(super) fn ask(runtime: &mut Option<Runtime>, address: SocketAddr) -> Option<Option<Players>> {
    if runtime.is_none() {
        let mut builder = tokio::runtime::Builder::new_current_thread();
        *runtime = builder.enable_all().build().ok();
    }
    // Why there is no answer does not matter, and it says nothing of the server.
    let answer = ping::answer(reachable(address));
    runtime.as_ref()?.block_on(answer).ok()
}

/// Where someone on this PC reaches a server that listens at `address`.
pub(super) fn reachable(mut address: SocketAddr) -> SocketAddr {
    if address.ip().is_unspecified() {
        address.set_ip(match address {
            SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        });
    }
    address
}

/// Ends the threads of all these servers and the one that counts, as soon as they
/// come to it. The servers go on.
pub(super) fn close<'a>(shared: &Shared, slots: impl Iterator<Item = &'a Arc<Slot>>) {
    shared.over.store(true, Ordering::SeqCst);
    shared.counter.close();
    let written: Vec<Receiver<()>> = slots.filter_map(|slot| slot.meter.close()).collect();
    // The last lines of the records, unless a drive hangs.
    let until = Instant::now() + LAST_LINES;
    for written in written {
        let _ = written.recv_timeout(until.saturating_duration_since(Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(name: &str) -> LogEvent {
        LogEvent::Joined(name.to_string())
    }

    fn left(name: &str) -> LogEvent {
        LogEvent::Left(name.to_string())
    }

    fn players(online: u32, max: u32, names: &[&str]) -> Players {
        Players {
            online,
            max,
            names: names.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn players_merge() {
        let mut attendance = Attendance::new(9);
        for name in ["a", "b", "c"] {
            attendance.heard(&joined(name));
        }
        assert_eq!(attendance.players(), players(3, 9, &["a", "b", "c"]));
        attendance.answer = Some(players(4, 20, &["z"]));
        assert_eq!(attendance.players(), players(4, 20, &["a", "b", "c"]));
        attendance.answer = None;
        assert_eq!(attendance.players(), players(3, 9, &["a", "b", "c"]));
    }

    #[test]
    fn names_of_the_answer_stand_in_for_the_log() {
        let mut attendance = Attendance::new(9);
        attendance.answer = Some(players(2, 20, &["y", "z"]));
        assert_eq!(attendance.players(), players(2, 20, &["y", "z"]));
        // A server that hides them.
        attendance.answer = Some(players(2, 20, &[]));
        assert_eq!(attendance.players(), players(2, 20, &[]));
    }

    #[test]
    fn the_number_follows_the_log_until_the_next_answer() {
        let mut attendance = Attendance::new(9);
        attendance.answer = Some(players(1, 20, &["a"]));
        // The answer came before the line that says so.
        attendance.heard(&joined("a"));
        assert_eq!(attendance.players(), players(1, 20, &["a"]));
        attendance.heard(&joined("b"));
        attendance.heard(&joined("b"));
        assert_eq!(attendance.players(), players(2, 20, &["a", "b"]));
        attendance.heard(&left("x"));
        attendance.heard(&left("b"));
        attendance.heard(&left("a"));
        assert_eq!(attendance.players(), players(0, 20, &[]));
    }

    #[test]
    fn a_log_that_never_ends_keeps_no_more_names() {
        let mut attendance = Attendance::new(9);
        for n in 0..MAX_NAMES + 5 {
            attendance.heard(&joined(&n.to_string()));
        }
        assert_eq!(attendance.names.len(), MAX_NAMES);
    }

    #[test]
    fn an_address_for_all_of_the_pc_is_asked_on_this_one() {
        for (address, asked) in [
            ("0.0.0.0:1", "127.0.0.1:1"),
            ("[::]:1", "[::1]:1"),
            ("192.168.0.2:1", "192.168.0.2:1"),
        ] {
            assert_eq!(reachable(address.parse().unwrap()).to_string(), asked);
        }
    }

    #[test]
    fn a_process_that_computes_shows_it() {
        let process = Process::open(std::process::id(), false).unwrap().unwrap();
        let start = Instant::now();
        let before = Look::at(&process).unwrap();
        assert_eq!(before.since(&before), None);
        // Windows counts in steps, so once around may not be enough.
        let (usage, over) = loop {
            let usage = Look::at(&process).unwrap().since(&before);
            if let Some(usage) = usage.filter(|(usage, _)| usage.cpu > 0.0) {
                break usage;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
        };
        assert!(usage.cpu <= 100.0 && usage.memory_mb > 0, "{usage:?}");
        // As long as it took, in steps of Windows' clock.
        assert!(
            over <= start.elapsed() + Duration::from_millis(20),
            "{over:?}"
        );
    }

    fn settings() -> AtStart {
        AtStart {
            world: "world".into(),
            port: 25565,
            address: None,
            max_players: 20,
            answers: true,
        }
    }

    fn own_process() -> Arc<Process> {
        Arc::new(Process::open(std::process::id(), false).unwrap().unwrap())
    }

    fn usage(cpu: f32) -> Usage {
        Usage {
            cpu,
            memory_mb: 256,
            net: None,
        }
    }

    fn shown(meter: &Meter) -> Overview {
        meter.overview.borrow().clone()
    }

    fn millis(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// A meter whose process began `ago` milliseconds ago, is read every `pace` and
    /// was read at these times since then. The PC has been awake for `awake_since` ms
    /// of the time since the last reading.
    fn read(ago: u64, pace: u64, readings: &[u64], awake_since: u64) -> (Meter, Arc<Process>) {
        let process = own_process();
        let meter = Meter::new();
        meter.begin(&process, Path::new("."), settings(), Err(NoNet::Failed));
        {
            let mut state = meter.lock();
            let start = Instant::now() - millis(ago);
            state.history = History::since(start);
            state.pace = millis(pace);
            let mut last = 0;
            for &at in readings {
                let over = millis(at - last);
                let read = usage(at as f32);
                let at_then = start + millis(at);
                state.history.push(at_then, read, over, NetRead::Unknown);
                state.usage = Some(read);
                last = at;
            }
            // Windows counts it in units of 100 ns.
            state.awake_at_read = awake().map(|now| now - awake_since * 10_000);
        }
        meter.has_room(Some(1024), None);
        (meter, process)
    }

    #[test]
    fn the_last_reading_is_that_of_now_until_the_next_comes() {
        for (ago, pace, readings) in [
            (1_400, 500, [500, 1_000]),
            // Later than its pace, by a little.
            (2_600, 500, [500, 1_000]),
            (6_000, 5_000, [500, 1_000]),
        ] {
            let (meter, process) = read(ago, pace, &readings, ago - 1_000);
            let now = shown(&meter);
            assert_eq!(now.history_now, millis(1_000), "{ago}");
            assert_eq!(now.history.last().unwrap().usage, usage(1_000.));
            // Without the process that time is empty.
            meter.end(&process, false);
            assert!(shown(&meter).history_now >= millis(ago), "{ago}");
        }
    }

    #[test]
    fn a_reading_that_is_overdue_leaves_its_time_empty() {
        let (meter, _process) = read(9_000, 500, &[500, 1_000], 8_000);
        assert!(shown(&meter).history_now >= millis(9_000));
    }

    #[test]
    fn a_sleep_since_the_last_reading_is_a_gap() {
        // Read a second after the start and awake for a tenth of one since.
        let (meter, _process) = read(4_000, 5_000, &[1_000], 100);
        assert!(shown(&meter).history_now >= millis(4_000));
    }

    #[test]
    fn what_happens_between_two_readings_is_marked_at_the_last_until_the_next() {
        let (meter, process) = read(1_300, 500, &[500, 1_000], 300);
        meter.heard(&process, joined("a"));
        let now = shown(&meter);
        assert_eq!(now.marks[0].at, now.history_now);
        meter.used(&process, usage(1.), millis(300), NetRead::Unknown, None);
        let next = shown(&meter);
        assert!(next.marks[0].at > now.history_now && next.marks[0].at <= next.history_now);
    }

    #[test]
    fn a_run_begins_the_history_anew() {
        let (meter, process) = read(45_000, 1_000, &[1_000, 2_000], 43_000);
        meter.heard(&process, joined("a"));
        meter.end(&process, true);
        meter.backed_up(true);
        // The curve of the last run stays, with what happened then and since.
        let stopped = shown(&meter);
        assert_eq!(stopped.history.len(), 2);
        assert_eq!(stopped.marks.len(), 3);

        meter.begin(&process, Path::new("."), settings(), Err(NoNet::Failed));
        let begun = shown(&meter);
        assert!(begun.history.is_empty());
        assert_eq!(begun.marks, []);
        assert!(begun.history_run > stopped.history_run);
        assert!(begun.history_now < millis(10_000));

        meter.used(&process, usage(90.), millis(1_000), NetRead::Unknown, None);
        let read = shown(&meter);
        assert_eq!(read.history.len(), 1);
        assert_eq!(read.history[0].usage, usage(90.));
    }

    #[test]
    fn a_reading_of_an_earlier_process_comes_too_late() {
        let (first, second) = (own_process(), own_process());
        let meter = Meter::new();
        meter.begin(&first, Path::new("."), settings(), Err(NoNet::Failed));
        meter.begin(&second, Path::new("."), settings(), Err(NoNet::Failed));
        meter.used(&first, usage(90.), millis(1_000), NetRead::Unknown, None);
        let overview = shown(&meter);
        assert!(overview.history.is_empty());
        assert_eq!(overview.usage, None);
    }

    #[test]
    fn the_curve_of_one_that_is_off_flows_until_nothing_is_left() {
        let (meter, process) = read(4_000, 1_000, &[1_000], 3_000);
        meter.end(&process, false);
        assert!(meter.flows());
        let before = shown(&meter).history_now;
        meter.go_on();
        assert!(shown(&meter).history_now > before);
        let (meter, process) = read(700_000, 1_000, &[1_000], 699_000);
        meter.end(&process, false);
        assert!(!meter.flows());
    }
}
