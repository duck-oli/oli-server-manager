//! One server's place in the supervisor: its state, its console and, while it
//! runs, the process and the threads that watch it.
//!
//! They are threads and not tasks of the runtime: they stay with the server
//! whatever becomes of the call that started it, and the end of the runtime does
//! not wait for a server to print something.

use std::collections::HashMap;
use std::io::{self, PipeReader, PipeWriter, Read};
use std::net::SocketAddr;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::asks::Asks;
use super::commands::{Commands, Refused, StopCommand};
use super::console::Console;
use super::counter::Counter;
use super::ends::{End, Ends};
use super::log::{LogEvent, event_of};
use super::meter::{Meter, look_after, surely_answers};
use super::preflight::AtStart;
use super::process::{Process, Record, Records, time, warn};
use super::{FreeDisk, Options, PaceInterval, RunSnapshot, RunState, Step};
use crate::model::Server;
use crate::net_agent::{NetAgent, NoNet};
use crate::output::Lines;
use crate::people::live::Watched;
use crate::store::{Pace, Reservation, Store};
use crate::{Error, Result};

/// Longest line of the console that is kept, in bytes.
const MAX_LINE: usize = 16 * 1024;
/// How often the port of a server that is starting is looked at.
const PORT_POLL: Duration = Duration::from_millis(500);
/// How often one that listens there by now is asked whether it is ready.
const ANSWER_POLL: Duration = Duration::from_secs(2);
/// How often a process that could not be recorded is tried again.
const RECORD_POLL: Duration = Duration::from_secs(1);
/// How long a command is waited for. It is written at once unless the server does
/// not read.
const WRITE_WAIT: Duration = Duration::from_millis(50);
/// How long a server that closed its input is given to turn out to be ending.
const ENDING_WAIT: Duration = Duration::from_millis(250);
/// How long the last lines of a server that ended are waited for. Only a program
/// it left behind can keep them from ending.
const DRAIN_LIMIT: Duration = Duration::from_secs(2);
/// How long the threads that read and write are given to end after that.
const END_LIMIT: Duration = Duration::from_secs(5);
const END_POLL: Duration = Duration::from_millis(2);

/// What the servers of one supervisor have in common.
pub(super) struct Shared {
    pub(super) records: Arc<Records>,
    stop_limit: Duration,
    pub(super) free_memory_mb: Arc<dyn Fn() -> Option<u32> + Send + Sync>,
    pace: Mutex<Pace>,
    /// The server the user looks at.
    looked_at: Mutex<Option<String>>,
    /// The server whose room the user looks at: the size of its folder and what
    /// is left on its drive. And how often they have come to look at one, so that
    /// one who was away for a moment only is known to have come again.
    room_of: Mutex<(Option<String>, u64)>,
    pace_interval: Arc<PaceInterval>,
    pub(super) look_interval: Duration,
    pub(super) count_interval: Duration,
    pub(super) command_limit: Duration,
    pub(super) late_limit: Duration,
    pub(super) free_disk: Arc<FreeDisk>,
    pub(super) program_data: Option<PathBuf>,
    pub(super) on_step: Arc<dyn Fn(Step) + Send + Sync>,
    pub(super) answer_limit: Duration,
    /// Where it is noted that a server has run, and which folder each has.
    pub(super) store: Arc<Store>,
    pub(super) counter: Counter,
    /// Where servers and drives are asked.
    pub(super) asks: Asks,
    pub(super) ends: Ends,
    /// Whether the supervisor is gone, and nothing is to be looked at any more.
    pub(super) over: AtomicBool,
    /// Where each server that runs or is about to listens, by id.
    claims: Mutex<HashMap<String, Claim>>,
}

pub(super) struct Claim {
    /// The server's name.
    pub(super) name: String,
    pub(super) address: SocketAddr,
}

impl Shared {
    pub(super) fn new(store: Arc<Store>, ends: Ends, options: Options) -> Shared {
        Shared {
            records: store.records(),
            stop_limit: options.stop_limit,
            free_memory_mb: options.free_memory_mb,
            pace: Mutex::new(store.settings().look_pace),
            looked_at: Mutex::default(),
            room_of: Mutex::default(),
            pace_interval: options.pace_interval,
            look_interval: options.look_interval,
            count_interval: options.count_interval,
            command_limit: options.command_limit,
            late_limit: options.late_limit,
            free_disk: options.free_disk,
            program_data: options.program_data,
            on_step: options.on_step,
            answer_limit: options.answer_limit,
            store,
            counter: Counter::default(),
            asks: Asks::default(),
            ends,
            over: AtomicBool::new(false),
            claims: Mutex::default(),
        }
    }

