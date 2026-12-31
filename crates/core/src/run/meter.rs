//! What there is to see of a server beside its console: what it uses, who is there
//! and how large its folder is.
//!
//! Each server that runs or is looked at has a thread of its own for that, so that
//! one that does not answer, or whose drive hangs, holds up no other. It ends when
//! there is no more need for it, or with the supervisor. What it asks a server,
//! which can take long, is a task of the one runtime all servers share
//! ([`super::asks::Asks`]); a drive, which may never answer, is asked in a thread of its own.
//!
//! The thread keeps two times. What a process uses is read at the pace the user
//! chose if they look at that server, and else at one of its own. All else, which
//! bothers the server or the drives, is looked at every so often whatever the pace.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::watch;
use tokio::time::Instant as Until;

use super::Step;
use super::counter::count_for_look;
use super::log::LogEvent;
use super::preflight::AtStart;
use super::process::{Process, Whose, awake, processors};
use super::record::{Queue, Record};
use super::slot::{Shared, Slot};
use crate::metrics::{
    FolderSize, History, KEPT, MarkKind, NetRead, Overview, Space, Usage, cpu_share,
};
use crate::net_agent::{Counted, NetAgent, NetState, NoNet, net_since};
use crate::ping::{self, Players};

/// How many names are kept, whatever the log says.
const MAX_NAMES: usize = 1000;
/// How long the end of the app waits for the last lines of the records.
const LAST_LINES: Duration = Duration::from_secs(1);

/// A moment, by the clock that goes on while the PC sleeps and by how long it has been
/// awake, as `awake` counts it.
#[derive(Clone, Copy)]
struct Moment {
    at: Instant,
    awake: Option<u64>,
}

impl Moment {
    fn now() -> Moment {
        Moment {
            at: Instant::now(),
            awake: awake(),
        }
    }
}

type Clock = dyn Fn() -> Moment + Send + Sync;

pub(super) struct Meter {
    clock: Box<Clock>,
    /// Whether the drive is being asked for its room.
    asking_drive: AtomicBool,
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
    /// The longest `pace` there was since the last reading.
    slowest: Duration,
    usage: Option<Usage>,
    /// The PC's time awake, as `awake` counts it, when `usage` was read.
    awake_at_read: Option<u64>,
    /// The latest moment of this run that was told of.
    told: Duration,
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
    /// Whether it is to be looked at at once.
    wake: bool,
    /// When its folder was last to be counted.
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
    /// When it last said who is there.
    answered: Option<Instant>,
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
    /// Whether the log has told of anyone who came.
    joined: bool,
    max: u32,
}

