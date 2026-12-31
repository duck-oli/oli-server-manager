//! Running servers: starting, stopping and watching them.
//!
//! No server is ever ended by the app on its own. Only `kill`, `kill_stopping` and
//! `kill_orphan` do that, and what they end is the process that was meant.

mod args;
mod asks;
mod commands;
mod console;
mod counter;
mod ends;
mod log;
mod meter;
mod net;
mod preflight;
mod process;
pub(crate) mod record;
mod slot;

use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use futures_util::future::join_all;
use tokio::sync::{OwnedMutexGuard, broadcast, watch};
use tokio_util::sync::CancellationToken;

use crate::config::{self, Change, ConfigFile, Document};
use crate::files::runs_elsewhere;
use crate::install::{Log4jFix, log4j_fix, write_log4j_file};
use crate::java::{JavaNeed, own_environment, resolve};
use crate::metrics::{self, Overview};
use crate::model::{JAVA_OWN_MB, JavaChoice, Server, ServerKind};
use crate::net_agent::{NetAgent, NoNet};
use crate::people::live::Watched;
use crate::ping::{self, Players};
use crate::store::{Listed, Pace};
use crate::{CoreCtx, Error, Result};

use ends::Ends;
use preflight::{AtStart, Inspected, inspect, is_free, next_listening};
pub(crate) use preflight::{DEFAULT_PORT, can_start_in, listed_port, named_port};
use process::{GiveUp, Record, time, warn};
use slot::{Claim, Has, Preparation, Shared, Slot};

use args::fits_windows;
pub(crate) use args::{arg_files, base_options, launch_args};
pub use args::{command_line, split_args, validate_jvm_operands};
pub use console::ConsoleLine;
pub(crate) use log::is_name;
pub use log::{Level, LogEvent, decode_line, event_of, level_of, message_of};
pub use preflight::Problem;
pub use process::{Holders, ProcessId};
pub(crate) use process::{Process, Records, listeners, program_name, program_path, udp_sockets};

const STOP_LIMIT: Duration = Duration::from_secs(60);
const LOOK_INTERVAL: Duration = Duration::from_secs(10);
/// How long after one look at what a server uses the next one comes.
pub type PaceInterval = dyn Fn(Pace) -> Duration + Send + Sync;
const COUNT_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// How long the files of a running server are given to show what a command did.
const COMMAND_LIMIT: Duration = Duration::from_secs(5);
/// How long one that gave nothing in that time is still watched for what it may
/// give to the wrong one.
const LATE_LIMIT: Duration = Duration::from_secs(60);
/// How long a process that was ended from outside is waited for.
const KILL_LIMIT: Duration = Duration::from_secs(5);
/// How long the last lines of a record are waited for.
const LAST_TRY: Duration = Duration::from_secs(5);
/// How soon it is tried again to find out what an earlier run of the app left.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
/// How often what there was no thread for is looked at without one.
const WITHOUT_THREAD: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    Stopped,
    /// The process runs, but no one can join yet.
    Starting {
        since: SystemTime,
    },
    Running {
        since: SystemTime,
    },
    Stopping {
        since: SystemTime,
        /// It takes longer than it should, or nothing can be typed to the server
        /// any more. It is left to go on, and the user may `kill` it.
        overdue: bool,
    },
    Crashed {
        code: Option<i32>,
        /// What the server wrote about it, for the screen only: the path can hold
        /// the user's name.
        report: Option<PathBuf>,
    },
    /// An earlier run of the app started it and it still runs, with no way to talk to
    /// it. It ends by itself, from outside or with `kill_orphan`, and then this
    /// turns into `Stopped`. Until then nothing is done with it that a running
    /// server forbids.
    Left {
        since: SystemTime,
    },
    /// Whether it is `Left` could not be found out yet. This is so only at the
    /// start of the app.
    Unknown,
}

impl RunState {
    /// Whether it is known that nothing of the server runs.
    pub fn is_off(&self) -> bool {
        matches!(self, RunState::Stopped | RunState::Crashed { .. })
    }

    /// Whether this app runs the server: it is told to stop and waited for when the
    /// app ends. One that was left is not.
    pub fn is_ours(&self) -> bool {
        !self.is_off() && !matches!(self, RunState::Left { .. } | RunState::Unknown)
    }
}

/// A server's state and the run it describes, published together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSnapshot {
    pub state: RunState,
    /// Increases with each process start. `None` when the state is stopped or crashed.
    pub run: Option<u64>,
    /// The latest process start, even after the process has ended.
    pub last_run: Option<u64>,
    /// Whether that run was ended by force, with `kill` or `kill_stopping`: it
    /// is `Stopped` like one that ended by itself, but did not save its world.
    pub killed: bool,
    /// Whether that run had been told to stop before it ended: it can be `Crashed`
    /// all the same, by the code it ended with.
    pub asked: bool,
}

impl RunSnapshot {
    pub const STOPPED: Self = Self {
        state: RunState::Stopped,
        run: None,
        last_run: None,
        killed: false,
        asked: false,
    };
}

/// What a server runs with now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunsWith {
    /// It is off.
    Nothing,
    /// This program, whatever its settings say by now.
    Program(PathBuf),
    /// It is being prepared for its start, or runs, and it cannot be told with what.
    Unsure,
}