    pub(super) fn pace(&self) -> Pace {
        *lock(&self.pace)
    }

    pub(super) fn set_pace(&self, pace: Pace) {
        *lock(&self.pace) = pace;
    }

    /// Whether that is new.
    pub(super) fn look_at(&self, id: Option<&str>) -> bool {
        let mut looked_at = lock(&self.looked_at);
        let is_new = looked_at.as_deref() != id;
        *looked_at = id.map(str::to_string);
        is_new
    }

    pub(super) fn is_looked_at(&self, id: &str) -> bool {
        lock(&self.looked_at).as_deref() == Some(id)
    }

    /// Whether that is new.
    pub(super) fn look_at_room(&self, id: Option<&str>) -> bool {
        let mut room_of = lock(&self.room_of);
        let is_new = room_of.0.as_deref() != id;
        if is_new {
            *room_of = (id.map(str::to_string), room_of.1.wrapping_add(1));
        }
        is_new
    }

    /// Which look at the room of this server the user has now, counted over all
    /// servers. `None` if they do not look at it.
    pub(super) fn shows_room(&self, id: &str) -> Option<u64> {
        let room_of = lock(&self.room_of);
        (room_of.0.as_deref() == Some(id)).then_some(room_of.1)
    }

    /// How often the server is read now.
    pub(super) fn interval_of(&self, id: &str) -> Duration {
        (self.pace_interval)(if self.is_looked_at(id) {
            self.pace()
        } else {
            Pace::UNSEEN
        })
    }

    /// Notes where a server will listen, in place of what was noted for it. `Err`
    /// with the name of another server that is in the way.
    pub(super) fn claim(&self, id: &str, claim: Claim) -> Result<(), String> {
        let meet = |a: SocketAddr, b: SocketAddr| {
            a.port() == b.port()
                && (a.ip() == b.ip() || a.ip().is_unspecified() || b.ip().is_unspecified())
        };
        let mut claims = lock(&self.claims);
        claims.remove(id);
        if let Some(other) = claims
            .values()
            .find(|other| meet(other.address, claim.address))
        {
            return Err(other.name.clone());
        }
        claims.insert(id.to_string(), claim);
        Ok(())
    }

    pub(super) fn release(&self, id: &str) {
        lock(&self.claims).remove(id);
    }
}

/// What is done with a server. Changes together with the state, under one lock.
enum Phase {
    Idle,
    Preparing {
        cancel: CancellationToken,
        /// Once it is idle again or runs.
        over: CancellationToken,
    },
    Live(Live),
}

/// What a slot has, for whoever asks from outside.
pub(super) enum Has {
    Nothing,
    /// A start is under way, and there is no process yet.
    Preparation,
    /// The process with this number.
    Process(u32),
}

struct Live {
    /// Which run of the server this is.
    run: u64,
    process: Arc<Process>,
    record: Option<Record>,
    /// Whether `run.json` names it by now.
    recorded: bool,
    commands: Arc<Commands>,
    /// Once the process has ended and the state says so.
    ended: CancellationToken,
    /// When it was told to stop.
    asked: Option<Instant>,
    /// Whether that was with `stop`, which every server knows.
    told: bool,
    killed: bool,
    ignore_low_memory: bool,
    _reservation: Option<Reservation<Arc<Store>>>,
}

pub(super) struct Slot {
    pub(super) id: String,
    pub(super) shared: Arc<Shared>,
    phase: Mutex<Phase>,
    /// Woken when the phase or the state changes.
    changed: Condvar,
    state: watch::Sender<RunSnapshot>,
    /// The latest run, if it was started in spite of too little memory.
    low_memory_run: Mutex<Option<u64>>,
    pub(super) console: Console,
    pub(super) meter: Meter,
    /// Held by whoever changes its lists by commands, one at a time.
    pub(super) telling: Arc<tokio::sync::Mutex<Watched>>,
}

impl Slot {
    pub(super) fn new(id: &str, shared: Arc<Shared>, state: RunState) -> Slot {
        Slot {
            id: id.to_string(),
            shared,
            phase: Mutex::new(Phase::Idle),
            changed: Condvar::new(),
            state: watch::Sender::new(RunSnapshot {
                state,
                ..RunSnapshot::STOPPED
            }),
            low_memory_run: Mutex::default(),
            console: Console::new(),
            meter: Meter::new(),
            telling: Arc::default(),
        }
    }