impl Attendance {
    fn new(max: u32) -> Attendance {
        Attendance {
            names: Vec::new(),
            answer: None,
            joined: false,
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
                self.joined = true;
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

    /// How many are there, `None` as long as nothing has told it.
    fn counted(&self) -> Option<u32> {
        let is_told = self.answer.is_some() || self.joined;
        is_told.then(|| self.players().online)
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
        Meter::with_clock(Box::new(Moment::now))
    }

    fn with_clock(clock: Box<Clock>) -> Meter {
        Meter {
            clock,
            asking_drive: AtomicBool::new(false),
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
        state.history = History::since((self.clock)().at);
        state.told = Duration::ZERO;
        state.slowest = state.pace;
        state.usage = None;
        state.record.start(dir);
        state.runs += 1;
        let number = state.runs;
        state.run = Some(Run {
            number,
            process: process.clone(),
            dir: dir.to_path_buf(),
            attendance: Attendance::new(settings.max_players),
            answered: None,
            settings,
            net,
        });
        self.publish(&mut state);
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
            state.history.mark((self.clock)().at, MarkKind::Crashed);
        }
        self.publish(&mut state);
        self.wake(state);
        drop(run);
    }

    /// A backup was made, also of a server that does not run.
    pub(super) fn backed_up(&self, manual: bool) {
        let mut state = self.lock();
        state
            .history
            .mark((self.clock)().at, MarkKind::Backup { manual });
        self.publish(&mut state);
    }

    /// What was last heard of the network of the process.
    fn counted_net(&self, process: &Arc<Process>) -> Option<Counted> {
        let mut state = self.lock();
        state.run_of(process)?.net.as_ref().ok()?.last()
    }

    /// No one is to hear of the network any more, and nothing looks. The process goes
    /// on. Gives what `Record::close` gives.
    fn close(&self) -> Arc<Queue> {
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
            state
                .history
                .mark((self.clock)().at, MarkKind::Joined(name));
        }
        self.publish(&mut state);
    }

    /// The process was asked who is there. `None` if it gave no answer. One that is not
    /// surely its `own` counts for what is shown, and proves nothing.
    fn answered(&self, process: &Arc<Process>, answer: Option<Players>, own: bool) {
        let mut state = self.lock();
        if state.run_of(process).is_some() {
            state.note_who_left(|run| {
                run.answered = (own && answer.is_some()).then(Instant::now);
                run.attendance.answer = answer;
            });
            self.publish(&mut state);
        }
    }

    /// The process was found at `read`, which can be a while ago, to have used this over the time `over`, and the
    /// PC to have so much memory left.
    fn used(
        &self,
        process: &Arc<Process>,
        read: Moment,
        usage: Usage,
        over: Duration,
        net: NetRead,
        memory_mb: Option<u32>,
    ) {
        let mut state = self.lock();
        if let Some(run) = state.run_of(process) {
            let players = run.attendance.counted();
            state.record.read(usage, over, net, players);
            let pace = state.slowest;
            state.slowest = state.pace;
            state.history.push(read.at, usage, over, pace, net);
            state.usage = state.history.readings().last().map(|last| last.usage);
            state.awake_at_read = read.awake;
            let free = &mut state.space.pc_memory_free_mb;
            *free = memory_mb.unwrap_or(*free);
            self.publish(&mut state);
        }
    }

    /// It is read this often from now on.
    fn is_read_every(&self, pace: Duration) {
        let mut state = self.lock();
        if state.pace != pace {
            let slowest = state.slowest;
            state.history.pace_ends((self.clock)().at, slowest);
        }
        state.pace = pace;
        state.slowest = state.slowest.max(pace);
    }

    /// The server is gone from the list, and nothing of it is kept.
    pub(super) fn forget(&self) {
        let mut state = self.lock();
        if state.run.is_none() {
            state.history = History::default();
            state.told = Duration::ZERO;
            state.space = Space::default();
            state.record.queue().forget();
            self.publish(&mut state);
        }
    }

    /// What waits to be written of its record, and the thread that does.
    pub(super) fn record(&self) -> Arc<Queue> {
        self.lock().record.queue()
    }

    /// Whether the curve of a server that is off still has something to show, which
    /// goes on to the left.
    fn flows(&self) -> bool {
        let overview = self.overview.borrow();
        overview.lately(KEPT).next().is_some() || !overview.marks.is_empty()
    }

    /// Tells how it is by now.
    fn go_on(&self) {
        self.publish(&mut self.lock());
    }

    /// Whether someone is told how it is.
    fn is_seen(&self) -> bool {
        self.overview.receiver_count() > 0
    }

    /// Has the thread see at once whether there is something to do now.
    pub(super) fn wake_up(&self) {
        self.wake(self.lock());
    }

    /// Takes how much memory the PC has left, or keeps what it was.
    fn has_memory(&self, memory_mb: Option<u32>) {
        let mut state = self.lock();
        let space = &mut state.space;
        space.pc_memory_free_mb = memory_mb.unwrap_or(space.pc_memory_free_mb);
        // Also when that has not changed: time goes on.
        self.publish(&mut state);
    }

    /// Takes the room there is on its drive, or keeps what it was.
    fn has_drive(&self, drive: Option<u64>) {
        let mut state = self.lock();
        state.space.drive_free = drive.or(state.space.drive_free);
        self.publish(&mut state);
    }

    /// Its folder is to be counted from now on.
    pub(super) fn count_begins(&self) {
        self.lock().counted = Some(Instant::now());
    }

    /// Its folder is not what was counted any more, or was not counted when it
    /// was to be: the next who looks has it counted, however soon.
    pub(super) fn size_is_old(&self) {
        let mut state = self.lock();
        state.counted = None;
        self.wake(state);
    }

    pub(super) fn counted(&self, folder: FolderSize) {
        let mut state = self.lock();
        state.space.folder = folder;
        self.publish(&mut state);
    }

    /// Who is there, `None` as long as nothing has told it.
    pub(super) fn players_told(&self) -> Option<Players> {
        let state = self.lock();
        let of = &state.run.as_ref()?.attendance;
        of.counted().map(|_| of.players())
    }

    /// Who is there, as far as is known. Nobody of one that does not run.
    pub(super) fn players(&self) -> Players {
        let state = self.lock();
        let run = state.run.as_ref();
        run.map_or_else(Players::default, |run| run.attendance.players())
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

    /// Whether the process said who is there when it was last asked, and that is
    /// no longer ago than `within`. The log alone does not tell: a plugin can keep
    /// it from naming who comes. Nor does an old answer: someone may have come
    /// while the next one is waited for.
    pub(super) fn tells_who_is_there(&self, within: Duration) -> bool {
        let state = self.lock();
        let run = state.run.as_ref();
        run.is_some_and(|run| {
            let is_new = run.answered.is_some_and(|at| at.elapsed() < within);
            run.attendance.answer.is_some() && is_new
        })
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

    /// Whether the folder is to be counted for who looks at its room: it never
    /// was, or that is `interval` ago and they have just come (`opened`) or the
    /// server runs. One that is off changes only by what has it counted itself.
    fn is_count_due(&self, interval: Duration, opened: bool) -> bool {
        let state = self.lock();
        let is_old = |counted: Instant| counted.elapsed() >= interval;
        let again = opened || state.run.is_some();
        state.counted.is_none_or(|counted| again && is_old(counted))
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
    fn publish(&self, state: &mut State) {
        let now = (self.clock)();
        // What was told of is not taken back, whoever comes with an earlier moment.
        state.told = state.told.max(state.history.time(now.at));
        let state = &*state;
        let run = state.run.as_ref();
        let history = &state.history;
        // Windows counts it in units of 100 ns.
        let awake = state
            .awake_at_read
            .zip(now.awake)
            .map(|(then, now)| Duration::from_nanos(now.saturating_sub(then).saturating_mul(100)));
        // Until the next reading comes, that of now is the last there was.
        let history_holds = run.is_some()
            && state.usage.is_some()
            && awake.is_some_and(|awake| history.is_up_to_date(now.at, state.slowest, awake));
        let overview = Overview {
            run: run.map(|run| run.number),
            usage: state.usage,
            space: state.space,
            history: history.readings().clone(),
            marks: history.marks(state.told),
            history_run: state.runs,
            history_now: state.told,
            history_holds,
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
        // It may be long since anyone told how it is.
        meter.publish(&mut meter.lock());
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
    // Which look at its room the user had the last time around, if any.
    let mut shown = None;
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
        // Asked for once a round, whatever is due in it.
        let mut memory = None;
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
                            let free = *memory.get_or_insert_with(|| (shared.free_memory_mb)());
                            meter.used(process, look.read, usage, over, net, free);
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
        let looks = is_other || is_due(looked, shared.look_interval);
        // The folder is counted only for who sees how large it is: at once when
        // they come, if what is known is old, and then at its own pace.
        let shows = shared.shows_room(&slot.id);
        let opened = shows.is_some() && std::mem::replace(&mut shown, shows) != shows;
        if shows.is_some() && (opened || looks) {
            if meter.is_count_due(shared.count_interval, opened) {
                count_for_look(slot);
            }
            // Nor is the drive asked for anyone else: one server is looked at so,
            // which is one question for a drive however many servers are on it.
            if let Some(dir) = dir {
                ask_drive(slot, dir);
            }
        }
        if looks {
            looked = Some(Instant::now());
            known = process.cloned();

            meter.has_memory(memory.unwrap_or_else(|| (shared.free_memory_mb)()));

            if is_other {
                asking = Arc::default();
            }
            if let Some((process, _, Some(address))) = &target
                && !asking.swap(true, Ordering::SeqCst)
            {
                // One that is slow to answer does not hold up what is read of it.
                let (of, process, address) = (slot.clone(), process.clone(), *address);
                let asked = Asking {
                    is_asked: asking.clone(),
                    on_step: shared.on_step.clone(),
                };
                let asks = shared.asks.ask(async move {
                    ask_who_is_there(&of, &process, address, asked).await;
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

/// Asks for the room on the drive of `dir`, unless that is being asked for: one that
/// hangs or has to wake up holds up nothing but itself. In a thread of its own, as
/// it may never come back: the servers are asked elsewhere, and lose none to it.
fn ask_drive(slot: &Arc<Slot>, dir: PathBuf) {
    if slot.meter.asking_drive.swap(true, Ordering::SeqCst) {
        return;
    }
    let of = slot.clone();
    let asks = spawn(format!("drive of {}", slot.id), move || {
        let free = (of.shared.free_disk)(&dir);
        of.meter.asking_drive.store(false, Ordering::SeqCst);
        of.meter.has_drive(free);
    });
    if !asks {
        slot.meter.asking_drive.store(false, Ordering::SeqCst);
    }
}

/// That a server is being asked who is there, with what follows of its answer,
/// until this is let go of.
struct Asking {
    is_asked: Arc<AtomicBool>,
    on_step: Arc<dyn Fn(Step) + Send + Sync>,
}

impl Drop for Asking {
    fn drop(&mut self) {
        (self.on_step)(Step::Asked);
        self.is_asked.store(false, Ordering::SeqCst);
    }
}

/// A task of the runtime all servers share: while it waits for the answer it
/// keeps no thread, so however many do not answer, the others are asked on time.
async fn ask_who_is_there(
    slot: &Arc<Slot>,
    process: &Arc<Process>,
    address: SocketAddr,
    asking: Asking,
) {
    let until = Until::now() + slot.shared.answer_limit;
    let listened = slot.is_starting_now(process) && {
        let (of, starting) = (slot.clone(), process.clone());
        let listens = look(process, until, move || {
            (of.shared.on_step)(Step::Looking);
            of.starts_at(&starting, address)
        });
        // It is looked again soon.
        listens.await.unwrap_or(false)
    };
    if process.has_ended() {
        return;
    }
    let answer = asked(slot, process, address, until).await;
    // It was there before, and still has to be.
    let Some(answer) = while_there(process, || answer) else {
        return;
    };
    let is_own = answer.as_ref().is_some_and(|answer| answer.is_own);
    let players = answer.and_then(|answer| answer.players);
    slot.meter.answered(process, players, is_own);
    // It may have gone unnoticed that it is ready. Seeing to that reads and
    // writes its settings, on a drive that can be slow or while another program
    // has the file: in a thread of its own, as the one that asks all servers
    // is to wait for nothing. Only a server that is starting comes here, and
    // it is not asked again until this is done.
    if listened {
        let (of, process) = (slot.clone(), process.clone());
        spawn(format!("ready {}", slot.id), move || {
            of.look_if_ready(&process, address, is_own);
            drop(asking);
        });
    }
}

/// What the server itself says of who is there, asked now. `None` if it does not say, or
/// if it is not sure that it was the server: things are done and confirmed by this.
pub(super) async fn answer_of(slot: &Slot) -> Option<Players> {
    let (process, _, address) = slot.meter.target()?;
    let until = Until::now() + slot.shared.answer_limit;
    let answer = asked(slot, &process, address?, until).await;
    let answer = while_there(&process, || answer)??;
    answer.is_own.then_some(answer.players)?
}

/// What `ask` gives, if the process is there before and after: another one may listen
/// where it did, and what that says is not its own.
fn while_there<T>(process: &Process, ask: impl FnOnce() -> T) -> Option<T> {
    if process.has_ended() {
        return None;
    }
    let answer = ask();
    (!process.has_ended()).then_some(answer)
}

/// What a process had used at one moment.
struct Look {
    computed: u64,
    memory: u64,
    /// When the two were read.
    read: Moment,
    /// Its time awake.
    at: u64,
    /// Up to which report the network has been told of.
    net: Option<Counted>,
}

impl Look {
    fn at(process: &Process) -> Option<Look> {
        let (computed, memory) = (process.computed().ok()?, process.memory().ok()?);
        let read = Moment::now();
        Some(Look {
            computed,
            memory,
            read,
            at: read.awake?,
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

/// Whether the server that listens at `address` surely answers who asks who is there.
/// Waits for it in this thread.
pub(super) fn surely_answers(slot: &Slot, process: &Arc<Process>, address: SocketAddr) -> bool {
    let until = Until::now() + slot.shared.answer_limit;
    let asked = asked(slot, process, address, until);
    let answer = slot.shared.asks.wait_for(asked).flatten();
    answer.is_some_and(|answer| answer.is_own)
}

/// What was said to who asked who is there.
struct Answer {
    /// `None` if it does not say who.
    players: Option<Players>,
    /// Whether the server surely said it. Else that is not known.
    is_own: bool,
}

/// What the server of `process`, which listens at `address`, says of who is there. `None`
/// if it does not answer.
///
/// Another program can have the port, and be a server too: what that says is no answer.
/// Who has the other end of the very connection is asked of Windows while that is open.
/// Where it does not tell, or not by `until`, the answer says so.
async fn asked(
    slot: &Slot,
    process: &Arc<Process>,
    address: SocketAddr,
    until: Until,
) -> Option<Answer> {
    let address = reachable(address);
    let limit = until.saturating_duration_since(Until::now());
    // Why there is no answer does not matter, and it says nothing of the server.
    let (players, stream) = ping::answer(address, limit).await.ok()?;
    let (of, on_step) = (process.clone(), slot.shared.on_step.clone());
    let whose = look(process, until, move || {
        on_step(Step::Answered);
        of.whose(address, stream.local_addr().ok())
    });
    let is_own = match whose.await.unwrap_or(Whose::Unknown) {
        Whose::Own => true,
        Whose::Unknown => false,
        Whose::Other => return None,
    };
    Some(Answer { players, is_own })
}

/// What `asks` says, which asks Windows about `process`. `None` if that is not known by
/// `until`. Not in the thread that asks all servers, which is to wait for nothing, and one
/// at a time for each process: however long Windows takes, no more threads wait for it.
async fn look<T: Send + 'static>(
    process: &Process,
    until: Until,
    asks: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let looks = process.looks.clone();
    let said = async {
        let turn = looks.lock_owned().await;
        let said = tokio::task::spawn_blocking(move || {
            // Until it is done, also when nobody waits for it any more.
            let _turn = turn;
            asks()
        });
        said.await.ok()
    };
    tokio::time::timeout_at(until, said).await.ok()?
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
    let records: Vec<Arc<Queue>> = slots.map(|slot| slot.meter.close()).collect();
    // The last lines of the records, unless a drive hangs.
    let until = Instant::now() + LAST_LINES;
    for record in records {
        record.wait_ended(until);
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
    fn nothing_is_counted_until_something_tells_it() {
        let mut attendance = Attendance::new(9);
        assert_eq!(attendance.counted(), None);
        // A line of one who was never seen to come tells no number.
        attendance.heard(&left("x"));
        assert_eq!(attendance.counted(), None);
        attendance.answer = Some(players(0, 20, &[]));
        assert_eq!(attendance.counted(), Some(0));
        attendance.answer = None;
        assert_eq!(attendance.counted(), None);
        attendance.heard(&joined("a"));
        assert_eq!(attendance.counted(), Some(1));
        attendance.heard(&left("a"));
        assert_eq!(attendance.counted(), Some(0));
    }

    #[test]
    fn what_waits_of_the_record_goes_with_a_server_that_is_removed() {
        let (meter, process, hands) = begun(1_000);
        // No record can be written.
        std::fs::write(hands.dir.path().join("performance"), "").unwrap();
        read(&meter, &process, &hands, 1_000, 1_000);
        meter.end(&process, false);
        let record = meter.lock().record.queue();
        assert!(record.wait_ended(Instant::now() + Duration::from_secs(10)));
        assert_eq!(record.waits(), 1);
        meter.forget();
        assert_eq!(record.waits(), 0);
    }

    #[test]
    fn a_meter_of_a_test_writes_into_a_folder_of_its_own() {
        let (meter, ..) = begun(1_000);
        let (dir, _) = meter.place().unwrap();
        assert!(dir.starts_with(std::env::temp_dir()), "{}", dir.display());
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

    /// A backup is left out only if the server itself says that nobody was there.
    #[test]
    fn an_answer_that_is_not_surely_the_servers_is_shown_and_proves_nothing() {
        let (meter, process) = (Meter::new(), own_process());
        let dir = tempfile::tempdir().unwrap();
        meter.begin(&process, dir.path(), settings(), Err(NoNet::Failed));
        let long = Duration::from_secs(60);
        for own in [true, false] {
            meter.answered(&process, Some(players(3, 20, &["a"])), own);
            assert_eq!(meter.tells_who_is_there(long), own);
            assert_eq!(shown(&meter).players, players(3, 20, &["a"]));
        }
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

    /// A clock that stands until the test sets it, in milliseconds since it was made.
    #[derive(Clone)]
    struct Hands {
        start: Instant,
        /// The time, and how much of it the PC slept.
        now: Arc<Mutex<(u64, u64)>>,
        /// What a meter writes goes here.
        dir: Arc<tempfile::TempDir>,
    }

    impl Hands {
        fn moment(&self) -> Moment {
            let (now, slept) = *self.now.lock().unwrap();
            Moment {
                at: self.start + millis(now),
                // Windows counts it in units of 100 ns.
                awake: Some((now - slept) * 10_000),
            }
        }

        fn set(&self, now: u64) {
            self.now.lock().unwrap().0 = now;
        }

        /// The PC sleeps until `now`.
        fn sleep_until(&self, now: u64) {
            let mut hands = self.now.lock().unwrap();
            hands.1 += now - hands.0;
            hands.0 = now;
        }
    }

    /// A meter whose process begins at 0, read every `pace`.
    fn begun(pace: u64) -> (Meter, Arc<Process>, Hands) {
        let hands = Hands {
            start: Instant::now(),
            now: Arc::default(),
            dir: Arc::new(tempfile::tempdir().unwrap()),
        };
        let clock = hands.clone();
        let meter = Meter::with_clock(Box::new(move || clock.moment()));
        let process = own_process();
        meter.is_read_every(millis(pace));
        // The record is by the clock on the wall, which would begin a new line with a
        // new minute.
        meter.lock().record = Record::at_one_moment();
        meter.begin(&process, hands.dir.path(), settings(), Err(NoNet::Failed));
        (meter, process, hands)
    }

    /// The process is read at `at`, over the time `over`.
    fn read(meter: &Meter, process: &Arc<Process>, hands: &Hands, at: u64, over: u64) {
        hands.set(at);
        let usage = usage(at as f32);
        let read = hands.moment();
        meter.used(process, read, usage, millis(over), NetRead::Unknown, None);
    }

    #[test]
    fn the_last_reading_stands_until_the_next_is_overdue() {
        for (pace, held, overdue) in [(500, 2_990, 3_010), (5_000, 11_990, 12_010)] {
            let (meter, process, hands) = begun(pace);
            read(&meter, &process, &hands, 1_000, 1_000);
            assert_eq!(shown(&meter).history_now, millis(1_000));
            for (at, holds) in [(held, true), (overdue, false)] {
                hands.set(at);
                meter.has_memory(None);
                let now = shown(&meter);
                assert_eq!((now.history_now, now.history_holds), (millis(at), holds));
            }
            // Without the process that time is empty.
            read(&meter, &process, &hands, 13_000, 500);
            assert!(shown(&meter).history_holds);
            meter.end(&process, false);
            assert!(!shown(&meter).history_holds);
        }
    }

    #[test]
    fn a_sleep_since_the_last_reading_is_a_gap() {
        let (meter, process, hands) = begun(5_000);
        read(&meter, &process, &hands, 1_000, 1_000);
        hands.sleep_until(4_000);
        meter.has_drive(None);
        assert!(!shown(&meter).history_holds);
    }

    /// Whatever asks for it, also when it is read less often from then on.
    #[test]
    fn the_right_edge_never_goes_back() {
        let (meter, process, hands) = begun(500);
        read(&meter, &process, &hands, 1_000, 1_000);
        let mut last = Duration::ZERO;
        let mut check = |at: u64| {
            let now = shown(&meter).history_now;
            assert!(now >= last && now == millis(at), "{now:?} after {last:?}");
            last = now;
        };
        hands.set(4_000);
        meter.has_drive(Some(7));
        check(4_000);
        meter.is_read_every(millis(5_000));
        hands.set(4_200);
        meter.heard(&process, joined("a"));
        check(4_200);
        hands.set(4_300);
        meter.backed_up(true);
        check(4_300);
        // A reading whose counters were read before something else was told.
        let read = Moment {
            at: hands.start + millis(4_250),
            awake: Some(42_500_000),
        };
        let over = millis(3_250);
        meter.used(&process, read, usage(5.), over, NetRead::Unknown, None);
        check(4_300);
        assert_eq!(shown(&meter).history[1].at, millis(4_250));
    }

    #[test]
    fn a_mark_stands_at_its_time_from_the_first() {
        let (meter, process, hands) = begun(5_000);
        read(&meter, &process, &hands, 1_000, 1_000);
        hands.set(4_000);
        meter.heard(&process, joined("a"));
        assert_eq!(shown(&meter).marks[0].at, millis(4_000));
        assert!(shown(&meter).history_holds);
        read(&meter, &process, &hands, 6_000, 5_000);
        assert_eq!(shown(&meter).marks[0].at, millis(4_000));
    }

    /// Each reading is judged by the slowest pace there was since the one before.
    #[test]
    fn a_change_of_the_pace_is_no_gap() {
        let (meter, process, hands) = begun(5_000);
        read(&meter, &process, &hands, 1_000, 1_000);
        meter.is_read_every(millis(500));
        read(&meter, &process, &hands, 5_000, 4_000);
        read(&meter, &process, &hands, 5_500, 500);
        // Missed, though the PC was awake.
        read(&meter, &process, &hands, 8_500, 3_000);
        let gaps: Vec<bool> = shown(&meter)
            .history
            .iter()
            .map(|of| of.after_gap)
            .collect();
        assert_eq!(gaps, [false, false, false, true]);
    }

    /// One whose counters were read long before it could be told of.
    #[test]
    fn a_reading_that_is_told_of_late_does_not_reach_to_now() {
        for sleeps in [false, true] {
            let (meter, process, hands) = begun(500);
            read(&meter, &process, &hands, 1_000, 1_000);
            hands.set(1_500);
            let moment = hands.moment();
            if sleeps {
                hands.sleep_until(2_900);
            } else {
                hands.set(5_000);
                meter.backed_up(true);
                assert!(!shown(&meter).history_holds);
            }
            let over = millis(500);
            meter.used(&process, moment, usage(5.), over, NetRead::Unknown, None);
            let late = shown(&meter);
            let now = if sleeps { 2_900 } else { 5_000 };
            assert_eq!(late.history_now, millis(now));
            assert_eq!(late.history[1].at, millis(1_500));
            assert!(!late.history_holds, "{sleeps}");
        }
    }

    #[test]
    fn what_was_overdue_stays_a_gap_at_a_slower_pace() {
        let (meter, process, hands) = begun(500);
        read(&meter, &process, &hands, 1_000, 1_000);
        // Not overdue yet: no gap.
        hands.set(2_900);
        meter.is_read_every(millis(5_000));
        read(&meter, &process, &hands, 6_000, 5_000);
        meter.is_read_every(millis(500));
        read(&meter, &process, &hands, 6_500, 500);
        hands.set(9_600);
        meter.is_read_every(millis(5_000));
        meter.has_memory(None);
        assert!(!shown(&meter).history_holds);
        read(&meter, &process, &hands, 10_500, 4_000);
        assert!(shown(&meter).history_holds);
        read(&meter, &process, &hands, 15_500, 5_000);
        let gaps: Vec<bool> = shown(&meter)
            .history
            .iter()
            .map(|of| of.after_gap)
            .collect();
        assert_eq!(gaps, [false, false, false, true, false]);
    }

    #[test]
    fn a_server_that_is_removed_leaves_no_history() {
        let (meter, process, hands) = begun(500);
        read(&meter, &process, &hands, 1_000, 1_000);
        meter.backed_up(true);
        // Not while it runs.
        meter.forget();
        assert_eq!(shown(&meter).history.len(), 1);
        meter.end(&process, false);
        meter.forget();
        let left = shown(&meter);
        assert!(left.history.is_empty() && left.marks.is_empty());
    }

    #[test]
    fn a_process_that_has_ended_is_not_asked() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let process = Process::open(child.id(), false).unwrap().unwrap();
        assert_eq!(while_there(&process, || 1), Some(1));
        let mut asked = false;
        // It ends while it is asked.
        let answer = while_there(&process, || {
            child.kill().unwrap();
            child.wait().unwrap();
        });
        assert_eq!(answer, None);
        assert_eq!(while_there(&process, || asked = true), None);
        assert!(!asked);
    }

    #[test]
    fn a_run_begins_the_history_anew() {
        let (meter, process, hands) = begun(1_000);
        read(&meter, &process, &hands, 1_000, 1_000);
        read(&meter, &process, &hands, 2_000, 1_000);
        meter.heard(&process, joined("a"));
        meter.end(&process, true);
        meter.backed_up(true);
        // The curve of the last run stays, with what happened then and since.
        let stopped = shown(&meter);
        assert_eq!(stopped.history.len(), 2);
        assert_eq!(stopped.marks.len(), 3);

        meter.begin(&process, hands.dir.path(), settings(), Err(NoNet::Failed));
        let begun = shown(&meter);
        assert!(begun.history.is_empty());
        assert_eq!(begun.marks, []);
        assert!(begun.history_run > stopped.history_run);
        assert_eq!(begun.history_now, Duration::ZERO);

        read(&meter, &process, &hands, 3_000, 1_000);
        let read = shown(&meter);
        assert_eq!(read.history.len(), 1);
        assert_eq!(read.history[0].usage, usage(3_000.));
    }

    #[test]
    fn a_reading_of_an_earlier_process_comes_too_late() {
        let (first, second) = (own_process(), own_process());
        let dir = tempfile::tempdir().unwrap();
        let meter = Meter::new();
        meter.begin(&first, dir.path(), settings(), Err(NoNet::Failed));
        meter.begin(&second, dir.path(), settings(), Err(NoNet::Failed));
        let read = Moment::now();
        meter.used(
            &first,
            read,
            usage(90.),
            millis(1_000),
            NetRead::Unknown,
            None,
        );
        let overview = shown(&meter);
        assert!(overview.history.is_empty());
        assert_eq!(overview.usage, None);
    }

    #[test]
    fn the_curve_of_one_that_is_off_flows_until_nothing_is_left() {
        let (meter, process, hands) = begun(1_000);
        read(&meter, &process, &hands, 1_000, 1_000);
        meter.end(&process, false);
        assert!(meter.flows());
        hands.set(3_000);
        meter.go_on();
        assert_eq!(shown(&meter).history_now, millis(3_000));
        hands.set(1_801_000);
        meter.go_on();
        assert!(meter.flows());
        hands.set(1_802_000);
        meter.go_on();
        assert!(!meter.flows());
    }
}