/// Why a server was not started. Its state stays as it was.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// What the user can do something about, all of it at once.
    #[error("the server cannot be started as it is")]
    Problems(Vec<Problem>),
    #[error(transparent)]
    Other(#[from] Error),
}

/// A server that an earlier run of the app started and that still runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Orphan {
    pub server_id: String,
    pub pid: u32,
    pub started: SystemTime,
}

/// Tells what may still be written on the drive of a folder, `None` if that cannot
/// be told.
pub type FreeDisk = dyn Fn(&Path) -> Option<u64> + Send + Sync;

/// What tests replace.
#[derive(Clone)]
pub struct Options {
    /// After how long a server that is to stop counts as overdue.
    pub stop_limit: Duration,
    /// The free memory of the PC in MB, `None` if it cannot be told.
    pub free_memory_mb: Arc<dyn Fn() -> Option<u32> + Send + Sync>,
    /// How often it is looked at what a server uses, at each pace the user can
    /// choose. One that no one looks at has that of `Pace::UNSEEN`.
    pub pace_interval: Arc<PaceInterval>,
    /// How often it is looked who is there, what room there is and whether a
    /// server that did not say so is ready, whatever the pace.
    pub look_interval: Duration,
    /// How often the folder of a server that runs is counted while its room is
    /// looked at, and how old a size may be for who comes to look.
    pub count_interval: Duration,
    /// How long the files of a running server are given to show what a command
    /// that changes its lists did.
    pub command_limit: Duration,
    /// How long after that the files are still watched for an operator or an
    /// entry of the whitelist that comes late with another number.
    pub late_limit: Duration,
    pub free_disk: Arc<FreeDisk>,
    /// The folder all users of the PC share, if there is one.
    pub program_data: Option<PathBuf>,
    /// How long a server is given to say who is there, with the time it takes to tell
    /// whose the answer is.
    pub answer_limit: Duration,
    /// Called at each step, which goes on when this returns.
    pub on_step: Arc<dyn Fn(Step) + Send + Sync>,
    /// Runs what waits for a server that was left on a thread of its own, or says why
    /// there is none.
    pub on_thread: Arc<OnThread>,
}

pub type OnThread = dyn Fn(Box<dyn FnOnce() + Send>) -> io::Result<()> + Send + Sync;

/// Moments at which something else can come between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// A start has begun and is about to ask for the server.
    Preparing,
    /// All is checked, and the process is about to be made.
    Launching,
    /// A process was found to be the orphan that is to be ended.
    OrphanFound,
    /// Writing to the server failed, and it may turn out to be ending.
    InputClosed,
    /// The process has ended, and the state does not say so yet.
    Ended,
    /// The folder of a server is about to be counted.
    Counting,
    /// A server is ready, which is about to be noted in its `server.json`.
    Noting,
    /// Windows is about to be asked whether a server that starts listens already.
    Looking,
    /// Who was asked who is there has answered, and Windows is about to be asked whose
    /// the answer is.
    Answered,
    /// All that followed of asking who is there is done, or nothing did.
    Asked,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            stop_limit: STOP_LIMIT,
            free_memory_mb: Arc::new(preflight::free_memory_mb),
            pace_interval: Arc::new(Pace::interval),
            look_interval: LOOK_INTERVAL,
            count_interval: COUNT_INTERVAL,
            command_limit: COMMAND_LIMIT,
            late_limit: LATE_LIMIT,
            free_disk: Arc::new(metrics::drive_free),
            program_data: std::env::var_os("ProgramData").map(PathBuf::from),
            answer_limit: ping::LIMIT,
            on_step: Arc::new(|_| {}),
            on_thread: Arc::new(|work| {
                let name = "servers left".to_string();
                std::thread::Builder::new().name(name).spawn(work)?;
                Ok(())
            }),
        }
    }
}

/// Starts the servers and watches them. Dropping it leaves them running.
///
/// One supervisor has all servers of the app, whose record it alone writes.
pub struct Supervisor {
    ctx: CoreCtx,
    shared: Arc<Shared>,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    /// The servers an earlier run of the app left that still run. `None` until that
    /// could be found out. Locked after `slots`, if both are.
    left: Mutex<Option<Vec<Record>>>,
    me: Weak<Supervisor>,
    on_thread: Arc<OnThread>,
    /// Told when this is dropped, so that nobody waits for what was left any more.
    give_up: Option<Arc<GiveUp>>,
    /// Does without a thread what there was none for.
    runtime: tokio::runtime::Handle,
    undone: Mutex<Undone>,
}

/// What there was no thread for.
#[derive(Default)]
struct Undone {
    /// Those that were left and nobody waits for.
    unfollowed: Vec<Record>,
    /// It is not known yet what was left, and nobody looks again.
    unread: bool,
    /// A task sees to this.
    driven: bool,
}

impl Supervisor {
    /// Only on tokio, or it panics: a task does what Windows has no thread for, and that
    /// there is none for it would else show only then.
    pub fn new(ctx: CoreCtx) -> Arc<Supervisor> {
        Supervisor::with_options(ctx, Options::default())
    }