    pub(super) fn state(&self) -> watch::Receiver<RunSnapshot> {
        self.state.subscribe()
    }

    /// What became known of a server that may have been left running. Nothing to
    /// one that was started here since.
    pub(super) fn set_left(&self, state: RunState) {
        let phase = self.lock();
        let before = self.state.borrow().state.clone();
        if is_left(&before) && before != state {
            self.set(state, None);
        }
        drop(phase);
    }

    /// Nothing if it runs by now.
    pub(super) fn has_other_world(&self, is_bad: bool) {
        // Its folder is another too, whether it runs or not.
        self.meter.size_is_old();
        let phase = self.lock();
        if !matches!(*phase, Phase::Live(_)) {
            self.shared.ends.set(&self.id, is_bad.then_some(End::Bad));
        }
    }

    /// Gives back what the server printed, unless it runs or is about to.
    pub(super) fn release_console(&self) {
        let phase = self.lock();
        if matches!(*phase, Phase::Idle) {
            self.console.release();
        }
    }

    /// Whether it has a process.
    pub(super) fn is_live(&self) -> bool {
        matches!(*self.lock(), Phase::Live(_))
    }

    /// What it has now.
    pub(super) fn holds(&self) -> Has {
        match &*self.lock() {
            Phase::Idle => Has::Nothing,
            Phase::Preparing { .. } => Has::Preparation,
            Phase::Live(live) => Has::Process(live.process.pid()),
        }
    }

    /// Whether this is the process it has.
    pub(super) fn has(&self, pid: u32, started: u64) -> bool {
        matches!(&*self.lock(), Phase::Live(live)
            if live.record.as_ref().is_some_and(|own| own.is_process(pid, started)))
    }

    /// Whether it was started in spite of too little memory.
    pub(super) fn ignores_low_memory(&self) -> bool {
        matches!(&*self.lock(), Phase::Live(live) if live.ignore_low_memory)
    }

    /// The same of the latest run, also after it has ended, if that is `run`.
    pub(super) fn ignored_low_memory(&self, run: u64) -> bool {
        *lock(&self.low_memory_run) == Some(run)
    }

    /// Tells the server to stop, or gives up starting it, and waits until it has
    /// ended.
    pub(super) async fn stop(&self) {
        self.stop_of(None, || {}).await;
    }

    /// [`Self::stop`] for the run `of` alone, if one is named. `false`, with
    /// nothing touched, if another one is there or about to be. `stopping` is
    /// called where this is what stops it.
    pub(super) async fn stop_of(&self, of: Option<u64>, stopping: impl FnOnce()) -> bool {
        let over = match &mut *self.lock() {
            Phase::Idle => return true,
            Phase::Preparing { .. } if of.is_some() => return false,
            Phase::Live(live) if of.is_some_and(|of| of != live.run) => return false,
            Phase::Preparing { cancel, over } => {
                cancel.cancel();
                stopping();
                over.clone()
            }
            Phase::Live(live) => {
                if !live.told {
                    stopping();
                    // If the server has closed its input, the state says so, and
                    // the user can kill it.
                    let _ = self.ask_to_stop(live, StopCommand::Plain);
                }
                live.ended.clone()
            }
        };
        over.cancelled().await;
        true
    }

    /// [`Self::stop`] for whoever starts the run `of` again, which may be over
    /// by now. Gives whether too little memory was accepted for it, or `None`,
    /// with nothing touched, if it is not to be started again: another run is
    /// there by now, or somebody told it to stop or killed it. `of` of `None`:
    /// the server was off when that was asked, and has to be off still.
    ///
    /// `stopping` is told the same as the process is chosen, before it is told
    /// to stop.
    pub(super) async fn stop_to_restart(
        &self,
        of: Option<u64>,
        stopping: impl FnOnce(bool),
    ) -> Option<bool> {
        let (over, ignore_low_memory) = match &mut *self.lock() {
            Phase::Idle => {
                let Some(of) = of else {
                    return Some(false);
                };
                let now = self.state.borrow();
                if now.last_run != Some(of) || now.asked || now.killed {
                    return None;
                }
                return Some(*lock(&self.low_memory_run) == Some(of));
            }
            // Another start is under way.
            Phase::Preparing { .. } => return None,
            Phase::Live(live) => {
                if of != Some(live.run) || live.asked.is_some() || live.killed {
                    return None;
                }
                stopping(live.ignore_low_memory);
                // As in `stop`.
                let _ = self.ask_to_stop(live, StopCommand::Plain);
                (live.ended.clone(), live.ignore_low_memory)
            }
        };
        over.cancelled().await;
        Some(ignore_low_memory)
    }

