//! What there is to see of a server beside its console: what it uses, who is there
//! and how large its folder is.
//!
//! Each server that runs or is looked at has a thread of its own for that, so that
//! one that does not answer, or whose drive hangs, holds up no other. The folders
//! are counted in one more thread, one after the other. All of them end with the
//! supervisor.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::runtime::Runtime;
use tokio::sync::watch;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
    THREAD_PRIORITY,
};

use super::log::LogEvent;
use super::preflight::AtStart;
use super::process::{Process, awake, processors};
use super::slot::{Shared, Slot};
use crate::config;
use crate::metrics::{FolderSize, History, MarkKind, Overview, Space, Usage, cpu_share, measure};
use crate::ping::{Players, ping};

/// How many names are kept, whatever the log says.
const MAX_NAMES: usize = 1000;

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
    usage: Option<Usage>,
    space: Space,
    run: Option<Run>,
    /// Whether it has its thread.
    watched: bool,
    /// Whether someone has wanted to see it.
    asked: bool,
    /// Whether it is to be looked at at once.
    wake: bool,
    /// When its folder was last to be counted, or else when it first ran.
    counted: Option<Instant>,
}

/// The process it has.
struct Run {
    process: Arc<Process>,
    dir: PathBuf,
    settings: AtStart,
    attendance: Attendance,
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