    pub fn with_options(ctx: CoreCtx, options: Options) -> Arc<Supervisor> {
        let store = ctx.store.clone();
        let ends = Ends::open(ctx.paths.state.join("not-ended.json"));
        let on_thread = options.on_thread.clone();
        let give_up = GiveUp::new().inspect_err(|error| {
            tracing::warn!(kind = %error.kind(), "cannot be told to give up what was left");
        });
        let supervisor = Arc::new_cyclic(|me| Supervisor {
            ctx,
            shared: Arc::new(Shared::new(store, ends, options)),
            slots: Mutex::default(),
            left: Mutex::default(),
            me: me.clone(),
            on_thread,
            give_up: give_up.ok().map(Arc::new),
            runtime: tokio::runtime::Handle::current(),
            undone: Mutex::default(),
        });
        // Before anyone can ask for a server: a small file and a few processes.
        supervisor.look_until_read();
        supervisor
    }

    /// Finds what was left running, and tries that again until it could be told.
    fn look_until_read(&self) {
        if self.look_for_left() {
            return;
        }
        let later = self.me.clone();
        let looks = self.in_background(move || {
            loop {
                std::thread::sleep(LOOK_AGAIN);
                if later.upgrade().is_none_or(|later| later.look_for_left()) {
                    break;
                }
            }
        });
        if !looks {
            self.leave_undone(|undone| undone.unread = true);
        }
    }

    /// Runs `work` on a thread of its own. `false` if there is none.
    fn in_background(&self, work: impl FnOnce() + Send + 'static) -> bool {
        let runs = (self.on_thread)(Box::new(work)).inspect_err(|error| {
            tracing::warn!(kind = %error.kind(), "cannot follow the servers that were left");
        });
        runs.is_ok()
    }

    /// Finds the servers that were left running and follows them. `false` if that
    /// cannot be told now.
    fn look_for_left(&self) -> bool {
        let alive = match self.shared.records.alive() {
            Ok(alive) => alive,
            Err(error) => {
                warn(
                    &error,
                    "cannot read run.json, so what runs is not known yet",
                );
                return false;
            }
        };
        let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        *self.left() = Some(alive.clone());
        drop(slots);
        for record in alive {
            self.follow(record);
        }
        for (id, slot) in self.slots() {
            slot.set_left(self.first_state(&id));
        }
        true
    }

    /// Waits for the end of a server that was left, for as long as this is there.
    fn follow(&self, record: Record) {
        let (supervisor, give_up) = (self.me.clone(), self.give_up.clone());
        let followed = record.clone();
        let follows = self.in_background(move || {
            if !followed.ends(give_up.as_deref(), || supervisor.strong_count() > 0) {
                return;
            }
            if let Some(supervisor) = supervisor.upgrade() {
                tracing::info!(server = %followed.server_id, "a server that was left has ended");
                supervisor.left_ended(&followed);
            }
        });
        if !follows {
            self.leave_undone(|undone| undone.unfollowed.push(record));
        }
    }

    fn undone(&self) -> MutexGuard<'_, Undone> {
        self.undone.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes what there was no thread for. A task does it every few seconds, and has a
    /// thread do it as soon as there is one.
    fn leave_undone(&self, note: impl FnOnce(&mut Undone)) {
        let mut undone = self.undone();
        note(&mut undone);
        if std::mem::replace(&mut undone.driven, true) {
            return;
        }
        let supervisor = self.me.clone();
        self.runtime.spawn(async move {
            loop {
                tokio::time::sleep(WITHOUT_THREAD).await;
                if supervisor.upgrade().is_none_or(|it| it.catch_up()) {
                    break;
                }
            }
        });
    }

    /// Does what there was no thread for. `true` once nothing of it is left. It reads a
    /// small file on a thread of tokio, as Windows has no other to give it to just then.
    fn catch_up(&self) -> bool {
        let (again, unread) = {
            let mut undone = self.undone();
            let unread = std::mem::take(&mut undone.unread);
            (std::mem::take(&mut undone.unfollowed), unread)
        };
        if unread {
            self.look_until_read();
        }
        for record in again {
            match record.is_alive() {
                true => self.follow(record),
                false => self.left_ended(&record),
            }
        }
        let mut undone = self.undone();
        undone.driven = undone.unread || !undone.unfollowed.is_empty();
        !undone.driven
    }

    /// Takes a server that was left and has ended out of the books.
    fn left_ended(&self, record: &Record) {
        self.shared.records.remove(record);
        if let Some(left) = &mut *self.left() {
            left.retain(|other| other != record);
        }
        let id = &record.server_id;
        self.slot(id).set_left(self.first_state(id));
    }

    /// The state of a server this app has not started yet.
    fn first_state(&self, id: &str) -> RunState {
        let Some(left) = &*self.left() else {
            return RunState::Unknown;
        };
        let found = left.iter().find(|record| record.server_id == id);
        found.map_or(RunState::Stopped, |record| RunState::Left {
            since: time(record.started),
        })
    }