    pub(super) fn kill(&self) -> Result<()> {
        match &mut *self.lock() {
            Phase::Idle => return Err(Error::NotRunning(self.id.clone())),
            Phase::Preparing { cancel, .. } => cancel.cancel(),
            Phase::Live(live) => {
                let killed = live.process.kill().map_err(process_error)?;
                live.killed |= killed;
            }
        }
        Ok(())
    }

    /// Ends the process only if it is still stopping since `since`. A later run,
    /// a preparation and anything else is left alone.
    pub(super) fn kill_stopping(&self, since: SystemTime) -> Result<()> {
        let mut phase = self.lock();
        // The state changes with the phase under this lock.
        let same = matches!(&self.state.borrow().state,
            RunState::Stopping { since: asked, .. } if *asked == since);
        if same && let Phase::Live(live) = &mut *phase {
            let killed = live.process.kill().map_err(process_error)?;
            live.killed |= killed;
        }
        Ok(())
    }

    /// Passes on a line without line breaks, to the run `of` if one is named, and
    /// with `only_running` to none that is starting or stopping.
    pub(super) fn send(&self, command: &str, of: Option<u64>, only_running: bool) -> Result<()> {
        let refused = |refused| match refused {
            Refused::Full => Error::CommandsWaiting(self.id.clone()),
            Refused::Closed => Error::ConsoleClosed(self.id.clone()),
        };
        let mut phase = self.lock();
        let live = match &mut *phase {
            // What was meant for one run is nothing to the next.
            Phase::Live(live)
                if !live.process.has_ended()
                    && of.is_none_or(|of| of == live.run)
                    // The state changes under the lock that is held here.
                    && (!only_running
                        || matches!(self.state.borrow().state, RunState::Running { .. })) =>
            {
                live
            }
            _ => return Err(Error::NotRunning(self.id.clone())),
        };
        let commands = live.commands.clone();
        // On the screen first, so that the answer comes after it.
        if let Some(stop) = StopCommand::of(command) {
            self.console.typed(command.to_string());
            self.ask_to_stop(live, stop).map_err(refused)?;
        } else {
            commands.room(command.len()).map_err(refused)?;
            self.console.typed(command.to_string());
            commands.push(command.to_string()).map_err(refused)?;
        }
        drop(phase);
        // Who goes by what the files show is only told whether it was taken in:
        // a write that fails after that may have reached the server.
        if only_running {
            return Ok(());
        }
        commands.settle(WRITE_WAIT).map_err(refused)
    }

    /// The number and the start time of the process of the run `of`. `None` once that
    /// is over.
    pub(super) fn process_of(&self, of: u64) -> Result<Option<(u32, u64)>> {
        match &*self.lock() {
            Phase::Live(live) if live.run == of && !live.process.has_ended() => {
                let started = live.process.started().map_err(process_error)?;
                Ok(Some((live.process.pid(), started)))
            }
            _ => Ok(None),
        }
    }

    /// Waits, no longer than `limit`, until all that was typed to the run `of` is on
    /// its way to the server, which then reads it even if this app ends. Also `true`
    /// once that run is over.
    pub(super) fn is_written(&self, of: u64, limit: Duration) -> bool {
        let commands = match &*self.lock() {
            Phase::Live(live) if live.run == of => live.commands.clone(),
            _ => return true,
        };
        commands.is_written(limit)
    }

    /// Tells the server to stop and notes it. After a `/stop`, which older servers
    /// do not know, a plain `stop` counts anew. If it cannot be told any more, that
    /// is overdue at once.
    ///
    /// Once the process has ended this changes nothing: how it ended is not to be
    /// taken for what was asked too late.
    fn ask_to_stop(&self, live: &mut Live, command: StopCommand) -> Result<(), Refused> {
        if live.process.has_ended() {
            return Ok(());
        }
        let told = live.commands.stop(command);
        let plain = command == StopCommand::Plain;
        if !live.told && (live.asked.is_none() || plain) {
            live.told = plain;
            live.asked = Some(Instant::now());
            self.set(
                RunState::Stopping {
                    since: SystemTime::now(),
                    overdue: told.is_err(),
                },
                Some(live.run),
            );
        } else if told.is_err() {
            self.set_overdue();
        }
        told
    }

    /// Says that a stop is overdue, if one was asked. The lock on the phase has to
    /// be held.
    fn set_overdue(&self) {
        let RunSnapshot { state, run, .. } = self.state.borrow().clone();
        if let RunState::Stopping {
            since,
            overdue: false,
        } = state
        {
            self.set(
                RunState::Stopping {
                    since,
                    overdue: true,
                },
                run,
            );
        }
    }