    fn players(&self) -> Players {
        let answer = self.answer.as_ref();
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

    /// A process of the server has been started in `dir`.
    pub(super) fn begin(&self, process: &Arc<Process>, dir: &Path, settings: AtStart) {
        let mut state = self.lock();
        state.usage = None;
        state.counted.get_or_insert_with(Instant::now);
        state.run = Some(Run {
            process: process.clone(),
            dir: dir.to_path_buf(),
            attendance: Attendance::new(settings.max_players),
            settings,
        });
        self.publish(&state);
        self.wake(state);
    }

    /// The process has ended.
    pub(super) fn end(&self, process: &Arc<Process>, crashed: bool) {
        let mut state = self.lock();
        if state.run_of(process).is_none() {
            return;
        }
        state.run = None;
        state.usage = None;
        if crashed {
            state.history.mark(Instant::now(), MarkKind::Crashed);
        }
        self.publish(&state);
        self.wake(state);
    }

    /// The process printed this.
    pub(super) fn heard(&self, process: &Arc<Process>, event: LogEvent) {
        let mut state = self.lock();
        let Some(run) = state.run_of(process) else {
            return;
        };
        run.attendance.heard(&event);
        if let LogEvent::Joined(name) = event {
            state.history.mark(Instant::now(), MarkKind::Joined(name));
        }
        self.publish(&state);
    }

    /// The process was asked who is there. `None` if it gave no answer.
    fn answered(&self, process: &Arc<Process>, answer: Option<Players>) {
        let mut state = self.lock();
        if let Some(run) = state.run_of(process) {
            run.attendance.answer = answer;
            self.publish(&state);
        }
    }

    /// The process was looked at.
    fn used(&self, process: &Arc<Process>, usage: Usage) {
        let mut state = self.lock();
        if state.run_of(process).is_some() {
            state.history.push(Instant::now(), Some(usage));
            state.usage = Some(usage);
            self.publish(&state);
        }
    }

    /// Takes the room there is. What cannot be told stays as it was.
    fn has_room(&self, memory_mb: Option<u32>, drive: Option<u64>) {
        let mut state = self.lock();
        let space = &mut state.space;
        space.pc_memory_free_mb = memory_mb.unwrap_or(space.pc_memory_free_mb);
        space.drive_free = drive.unwrap_or(space.drive_free);
        // Also when neither has changed: the minutes go on.
        self.publish(&state);
    }

    fn counted(&self, folder: FolderSize) {
        let mut state = self.lock();
        state.space.folder = folder;
        self.publish(&state);
    }

    /// The `level-name` the process was started with.
    pub(super) fn world(&self) -> Option<String> {
        let state = self.lock();
        state.run.as_ref().map(|run| run.settings.world.clone())
    }

    /// The process there is, where it is and where it listens.
    fn target(&self) -> Option<(Arc<Process>, PathBuf, Option<SocketAddr>)> {
        let state = self.lock();
        let run = state.run.as_ref()?;
        Some((run.process.clone(), run.dir.clone(), run.settings.address))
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
        let overview = Overview {
            usage: state.usage,
            space: state.space,
            history: state.history.minutes(now),
            marks: state.history.marks(now),
            players: run.map_or_else(Players::default, |run| run.attendance.players()),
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
    /// What runs, if it is still this process.
    fn run_of(&mut self, process: &Arc<Process>) -> Option<&mut Run> {
        let run = self.run.as_mut();
        run.filter(|run| Arc::ptr_eq(&run.process, process))
    }
}

/// What there is to see of a server from now on.
pub(super) fn overview(slot: &Arc<Slot>) -> watch::Receiver<Overview> {
    if !std::mem::replace(&mut slot.meter.lock().asked, true) {
        count(slot);
    }
    look_after(slot);
    slot.meter.overview.subscribe()
}

/// Gives a server its thread, if it has none. Without one it can do all but be
/// looked at.
pub(super) fn look_after(slot: &Arc<Slot>) {
    if std::mem::replace(&mut slot.meter.lock().watched, true) {
        return;
    }
    let of = slot.clone();
    if !spawn(format!("look at {}", slot.id), move || keep_looking(&of)) {
        slot.meter.lock().watched = false;
    }
}

/// Lets the folder of a server be counted soon, with all that is in it by now.
pub(super) fn count(slot: &Arc<Slot>) {
    slot.meter.lock().counted = Some(Instant::now());
    slot.shared.counter.add(slot);
}

fn spawn(name: String, work: impl FnOnce() + Send + 'static) -> bool {
    let thread = std::thread::Builder::new().name(name).spawn(work);
    if let Err(error) = &thread {
        tracing::warn!(kind = %error.kind(), "cannot start a thread that looks at servers");
    }
    thread.is_ok()
}

fn keep_looking(slot: &Arc<Slot>) {
    let (shared, meter) = (&slot.shared, &slot.meter);
    // The process that was looked at last, and how it was then.
    let mut last: Option<(Arc<Process>, Look)> = None;
    let mut runtime = None;
    while !shared.over.load(Ordering::SeqCst) {
        let next = Instant::now() + shared.look_interval;
        let target = meter.target();
        // One that has ended uses nothing, which is not to be taken for a value.
        let target = target.filter(|(process, ..)| !process.has_ended());
        last = last.filter(|(old, _)| {
            let same = |(process, ..): &(Arc<Process>, _, _)| Arc::ptr_eq(process, old);
            target.as_ref().is_some_and(same)
        });
        if let Some((process, ..)) = &target
            && let Some(look) = Look::at(process)
        {
            match &last {
                Some((_, before)) => {
                    // Else Windows' clock has not gone on yet.
                    if let Some(usage) = look.since(before) {
                        meter.used(process, usage);
                        last = Some((process.clone(), look));
                    }
                }
                None => last = Some((process.clone(), look)),
            }
        }
        if meter.is_count_due(shared.count_interval) {
            count(slot);
        }

        let dir = match &target {
            Some((_, dir, _)) => Some(dir.clone()),
            None => shared.store.dir(&slot.id),
        };
        let drive = dir.and_then(|dir| (shared.free_disk)(&dir));
        meter.has_room((shared.free_memory_mb)(), drive);

        if let Some((process, _, Some(address))) = &target {
            let answer = ask(&mut runtime, reachable(*address));
            let answers = answer.is_some();
            meter.answered(process, answer);
            if answers {
                // It may have gone unnoticed that it is ready.
                slot.ready(process);
            }
        }
        drop(target);
        meter.sleep(next);
    }
}

/// What a process had used at one moment.
struct Look {
    computed: u64,
    memory: u64,
    at: u64,
}

impl Look {
    fn at(process: &Process) -> Option<Look> {
        Some(Look {
            computed: process.computed().ok()?,
            memory: process.memory().ok()?,
            at: awake()?,
        })
    }

    /// `None` if no time has passed.
    fn since(&self, before: &Look) -> Option<Usage> {
        let busy = self.computed.saturating_sub(before.computed);
        let elapsed = self.at.saturating_sub(before.at);
        Some(Usage {
            cpu: cpu_share(busy, elapsed, processors())?,
            memory_mb: u32::try_from(self.memory / (1024 * 1024)).unwrap_or(u32::MAX),
            net: None,
        })
    }
}

/// Asks the server who is there, in this thread.
fn ask(runtime: &mut Option<Runtime>, address: SocketAddr) -> Option<Players> {
    if runtime.is_none() {
        let mut builder = tokio::runtime::Builder::new_current_thread();
        *runtime = builder.enable_all().build().ok();
    }
    // Why there is no answer does not matter, and it says nothing of the server.
    runtime.as_ref()?.block_on(ping(address)).ok()
}

/// Where someone on this PC reaches a server that listens at `address`.
fn reachable(mut address: SocketAddr) -> SocketAddr {
    if address.ip().is_unspecified() {
        address.set_ip(match address {
            SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        });
    }
    address
}

/// The folders that are to be counted.
#[derive(Default)]
pub(super) struct Counter {
    queue: Mutex<Queue>,
    added: Condvar,
}

#[derive(Default)]
struct Queue {
    /// One that is being counted is not among them any more, so that it can be
    /// added again.
    waiting: VecDeque<Arc<Slot>>,
    has_thread: bool,
}

impl Counter {
    fn add(&self, slot: &Arc<Slot>) {
        let mut queue = self.lock();
        let shared = &slot.shared;
        if shared.over.load(Ordering::SeqCst)
            || queue.waiting.iter().any(|other| Arc::ptr_eq(other, slot))
        {
            return;
        }
        if !queue.has_thread {
            let shared = shared.clone();
            queue.has_thread = spawn("count folders".to_string(), move || keep_counting(&shared));
        }
        if queue.has_thread {
            queue.waiting.push_back(slot.clone());
            self.added.notify_one();
        }
    }

    /// The next one, once there is one. `None` when it is over.
    fn next(&self, shared: &Shared) -> Option<Arc<Slot>> {
        let mut queue = self.lock();
        loop {
            if shared.over.load(Ordering::SeqCst) {
                return None;
            }
            if let Some(slot) = queue.waiting.pop_front() {
                return Some(slot);
            }
            let added = self.added.wait(queue);
            queue = added.unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Ends all these threads as soon as they come to it. The servers go on.
pub(super) fn close<'a>(shared: &Shared, slots: impl Iterator<Item = &'a Arc<Slot>>) {
    shared.over.store(true, Ordering::SeqCst);
    // The queue would keep the servers, and they the queue.
    let waiting = std::mem::take(&mut shared.counter.lock().waiting);
    shared.counter.added.notify_all();
    drop(waiting);
    for slot in slots {
        slot.meter.wake(slot.meter.lock());
    }
}

fn keep_counting(shared: &Arc<Shared>) {
    while let Some(slot) = shared.counter.next(shared) {
        (shared.on_step)(super::Step::Counting);
        let running = slot.meter.lock().run.as_ref().map(|run| {
            let world = run.settings.world.clone();
            (run.dir.clone(), world)
        });
        let Some((dir, world)) = running.or_else(|| {
            let dir = shared.store.dir(&slot.id)?;
            let world = config::world(&dir).unwrap_or_default();
            Some((dir, world))
        }) else {
            continue;
        };
        let stop = || shared.over.load(Ordering::SeqCst);
        let counted = in_background(|| measure(&dir, &world, &stop));
        if let Some(folder) = counted {
            slot.meter.counted(folder);
        }
    }
}

/// Does something while all others go first, also to the disk. Nothing in it may
/// hold what someone else waits for.
fn in_background<T>(work: impl FnOnce() -> T) -> T {
    /// Goes back to normal, also after a panic.
    struct Normal;
    impl Drop for Normal {
        fn drop(&mut self) {
            set_mode(THREAD_MODE_BACKGROUND_END);
        }
    }
    fn set_mode(mode: THREAD_PRIORITY) {
        // SAFETY: the handle stands for this thread. If it fails, the work is just
        // done as usual.
        unsafe { SetThreadPriority(GetCurrentThread(), mode) };
    }
    set_mode(THREAD_MODE_BACKGROUND_BEGIN);
    let _normal = Normal;
    work()
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Threading::GetThreadPriority;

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
        let before = Look::at(&process).unwrap();
        assert_eq!(before.since(&before), None);
        let start = Instant::now();
        // Windows counts in steps, so once around may not be enough.
        let usage = loop {
            let usage = Look::at(&process).unwrap().since(&before);
            if let Some(usage) = usage.filter(|usage| usage.cpu > 0.0) {
                break usage;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
        };
        assert!(usage.cpu <= 100.0 && usage.memory_mb > 0, "{usage:?}");
    }

    #[test]
    fn counting_lets_others_go_first() {
        // SAFETY: the handle stands for this thread.
        let priority = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let normal = priority();
        assert!(in_background(priority) < normal);
        assert_eq!(priority(), normal);
    }
}