    fn left(&self) -> MutexGuard<'_, Option<Vec<Record>>> {
        self.left.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a server runs, is about to, or may do so for all that is known: also
    /// one that was left, by its id or by its folder. What a running server forbids
    /// is forbidden then.
    pub fn in_use(&self, server: &Server) -> bool {
        let id = &server.config.id;
        !self.state(id).borrow().state.is_off()
            || self.ctx.store.check_left(id, &server.dir).is_err()
    }

    /// What the process of a server runs, also of one that was left. One that is being
    /// prepared counts from the first moment on, before its state says so.
    pub fn runs_with(&self, server: &Server) -> RunsWith {
        let pid = match self.slot(&server.config.id).holds() {
            Has::Nothing if !self.in_use(server) => return RunsWith::Nothing,
            Has::Nothing => {
                let left = self.shared.records.alive().unwrap_or_default();
                let mut left = left.into_iter();
                left.find(|record| record.server_id == server.config.id)
                    .map(|record| record.pid)
            }
            Has::Preparation => None,
            Has::Process(pid) => Some(pid),
        };
        pid.and_then(program_path)
            .map_or(RunsWith::Unsure, RunsWith::Program)
    }

    /// Runs `work` on the folder of a server, which is neither started nor removed
    /// until that is done. `work` is told whether the server is in use.
    ///
    /// `seen` is how the server was when the user was asked about this: whether it was
    /// off, and its last run. If that is not so any more, this is
    /// [`Error::RunSince`] and `work` is not run.
    pub fn change_files<T>(
        &self,
        id: &str,
        seen: Option<(bool, Option<u64>)>,
        work: impl FnOnce(&Server, bool) -> Result<T>,
    ) -> Result<T> {
        // Not while something is exchanged in the folder, which waits for this.
        let kept = self.ctx.store.reserve_write(id)?;
        self.ctx.store.with_server(id, |server| {
            // One that is being prepared is kept for its run before it is `Starting`.
            let running = kept.running() || self.in_use(server);
            let last_run = self.state(id).borrow().last_run;
            if seen.is_some_and(|seen| seen != (!running, last_run)) {
                return Err(Error::RunSince(id.to_string()));
            }
            work(server, running)
        })
    }

    /// [`config::save`] for the listed server `id`. What says who may come in is
    /// not written while its world is open elsewhere.
    pub fn save_config(&self, id: &str, f: &ConfigFile, changes: &[Change]) -> Result<Document> {
        let of_access = config::changes_access(f, changes);
        self.write_settings(id, of_access, |dir| config::save(dir, f, changes))
    }

    /// [`config::save_raw`] in the same way.
    pub fn save_config_raw(
        &self,
        id: &str,
        f: &ConfigFile,
        original: &str,
        edited: &str,
    ) -> Result<Document> {
        let of_access = config::text_changes_access(f, original, edited);
        self.write_settings(id, of_access, |dir| {
            config::save_raw(dir, f, original, edited)
        })
    }

    fn write_settings<T>(
        &self,
        id: &str,
        of_access: bool,
        work: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        self.ctx.store.with_server_to_write(id, |server| {
            // One that another program runs keeps what it read at its start, and
            // writes its own over the files.
            if of_access && !self.in_use(server) && runs_elsewhere(&server.dir) {
                return Err(Error::RunsElsewhere(id.to_string()));
            }
            work(&server.dir)
        })
    }

    /// Starts a server unless something is in the way, and returns once it is
    /// `Starting`. That can take long: a Java that is missing is downloaded.
    /// Until then `stop` and `kill`, and dropping this, give the start up.
    pub async fn start(&self, id: &str, ignore_low_memory: bool) -> Result<(), StartError> {
        // First of all, so that a stop from now on finds something to stop.
        let mut preparation = Preparation::new(self.slot(id))?;
        (self.shared.on_step)(Step::Preparing);
        let server = preparation.reserve(&self.ctx.store)?;
        let cancel = preparation.cancel.clone();
        let (command, settings, net) = cancel
            .run_until_cancelled(self.prepare(&server, ignore_low_memory, &cancel))
            .await
            .ok_or(Error::Cancelled)??;
        // Much can have happened since it was read, such as the download of a Java.
        let _held = self.ctx.store.hold(&server)?;
        close_log4j(&server)?;
        preparation.launch(command, &server.dir, settings, net, ignore_low_memory)?;
        Ok(())
    }

    /// Tells a server to stop and returns when its process has ended, however long
    /// that takes. Letting go of this changes nothing for the server.
    ///
    /// A server that has closed its input cannot be told. This waits all the same,
    /// and the state is `overdue` at once: only `kill` helps then.
    pub async fn stop(&self, id: &str) -> Result<()> {
        self.slot(id).stop().await;
        Ok(())
    }

    /// [`Self::stop`] for whoever is to know what came of it, and of the run
    /// `of` alone, if one is named: `false`, with nothing touched, if another
    /// one is on or about to be. `stopping` is called as the server is told to
    /// stop, or its start given up: not where it is off, or told to stop by
    /// somebody else before.
    pub(crate) async fn stop_of(&self, id: &str, of: Option<u64>, stopping: impl FnOnce()) -> bool {
        self.slot(id).stop_of(of, stopping).await
    }