    /// Writes what is typed to the server until it has ended. If it closes its
    /// input before, a stop does not reach it, or may not have.
    fn write(&self, pipe: PipeWriter, process: &Arc<Process>, commands: &Commands) {
        if !commands.write_to(pipe) {
            return;
        }
        (self.shared.on_step)(Step::InputClosed);
        // One that is ending closes its input a moment before it has ended.
        if process.wait(Some(ENDING_WAIT)) {
            return;
        }
        let phase = self.lock();
        if is_of(&phase, process) {
            tracing::warn!(server = %self.id, "the server has closed its input");
            self.set_overdue();
        }
    }

    /// The lock on the phase has to be held.
    fn set(&self, state: RunState, run: Option<u64>) {
        self.publish(state, run, false, false);
    }

    /// `killed`: the run that has ended was ended by force. `asked`: it had been told
    /// to stop.
    fn publish(&self, state: RunState, run: Option<u64>, killed: bool, asked: bool) {
        self.state.send_modify(|snapshot| {
            *snapshot = RunSnapshot {
                state,
                run,
                last_run: run.or(snapshot.last_run),
                killed,
                asked,
            };
        });
        self.changed.notify_all();
    }

    /// The server is ready, if it is still this one and was starting.
    pub(super) fn ready(&self, process: &Arc<Process>) {
        if !self.is_starting(&self.lock(), process) {
            return;
        }
        // A server that is ready has written its settings files. So this is
        // noted also if it is told to stop or ends before the state can say
        // `Running`. It is written before the state says so, so that whoever
        // sees that can rely on it, and not under the lock, which writing would
        // hold up.
        (self.shared.on_step)(Step::Noting);
        if let Err(error) = self.shared.store.mark_settings_ready(&self.id) {
            let kind = match &error {
                Error::Io { source, .. } => Some(source.kind()),
                _ => None,
            };
            // The error itself can name the server's folder.
            tracing::warn!(server = %self.id, ?kind, "cannot note that the settings are ready");
        }
        let phase = self.lock();
        if self.is_starting(&phase, process) {
            let run = self.state.borrow().run;
            self.set(
                RunState::Running {
                    since: SystemTime::now(),
                },
                run,
            );
        }
    }

    /// Whether the process is starting and, itself or by way of one it started,
    /// listens at `address`.
    pub(super) fn starts_at(&self, process: &Arc<Process>, address: SocketAddr) -> bool {
        // Asking Windows takes a while, which is not for the lock.
        self.is_starting_now(process) && process.listens_at(address)
    }

    /// Whether the process is starting at this moment.
    pub(super) fn is_starting_now(&self, process: &Arc<Process>) -> bool {
        self.is_starting(&self.lock(), process)
    }

    /// Looks whether a server that did not say that it is ready is, once it was
    /// `answered` at `address` or was not. It has to have been there (`starts_at`)
    /// before it was asked, and still has to be: another program there can be a
    /// server too, and can come and go in between.
    ///
    /// Listening comes before a world is loaded or made, which can take minutes, and
    /// only after it do servers answer. Those that never do are ready once they
    /// listen.
    pub(super) fn look_if_ready(
        &self,
        process: &Arc<Process>,
        address: SocketAddr,
        answered: bool,
    ) {
        if (answered || !self.meter.answers()) && self.starts_at(process, address) {
            self.ready(process);
        }
    }

    fn is_starting(&self, phase: &Phase, process: &Arc<Process>) -> bool {
        matches!(self.state.borrow().state, RunState::Starting { .. }) && is_of(phase, process)
    }

    /// Reads one of the server's streams to its end.
    fn read(&self, mut pipe: impl Read, process: &Arc<Process>, over: &AtomicBool) {
        let mut buffer = vec![0u8; 32 * 1024];
        let mut lines = Lines::new(MAX_LINE);
        let mut on = |line: String| {
            let event = event_of(&line);
            self.console.printed(line);
            match event {
                Some(LogEvent::Ready) => self.ready(process),
                Some(event) => self.meter.heard(process, event),
                None => {}
            }
        };
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                // From a program the server left behind.
                Ok(_) if over.load(Ordering::SeqCst) => break,
                Ok(read) => lines.feed(&buffer[..read], &mut on),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                // Broken off by `end_io`, or a broken pipe, which just ends what
                // there is to read.
                Err(_) => break,
            }
        }
        lines.finish(&mut on);
    }

    /// Does what depends on time until the process has ended: looks at the port
    /// while the server is starting, says when stopping takes too long, and records
    /// the process if that did not work at first.
    fn keep_time(&self, process: &Arc<Process>, address: Option<SocketAddr>) {
        let mut next_look = Instant::now();
        let mut next_write = Instant::now() + RECORD_POLL;
        let mut phase = self.lock();
        while let Phase::Live(live) = &*phase
            && Arc::ptr_eq(&live.process, process)
        {
            let now = Instant::now();
            // When the next thing is to be done, if any.
            let mut next: Option<Instant> = None;
            let mut wake_at = |at: Instant| next = Some(next.map_or(at, |next| next.min(at)));
            if !live.recorded {
                if now >= next_write {
                    drop(phase);
                    let recorded = self.shared.records.save().is_ok();
                    next_write = Instant::now() + RECORD_POLL;
                    phase = self.lock();
                    if let Phase::Live(live) = &mut *phase
                        && Arc::ptr_eq(&live.process, process)
                    {
                        live.recorded = recorded;
                    }
                    continue;
                }
                wake_at(next_write);
            }
            let state = self.state.borrow().state.clone();
            match (state, live.asked, address) {
                (RunState::Starting { .. }, _, Some(address)) => {
                    if now >= next_look {
                        drop(phase);
                        let listens = self.starts_at(process, address);
                        if listens {
                            let answered =
                                self.meter.answers() && surely_answers(self, process, address);
                            self.look_if_ready(process, address, answered);
                        }
                        next_look = Instant::now() + if listens { ANSWER_POLL } else { PORT_POLL };
                        phase = self.lock();
                        continue;
                    }
                    wake_at(next_look);
                }
                (
                    RunState::Stopping {
                        since,
                        overdue: false,
                    },
                    Some(asked),
                    _,
                ) => {
                    let end = asked + self.shared.stop_limit;
                    if now >= end {
                        tracing::warn!(server = %self.id, "stopping takes long");
                        self.set(
                            RunState::Stopping {
                                since,
                                overdue: true,
                            },
                            Some(live.run),
                        );
                    } else {
                        wake_at(end);
                    }
                }
                _ => {}
            }
            phase = match next {
                Some(next) => {
                    let sleep = next.saturating_duration_since(Instant::now());
                    let woken = self.changed.wait_timeout(phase, sleep);
                    woken.unwrap_or_else(PoisonError::into_inner).0
                }
                None => self
                    .changed
                    .wait(phase)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    /// Waits for the process to end and says how it did.
    fn see_off(&self, process: &Arc<Process>, last: Ending) {
        while !process.wait(None) {
            // Windows did not wait. It has not ended for that.
            std::thread::sleep(PORT_POLL);
        }
        (self.shared.on_step)(Step::Ended);
        // Nothing is ever sent: this ends when both readers have let go.
        let _ = last.drained.recv_timeout(DRAIN_LIMIT);
        last.over.store(true, Ordering::SeqCst);
        last.commands.end();
        for thread in &last.threads {
            end_io(thread);
        }
        let code = process.exit_code();
        let report = newest_report(&last.dir, last.after);

        let mut phase = self.lock();
        if !is_of(&phase, process) {
            return;
        }
        let Phase::Live(live) = std::mem::replace(&mut *phase, Phase::Idle) else {
            return;
        };
        if let Some(record) = &live.record {
            self.shared.records.remove(record);
        }
        let in_order = match &self.state.borrow().state {
            RunState::Stopping { .. } => code == Some(0),
            // Someone in the game may have stopped it. After a crash it can also
            // end with 0, but leaves a report.
            RunState::Running { .. } => code == Some(0) && report.is_none(),
            _ => false,
        };
        let asked = matches!(self.state.borrow().state, RunState::Stopping { .. });
        tracing::info!(server = %self.id, code, killed = live.killed, "server ended");
        let (ended, killed) = (live.ended.clone(), live.killed);
        // First of all, so that whoever sees the new state can start it again.
        self.shared.release(&self.id);
        drop(live);
        let is_bad = !in_order || killed;
        self.shared.ends.set(&self.id, is_bad.then_some(End::Bad));
        let in_order = in_order || killed;
        // Before the state says so, so that whoever sees that sees no one there.
        self.meter.end(process, !in_order);
        let state = if in_order {
            RunState::Stopped
        } else {
            RunState::Crashed { code, report }
        };
        self.publish(state, None, killed, asked);
        drop(phase);
        ended.cancel();
    }

    fn lock(&self) -> MutexGuard<'_, Phase> {
        lock(&self.phase)
    }
}

/// What is needed once a server has ended.
struct Ending {
    /// Breaks off when all it printed has been read.
    drained: mpsc::Receiver<()>,
    /// Tells the readers that what still comes is not from the server.
    over: Arc<AtomicBool>,
    commands: Arc<Commands>,
    /// Those that read and write the pipes.
    threads: Vec<JoinHandle<()>>,
    dir: PathBuf,
    /// When it was started.
    after: SystemTime,
}

/// A server that is about to be started, and is so for everyone from the moment
/// this is made. Dropping it makes the server idle again,
/// unless it was launched.
pub(super) struct Preparation {
    slot: Arc<Slot>,
    /// What keeps the server, once the store gave it.
    reservation: Option<Reservation<Arc<Store>>>,
    launched: bool,
    /// Cancelled by stopping or killing the server.
    pub(super) cancel: CancellationToken,
    over: CancellationToken,
}

impl Preparation {
    /// Fails if the server runs or is about to.
    pub(super) fn new(slot: Arc<Slot>) -> Result<Preparation> {
        let (cancel, over) = (CancellationToken::new(), CancellationToken::new());
        let mut phase = slot.lock();
        if !matches!(*phase, Phase::Idle) {
            return Err(Error::AlreadyRunning(slot.id.clone()));
        }
        *phase = Phase::Preparing {
            cancel: cancel.clone(),
            over: over.clone(),
        };
        drop(phase);
        Ok(Preparation {
            slot,
            reservation: None,
            launched: false,
            cancel,
            over,
        })
    }

    /// Asks the store for the server and keeps it until it has ended.
    pub(super) fn reserve(&mut self, store: &Arc<Store>) -> Result<Server> {
        let (server, reservation) = store.reserve_run(&self.slot.id)?;
        self.reservation = Some(reservation);
        Ok(server)
    }

    /// Starts the server's process, which `command` describes, in `dir`, where its
    /// settings are these. `net` hears of its network.
    pub(super) fn launch(
        &mut self,
        mut command: Command,
        dir: &Path,
        settings: AtStart,
        net: Result<NetAgent, NoNet>,
        ignore_low_memory: bool,
    ) -> Result<()> {
        let slot = &self.slot;
        let id = &slot.id;
        let ended = CancellationToken::new();
        let commands = Arc::new(Commands::default());
        let over = Arc::new(AtomicBool::new(false));
        let (reading, drained) = mpsc::channel::<()>();

        // All that can fail comes before the process, which nothing here may end.
        // These pipes are read and written without `OVERLAPPED`, so that it can be
        // broken off.
        let (stdin, keyboard) = std::io::pipe().map_err(process_error)?;
        let (screen, stdout) = std::io::pipe().map_err(process_error)?;
        let (errors, stderr) = std::io::pipe().map_err(process_error)?;
        // Without a job: the server goes on, and can save, if this app dies.
        command
            .current_dir(dir)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr);
        let typed = commands.clone();
        let writer = slot.clone();
        let (writer, writing) = waiting(id, move |(pipe, process): (PipeWriter, _)| {
            writer.write(pipe, &process, &typed);
        })?;
        let read = |reading: mpsc::Sender<()>| {
            let (slot, over) = (slot.clone(), over.clone());
            waiting(id, move |(pipe, process): (PipeReader, _)| {
                slot.read(pipe, &process, &over);
                drop(reading);
            })
        };
        let (out, reading_out) = read(reading.clone())?;
        let (err, reading_err) = read(reading)?;
        let (timer, address) = (slot.clone(), settings.address);
        let (timer, _) = waiting(id, move |process| timer.keep_time(&process, address))?;
        let watcher = slot.clone();
        let (watcher, _) = waiting(id, move |(process, last)| watcher.see_off(&process, last))?;
        // No server runs that a later start of the app could not find.
        slot.shared.records.save()?;

        (slot.shared.on_step)(Step::Launching);
        let mut phase = slot.lock();
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        slot.console.begin();
        let now = SystemTime::now();
        let child = command.spawn().map_err(process_error)?;
        // With it go our copies of the server's ends of the pipes.
        drop(command);

        let process = Arc::new(Process::from(child));
        // Until it has ended in order: the app, or Windows, may be gone by then.
        slot.shared.ends.set(id, Some(End::Unseen));
        let record = Record::of(id, dir, &settings.world, &process);
        let record = record.inspect_err(|error| {
            // Does not happen with the handle of a process of our own.
            tracing::warn!(server = %id, kind = %error.kind(), "cannot record a server");
        });
        let record = record.ok();
        let mut recorded = true;
        if let Some(record) = &record
            && let Err(error) = slot.shared.records.add(record.clone())
        {
            warn(&error, "cannot record a server yet");
            recorded = false;
        }
        // Its folder is not to go from now on. That it is this one's takes writing, for
        // which the lock is not held.
        let folder = net.as_ref().ok().and_then(NetAgent::folder);
        if let Some(folder) = &folder {
            folder.is_taken();
        }
        let owner = process.clone();
        // Before anything it prints is read.
        let run = slot.meter.begin(&process, dir, settings, net);
        *lock(&slot.low_memory_run) = ignore_low_memory.then_some(run);
        // The threads are there and wait, so none of these can be refused.
        let _ = writer.send((keyboard, process.clone()));
        let _ = out.send((screen, process.clone()));
        let _ = err.send((errors, process.clone()));
        let _ = timer.send(process.clone());
        let last = Ending {
            drained,
            over,
            commands: commands.clone(),
            threads: vec![reading_out, reading_err, writing],
            dir: dir.to_path_buf(),
            after: record.as_ref().map_or(now, |record| time(record.started)),
        };
        let _ = watcher.send((process.clone(), last));
        tracing::info!(server = %id, "server started");
        *phase = Phase::Live(Live {
            run,
            process,
            record,
            recorded,
            commands,
            ended,
            asked: None,
            told: false,
            killed: false,
            ignore_low_memory,
            _reservation: self.reservation.take(),
        });
        self.launched = true;
        slot.set(
            RunState::Starting {
                since: SystemTime::now(),
            },
            Some(run),
        );
        drop(phase);
        if let Some(folder) = folder {
            folder.belongs_to(&owner);
        }
        // Not before: a thread that sees no process yet may end again.
        look_after(slot);
        Ok(())
    }
}