    /// Stops the run `of` of a server for whoever starts it again, and gives
    /// whether too little memory was accepted for it. `None`, with nothing
    /// touched, if there is nothing to start again: see `Slot::stop_to_restart`,
    /// which also says what `stopping` is told.
    pub async fn stop_to_restart(
        &self,
        id: &str,
        of: Option<u64>,
        stopping: impl FnOnce(bool),
    ) -> Option<bool> {
        self.slot(id).stop_to_restart(of, stopping).await
    }

    /// Stops a server, if it runs, and starts it. Too little memory that was
    /// accepted for the run before is accepted again.
    pub async fn restart(&self, id: &str) -> Result<(), StartError> {
        let slot = self.slot(id);
        let ignore_low_memory = slot.ignores_low_memory();
        slot.stop().await;
        self.start(id, ignore_low_memory).await
    }

    /// Whether the run a server has was started in spite of too little memory, for
    /// whoever stops it to start it again.
    pub fn ignores_low_memory(&self, id: &str) -> bool {
        self.slot(id).ignores_low_memory()
    }

    /// The same of the latest run a server had, also after it has ended, if that is
    /// `run`: for whoever starts it again after a crash.
    pub fn ignored_low_memory(&self, id: &str, run: u64) -> bool {
        self.slot(id).ignored_low_memory(run)
    }

    /// Ends a server at once, without letting it save. Its state changes as soon as
    /// the process is gone.
    pub fn kill(&self, id: &str) -> Result<()> {
        self.slot(id).kill()
    }

    /// Ends a server at once, but only if it is still stopping since `since`, as
    /// its state said when the user was asked. Anything else is left alone, and
    /// that is no error.
    pub fn kill_stopping(&self, id: &str, since: SystemTime) -> Result<()> {
        self.slot(id).kill_stopping(since)
    }

    /// Types one line into the console of a server. Fails if the server has closed
    /// its input, as far as that is known by now, or does not read it and too much
    /// waits already. A `stop` goes before what waits.
    pub fn send(&self, id: &str, command: &str) -> Result<()> {
        self.type_into(id, command, None, false)
    }

    /// `send` to one run of the server, as [`Self::state`] numbered it. Once that run is
    /// over this is refused as not running, and never reaches a later one.
    pub fn send_to(&self, id: &str, run: u64, command: &str) -> Result<()> {
        self.type_into(id, command, Some(run), false)
    }

    /// `send_to` a run that is running: refused as not running also while it is
    /// starting or stopping. `Ok` once the line is taken in, whether or not it
    /// can then be written.
    pub(crate) fn send_while_running(&self, id: &str, run: u64, command: &str) -> Result<()> {
        self.type_into(id, command, Some(run), true)
    }

    fn type_into(
        &self,
        id: &str,
        command: &str,
        run: Option<u64>,
        only_running: bool,
    ) -> Result<()> {
        if command.chars().any(char::is_control) {
            return Err(Error::BadValue {
                key: "command".to_string(),
                reason: "it has a line break or a control character",
            });
        }
        self.slot(id).send(command, run, only_running)
    }

    /// Waits until no one else is telling this server to change its lists, and
    /// keeps the others waiting until what this gives is let go.
    pub(crate) async fn turn(&self, id: &str) -> OwnedMutexGuard<Watched> {
        self.slot(id).telling.clone().lock_owned().await
    }

    /// Where a listed server is and what it is.
    pub(crate) fn folder_and_kind(&self, id: &str) -> Result<(PathBuf, ServerKind)> {
        let of = |server: &Server| Ok((server.dir.clone(), server.config.kind));
        self.ctx.store.with_server(id, of)
    }

    pub(crate) fn command_limit(&self) -> Duration {
        self.shared.command_limit
    }

    pub(crate) fn late_limit(&self) -> Duration {
        self.shared.late_limit
    }

    /// Who is on a server and how many can be, as far as is known. Unlike
    /// [`Supervisor::overview`] nothing more is looked at for this.
    pub fn players(&self, id: &str) -> Players {
        self.slot(id).meter.players()
    }

    /// The same as far as the server itself has told, by its log or an answer: `None`
    /// of one that has not, and of one that was not started by this run of the app.
    pub fn players_told(&self, id: &str) -> Option<Players> {
        self.slot(id).meter.players_told()
    }

    /// Those a running server has said in its log to be there.
    pub(crate) fn heard_there(&self, id: &str) -> Vec<String> {
        self.slot(id).meter.heard_there()
    }

    /// What a running server says of who is there, asked now. `None` if it does
    /// not say, also where another program has its port.
    pub(crate) async fn answer_of(&self, id: &str) -> Option<Players> {
        meter::answer_of(&self.slot(id)).await
    }

    /// How a server stands and which run it describes, now and from now on.
    ///
    /// What `borrow` gives must be let go before anything of the supervisor is
    /// called: a new state waits for it, and the calls about this server with it.
    pub fn state(&self, id: &str) -> watch::Receiver<RunSnapshot> {
        self.slot(id).state()
    }