impl Drop for Preparation {
    fn drop(&mut self) {
        if !self.launched {
            let mut phase = self.slot.lock();
            self.slot.shared.release(&self.slot.id);
            drop(self.reservation.take());
            *phase = Phase::Idle;
            // One that was left is still there, whoever gave up starting it.
            let left = is_left(&self.slot.state.borrow().state);
            if self.cancel.is_cancelled() && !left {
                self.slot.set(RunState::Stopped, None);
            }
        }
        self.over.cancel();
    }
}

/// Starts a thread that waits for what it is to work on. It ends if that never
/// comes.
fn waiting<T: Send + 'static>(
    id: &str,
    work: impl FnOnce(T) + Send + 'static,
) -> Result<(mpsc::Sender<T>, JoinHandle<()>)> {
    let (give, take) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name(format!("server {id}"))
        .spawn(move || {
            if let Ok(what) = take.recv() {
                work(what);
            }
        })
        .map_err(process_error)?;
    Ok((give, thread))
}

/// Whether the state says that a server was or may have been left running.
fn is_left(state: &RunState) -> bool {
    matches!(state, RunState::Left { .. } | RunState::Unknown)
}

fn is_of(phase: &Phase, process: &Arc<Process>) -> bool {
    matches!(phase, Phase::Live(live) if Arc::ptr_eq(&live.process, process))
}

/// Ends a thread that may be held up by a pipe someone else keeps open. What it
/// works on has to be marked as over.
fn end_io(thread: &JoinHandle<()>) {
    let start = Instant::now();
    while !thread.is_finished() {
        if start.elapsed() > END_LIMIT {
            tracing::warn!("a thread of a server that ended does not end");
            break;
        }
        // It may be between two reads just now, so once need not be enough.
        // SAFETY: the handle is open.
        unsafe { CancelSynchronousIo(thread.as_raw_handle()) };
        std::thread::sleep(END_POLL);
    }
}

/// The crash report written last, if that was after `after`.
fn newest_report(dir: &Path, after: SystemTime) -> Option<PathBuf> {
    std::fs::read_dir(dir.join("crash-reports"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "txt"))
        .filter_map(|path| {
            let found = std::fs::symlink_metadata(&path).ok()?;
            let written = found.modified().ok()?;
            (found.is_file() && written >= after).then_some((written, path))
        })
        .max()
        .map(|(_, path)| path)
}

/// Without the folder, which can hold the user's name.
fn process_error(source: io::Error) -> Error {
    Error::Io {
        path: PathBuf::from("java.exe"),
        source,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // What is guarded is changed in one step, so a panic leaves it whole.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