    /// The last lines of a server's console, and those to come. Someone who does
    /// not keep up with them gets `Lagged` and can call this again.
    pub fn console(&self, id: &str) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>) {
        self.slot(id).console.read()
    }

    /// What a server uses, its last half hour, its room and who is there, now and from
    /// now on. Watchers are told only when something is different.
    ///
    /// The folder is counted for who looks at its room ([`Self::look_at_room`]) and
    /// after a [`Self::recount`]. Until that is done once its size is zero.
    ///
    /// As with `state`, what `borrow` gives must be let go before anything of the
    /// supervisor is called. What it changes waits for that too, such as reading
    /// what the server prints.
    ///
    /// A server that does not run is looked at as long as someone keeps what this
    /// gives, and one that is not listed not at all.
    pub fn overview(&self, id: &str) -> watch::Receiver<Overview> {
        meter::overview(&self.slot(id))
    }

    /// A backup of the server was made, whole or automatic.
    pub(crate) fn mark_backup(&self, id: &str, manual: bool) {
        self.slot(id).meter.backed_up(manual);
    }

    /// Whether the world of a server may be half written: its last run did not end in
    /// order, whatever was done with the server since, or has not ended.
    pub(crate) fn ended_badly(&self, id: &str) -> bool {
        self.shared.ends.is_bad(id)
    }

    /// The servers that are off by now and whose last run ended while no app was there
    /// to see it, until [`Self::end_is_known`].
    pub fn ended_unseen(&self) -> Vec<String> {
        let mut unseen = self.shared.ends.unseen();
        unseen.retain(|id| self.state(id).borrow().state.is_off());
        unseen
    }

    /// Whoever asked for `ended_unseen` has done what there was to do for it.
    pub fn end_is_known(&self, id: &str) {
        self.has_other_world(id, true);
    }

    /// Another world was put in the place of that of a server that is off.
    pub(crate) fn has_other_world(&self, id: &str, is_bad: bool) {
        self.slot(id).has_other_world(is_bad);
    }

    /// How often processor, memory and network of the server that is looked at are
    /// read.
    pub fn pace(&self) -> Pace {
        self.shared.pace()
    }

    /// Reads them this often from now on, also if it runs already. The settings of
    /// the app are what holds at the start.
    pub fn set_pace(&self, pace: Pace) {
        self.shared.set_pace(pace);
        // Those that wait for their next look see that it may be due now.
        for (_, slot) in self.slots() {
            slot.meter.wake_up();
        }
    }

    /// The user looks at this server from now on, or at none: at a page without one,
    /// or not at the app at all. It is read at the chosen pace, and at once if that is
    /// due by now; every other one that runs is read at `Pace::UNSEEN`.
    pub fn look_at(&self, id: Option<&str>) {
        if self.shared.look_at(id)
            && let Some(id) = id
        {
            self.slot(id).meter.wake_up();
        }
    }

    /// The user sees the room of this server from now on, or that of none: how large
    /// its folder is and what is left on its drive. Only for that are a folder
    /// counted and a drive asked, at once if what is known is old.
    ///
    /// Nothing is counted for one that nobody sees so, as on another page or with
    /// the window away. What was known last stays.
    pub fn look_at_room(&self, id: Option<&str>) {
        if self.shared.look_at_room(id)
            && let Some(id) = id
        {
            self.slot(id).meter.wake_up();
        }
    }

    /// A server was removed from the list. What was read of it goes too, and what
    /// it printed: whoever follows its console is told that it is over. If it is
    /// listed again, it begins with none.
    ///
    /// Its state and the count of its runs stay: they are followed by its id for
    /// as long as the app runs, and a run of a server that is listed again is
    /// told from the ones before by its number.
    pub fn removed(&self, id: &str) {
        let slot = self.slot(id);
        slot.meter.forget();
        slot.release_console();
    }

    /// Removes a server from the list by `unlist`, which may also take its folder
    /// away. Before that the last try of its record is waited for and what waits
    /// is given up: nothing is to write into a folder that goes.
    pub fn removing<T>(&self, id: &str, unlist: impl FnOnce() -> Result<T>) -> Result<T> {
        let record = self.slot(id).meter.record();
        record.give_up(Instant::now() + LAST_TRY);
        let done = unlist()?;
        self.removed(id);
        Ok(done)
    }

    /// The folder of a server is about to be looked at to be exchanged: the last
    /// try of its record is waited for. [`Error::InUse`] if a drive holds that
    /// for longer: it would write into what comes.
    pub(crate) fn settle_record(&self, id: &str) -> Result<()> {
        let record = self.slot(id).meter.record();
        match record.held_after(Instant::now() + LAST_TRY) {
            Some(name) => Err(Error::InUse { name }),
            None => Ok(()),
        }
    }

    /// The folder of a server has been exchanged: the lines of its record that
    /// waited for what it was are given up.
    pub(crate) fn forget_record(&self, id: &str) {
        self.slot(id).meter.record().forget();
    }

    /// Lets the folder of a server be counted again, after something in it was
    /// changed. Returns at once.
    pub fn recount(&self, id: &str) {
        counter::count(&self.slot(id));
    }

    /// The `level-name` a running server was started with, also one that was left.
    /// The settings can name another world by now. `None` if it does not run.
    pub fn world(&self, id: &str) -> Option<String> {
        self.slot(id).meter.world().or_else(|| {
            let left = self.left();
            let record = left.iter().flatten().find(|record| record.server_id == id);
            record?.world.clone()
        })
    }

    /// When someone was last on a server since this app has started it, which is now
    /// if someone is. `None` if nobody was seen there.
    pub fn seen_online(&self, id: &str) -> Option<SystemTime> {
        self.slot(id).meter.seen_online()
    }

    /// Whether `seen_online` can be relied on for a server that runs: it says who is
    /// there when it is asked, and has said so within the last three looks. An
    /// older answer says nothing of who came since.
    pub(crate) fn tells_who_is_there(&self, id: &str) -> bool {
        let within = 3 * self.shared.look_interval;
        self.slot(id).meter.tells_who_is_there(within)
    }

    /// The number and the start time of the process of this run, `None` once it is
    /// over.
    pub(crate) fn process_of(&self, id: &str, run: u64) -> Result<Option<(u32, u64)>> {
        self.slot(id).process_of(run)
    }

    /// Whether all that was typed to this run has reached it within `limit`, even if
    /// it has not read it yet, or the run is over. `send_to` does not wait for that.
    pub(crate) fn is_written(&self, id: &str, run: u64, limit: Duration) -> bool {
        self.slot(id).is_written(run, limit)
    }

    /// The port and the address a running server was told to listen at, or else
    /// those it would be started with now. With port 0 Windows picks one at each
    /// start. The address is that of every interface if the settings name none,
    /// and `None` if it cannot be told, as with a name: that is looked up at a start
    /// only.
    ///
    /// Reads files, unless the server runs.
    pub fn listening(&self, id: &str) -> Result<(u16, Option<IpAddr>)> {
        if let Some(listening) = self.slot(id).meter.listening() {
            return Ok(listening);
        }
        let server = self.ctx.store.servers().into_iter();
        let server = server
            .filter_map(|listed| match listed {
                Listed::Ok(server) if server.config.id == id => Some(server),
                _ => None,
            })
            .next()
            .ok_or_else(|| Error::UnknownServer(id.to_string()))?;
        next_listening(&server.dir)
    }

    /// The process of the run `run` of the server, to ask [`Holders`] about.
    /// `run` is `None` for a server that was left by an earlier run of the app.
    ///
    /// Reads a file for one that was left.
    pub fn process_of_server(&self, id: &str, run: Option<u64>) -> Option<ProcessId> {
        let (pid, started) = match run {
            Some(run) => self.slot(id).process_of(run).ok().flatten()?,
            None => {
                let left = self.shared.records.alive().unwrap_or_default();
                let record = left.into_iter().find(|record| record.server_id == id)?;
                (record.pid, record.started)
            }
        };
        Some(ProcessId { pid, started })
    }

    /// The ids of the servers that have a process, sorted.
    pub fn running(&self) -> Vec<String> {
        let live = self.slots().into_iter().filter(|(_, slot)| slot.is_live());
        let mut ids: Vec<String> = live.map(|(id, _)| id).collect();
        ids.sort();
        ids
    }

    /// Stops all servers side by side, also those that are about to be started,
    /// and returns when all have ended. None is killed.
    pub async fn stop_all(&self) {
        let slots = self.slots();
        join_all(slots.iter().map(|(_, slot)| slot.stop())).await;
    }

    /// The servers that were left running when the app went away without stopping
    /// them.
    pub fn orphans(&self) -> Vec<Orphan> {
        let left = self.shared.records.alive().unwrap_or_else(|error| {
            warn(
                &error,
                "cannot read run.json, so no server is known to be left",
            );
            Vec::new()
        });
        left.into_iter()
            .filter(|record| !self.watches(record.pid, record.started))
            .map(|record| Orphan {
                started: time(record.started),
                server_id: record.server_id,
                pid: record.pid,
            })
            .collect()
    }

    /// Ends the process of an orphan at once, without letting it save. If it has
    /// ended already nothing happens, whoever has its number now. One that is
    /// watched, or that `run.json` does not name like this, is refused.
    pub fn kill_orphan(&self, o: &Orphan) -> Result<()> {
        let failed = |source| Error::Io {
            path: PathBuf::from("java.exe"),
            source,
        };
        let Some(process) = Process::open(o.pid, true).map_err(failed)? else {
            return Ok(());
        };
        let started = process.started().map_err(failed)?;
        if time(started) != o.started || process.has_ended() {
            return Ok(());
        }
        (self.shared.on_step)(Step::OrphanFound);
        // The handle is open, so number and start time stay this process's.
        if self.watches(o.pid, started) {
            return Err(Error::AlreadyRunning(o.server_id.clone()));
        }
        let records = self.shared.records.alive();
        // One that ended since is not among them, and that is all that was wanted.
        if process.has_ended() {
            return Ok(());
        }
        let records = records?;
        let Some(record) = records
            .iter()
            .find(|record| record.is_process(o.pid, started) && record.server_id == o.server_id)
        else {
            return Err(Error::NotRunning(o.server_id.clone()));
        };
        process.kill().map_err(failed)?;
        if !process.wait(Some(KILL_LIMIT)) {
            return Err(failed(io::ErrorKind::TimedOut.into()));
        }
        tracing::info!(server = %o.server_id, "ended a server that was left running");
        self.left_ended(record);
        Ok(())
    }

    /// Whether some server here, whatever its id, has this process.
    fn watches(&self, pid: u32, started: u64) -> bool {
        let slots = self.slots();
        slots.iter().any(|(_, slot)| slot.has(pid, started))
    }

    /// All there are, so that none is waited for with the map locked.
    fn slots(&self) -> Vec<(String, Arc<Slot>)> {
        let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let slots = slots.iter();
        slots.map(|(id, slot)| (id.clone(), slot.clone())).collect()
    }

    fn slot(&self, id: &str) -> Arc<Slot> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(Slot::new(id, self.shared.clone(), self.first_state(id))))
            .clone()
    }

    /// Checks a server and gets its Java. Gives what starts it, the settings it
    /// starts with and what will hear of its network, if that can be measured.
    async fn prepare(
        &self,
        server: &Server,
        ignore_low_memory: bool,
        cancel: &CancellationToken,
    ) -> Result<(Command, AtStart, Result<NetAgent, NoNet>), StartError> {
        // Before all else: without its folders the app would put Java elsewhere.
        self.ctx.paths.present()?;
        let config = &server.config;
        if !can_start_in(&server.dir, &config.launch) {
            return Err(Error::PathTooLong(server.dir.clone()).into());
        }
        // What is wrong with it is told before anything is downloaded.
        command_line(config, None)?;
        let mut settings = self.check(server, ignore_low_memory).await?;

        let default = self.ctx.store.settings().java_vendor;
        let exe = match (
            &config.java,
            resolve(&config.java, default, config.java_major),
        ) {
            (JavaChoice::Custom { path }, _) => path.clone(),
            (_, vendor) => {
                let vendor = vendor.unwrap_or(default);
                let (java, major) = (&self.ctx.java, config.java_major);
                let http = &self.ctx.http;
                // One that does not run is got anew here, not after the server
                // has ended: that says nothing of its Java.
                let prepared = java
                    .prepare_to_run(http, vendor, major, JavaNeed::Run, cancel)
                    .await?;
                let java = java.fetch(http, &prepared, &|_, _| {}, cancel).await?;
                if prepared.downloads() {
                    // Much can have changed since.
                    settings = self.check(server, ignore_low_memory).await?;
                }
                java.exe
            }
        };
        let shared = self.shared.program_data.as_deref();
        let equipped = net::equip(&self.ctx.paths, shared, server, &exe).await;
        let (net, args) = match equipped {
            Ok((net, option)) => {
                let args = command_line(config, Some(&option))?;
                if fits_windows(&exe, &args) {
                    (Ok(net), args)
                } else {
                    (Err(NoNet::Options), command_line(config, None)?)
                }
            }
            Err(why) => (Err(why), command_line(config, None)?),
        };
        let mut command = Command::new(&exe);
        own_environment(&mut command, &exe);
        command.args(args);
        Ok((command, settings, net))
    }

    /// Finds everything that is in the way of a start, and keeps the port from the
    /// other servers. Gives the settings the server will start with.
    async fn check(&self, server: &Server, ignore_low_memory: bool) -> Result<AtStart, StartError> {
        let config = &server.config;
        let looked_at = server.clone();
        let inspected = tokio::task::spawn_blocking(move || inspect(&looked_at)).await;
        let Inspected {
            mut problems,
            settings,
        } = inspected.map_err(|error| Error::Io {
            path: PathBuf::new(),
            source: io::Error::other(error),
        })??;

        // A place that was noted before may not be the one it will use.
        self.shared.release(&config.id);
        if let Some(address) = settings.address {
            let port = address.port();
            let claim = Claim {
                name: config.name.clone(),
                address,
            };
            match self.shared.claim(&config.id, claim) {
                Err(server) => problems.push(Problem::PortUsedBy { port, server }),
                Ok(()) if !is_free(address) => problems.push(Problem::PortBusy { port }),
                Ok(()) => {}
            }
        }
        let need_mb = config.memory_mb.saturating_add(JAVA_OWN_MB);
        if !ignore_low_memory
            && let Some(free_mb) = (self.shared.free_memory_mb)()
            && free_mb < need_mb
        {
            problems.push(Problem::LowMemory { need_mb, free_mb });
        }
        if problems.is_empty() {
            Ok(settings)
        } else {
            Err(StartError::Problems(problems))
        }
    }
}

/// Writes what closes the hole in an old Log4j into the server's folder. Without it the
/// server would run with that open, so it is not started.
fn close_log4j(server: &Server) -> Result<(), StartError> {
    let Server { dir, config } = server;
    write_log4j_file(dir, config).map_err(|error| {
        warn(&error, "cannot write what closes the hole in Log4j");
        match log4j_fix(config.kind, &config.game) {
            Some(Log4jFix::ConfigFile { name, .. }) => {
                let file = name.to_string();
                StartError::Problems(vec![Problem::Log4jFile { file }])
            }
            _ => error.into(),
        }
    })
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        if let Some(give_up) = &self.give_up {
            give_up.tell();
        }
        let slots = self.slots.get_mut();
        let slots = slots.unwrap_or_else(PoisonError::into_inner);
        meter::close(&self.shared, slots.values());
    }
}
