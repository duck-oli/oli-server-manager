//! One server's place in the supervisor: its state, its console and, while it
//! runs, the process and the threads that watch it.
//!
//! They are threads and not tasks of the runtime: they stay with the server
//! whatever becomes of the call that started it, and the end of the runtime does
//! not wait for a server to print something.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::RunState;
use super::console::{Console, is_ready};
use super::process::{Process, Record, Records, time};
use crate::output::Lines;
use crate::store::{Reservation, Store};
use crate::{Error, Result};

/// Longest line of the console that is kept, in bytes.
const MAX_LINE: usize = 16 * 1024;
/// How often the port of a server that is starting is tried, and for how long.
const PORT_POLL: Duration = Duration::from_millis(500);
const PORT_LIMIT: Duration = Duration::from_secs(1);
/// How long the last lines of a server that ended are waited for. Only a program
/// it left behind can keep them from ending.
const DRAIN_LIMIT: Duration = Duration::from_secs(2);

/// What the servers of one supervisor have in common.
pub(super) struct Shared {
    pub(super) records: Records,
    pub(super) stop_limit: Duration,
    /// Where it is noted that a server has run.
    store: Arc<Store>,
    /// Where each server that runs or is about to listens, by id.
    claims: Mutex<HashMap<String, Claim>>,
}

pub(super) struct Claim {
    /// The server's name.
    pub(super) name: String,
    pub(super) address: SocketAddr,
}

impl Shared {
    pub(super) fn new(records: Records, stop_limit: Duration, store: Arc<Store>) -> Shared {
        Shared {
            records,
            stop_limit,
            store,
            claims: Mutex::default(),
        }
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

struct Live {
    process: Arc<Process>,
    record: Option<Record>,
    commands: mpsc::Sender<String>,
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
    id: String,
    shared: Arc<Shared>,
    phase: Mutex<Phase>,
    /// Woken when the phase or the state changes.
    changed: Condvar,
    state: watch::Sender<RunState>,
    pub(super) console: Console,
}

impl Slot {
    pub(super) fn new(id: &str, shared: Arc<Shared>) -> Slot {
        Slot {
            id: id.to_string(),
            shared,
            phase: Mutex::new(Phase::Idle),
            changed: Condvar::new(),
            state: watch::Sender::new(RunState::Stopped),
            console: Console::new(),
        }
    }

    pub(super) fn state(&self) -> watch::Receiver<RunState> {
        self.state.subscribe()
    }

    /// Whether it has a process.
    pub(super) fn is_live(&self) -> bool {
        matches!(*self.lock(), Phase::Live(_))
    }

    /// Whether this is the process it has.
    pub(super) fn has(&self, record: &Record) -> bool {
        matches!(&*self.lock(), Phase::Live(live) if live.record.as_ref() == Some(record))
    }

    /// Whether it was started in spite of too little memory.
    pub(super) fn ignores_low_memory(&self) -> bool {
        matches!(&*self.lock(), Phase::Live(live) if live.ignore_low_memory)
    }

    /// Tells the server to stop, or gives up starting it, and waits until it has
    /// ended.
    pub(super) async fn stop(&self) {
        let over = match &mut *self.lock() {
            Phase::Idle => return,
            Phase::Preparing { cancel, over } => {
                cancel.cancel();
                over.clone()
            }
            Phase::Live(live) => {
                if self.ask_to_stop(live, true) {
                    // Fails only if it has ended.
                    let _ = live.commands.send("stop".to_string());
                }
                live.ended.clone()
            }
        };
        over.cancelled().await;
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

    /// Passes on a line without line breaks.
    pub(super) fn send(&self, command: &str) -> Result<()> {
        let mut phase = self.lock();
        let Phase::Live(live) = &mut *phase else {
            return Err(Error::NotRunning(self.id.clone()));
        };
        // First, so that the answer comes after it.
        self.console.typed(command.to_string());
        match command.trim() {
            "stop" => drop(self.ask_to_stop(live, true)),
            "/stop" => drop(self.ask_to_stop(live, false)),
            _ => {}
        }
        // Fails only if it has ended.
        let _ = live.commands.send(command.to_string());
        Ok(())
    }

    /// Notes that the server is to stop. `false` if that was so already. After a
    /// `/stop`, which older servers do not know, a plain `stop` counts anew.
    fn ask_to_stop(&self, live: &mut Live, plain: bool) -> bool {
        if live.told || (live.asked.is_some() && !plain) {
            return false;
        }
        live.told = plain;
        live.asked = Some(Instant::now());
        self.set(RunState::Stopping {
            since: SystemTime::now(),
            overdue: false,
        });
        true
    }

    /// The lock on the phase has to be held.
    fn set(&self, state: RunState) {
        self.state.send_replace(state);
        self.changed.notify_all();
    }

    /// The server is ready, if it is still this one and was starting.
    fn ready(&self, process: &Arc<Process>) {
        if !self.is_starting(&self.lock(), process) {
            return;
        }
        // By now the server has written its settings files. Noted before the
        // state says it runs, so that whoever sees that can rely on it, and not
        // under the lock, which writing would hold up.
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
            self.set(RunState::Running {
                since: SystemTime::now(),
            });
        }
    }

    fn is_starting(&self, phase: &Phase, process: &Arc<Process>) -> bool {
        matches!(*self.state.borrow(), RunState::Starting { .. }) && is_of(phase, process)
    }

    /// Reads one of the server's streams to its end.
    fn read(&self, mut pipe: impl Read, process: &Arc<Process>, ended: &CancellationToken) {
        let mut buffer = vec![0u8; 32 * 1024];
        let mut lines = Lines::new(MAX_LINE);
        let mut on = |line: String| {
            let ready = is_ready(&line);
            self.console.printed(line);
            if ready {
                self.ready(process);
            }
        };
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                // From a program the server left behind.
                Ok(_) if ended.is_cancelled() => return,
                Ok(read) => lines.feed(&buffer[..read], &mut on),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                // A broken pipe just ends what there is to read.
                Err(_) => break,
            }
        }
        lines.finish(&mut on);
    }

    /// Does what depends on time until the process has ended: tries the port while
    /// the server is starting, and says when stopping takes too long.
    fn keep_time(&self, process: &Arc<Process>, address: Option<SocketAddr>) {
        let mut next_try = Instant::now();
        let mut phase = self.lock();
        while let Phase::Live(live) = &*phase
            && Arc::ptr_eq(&live.process, process)
        {
            let now = Instant::now();
            let state = self.state.borrow().clone();
            let sleep = match (state, live.asked, address) {
                (RunState::Starting { .. }, _, Some(address)) => {
                    if now >= next_try {
                        drop(phase);
                        if answers(address) {
                            self.ready(process);
                        }
                        next_try = Instant::now() + PORT_POLL;
                        phase = self.lock();
                        continue;
                    }
                    Some(next_try - now)
                }
                (
                    RunState::Stopping {
                        since,
                        overdue: false,
                    },
                    Some(asked),
                    _,
                ) => {
                    let left = self.shared.stop_limit.saturating_sub(now - asked);
                    if left.is_zero() {
                        tracing::warn!(server = %self.id, "stopping takes long");
                        self.set(RunState::Stopping {
                            since,
                            overdue: true,
                        });
                    }
                    Some(left).filter(|left| !left.is_zero())
                }
                _ => None,
            };
            phase = match sleep {
                Some(sleep) => {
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
    fn see_off(&self, process: &Arc<Process>, last: &Ending) {
        while !process.wait(None) {
            // Windows did not wait. It has not ended for that.
            std::thread::sleep(PORT_POLL);
        }
        // Nothing is ever sent: this ends when both readers have let go.
        let _ = last.drained.recv_timeout(DRAIN_LIMIT);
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
        let in_order = match &*self.state.borrow() {
            RunState::Stopping { .. } => code == Some(0),
            // Someone in the game may have stopped it. After a crash it can also
            // end with 0, but leaves a report.
            RunState::Running { .. } => code == Some(0) && report.is_none(),
            _ => false,
        };
        tracing::info!(server = %self.id, code, killed = live.killed, "server ended");
        let (ended, killed) = (live.ended.clone(), live.killed);
        // First of all, so that whoever sees the new state can start it again.
        self.shared.release(&self.id);
        drop(live);
        self.set(if in_order || killed {
            RunState::Stopped
        } else {
            RunState::Crashed { code, report }
        });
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
    dir: PathBuf,
    /// When it was started.
    after: SystemTime,
}

/// A server that is about to be started. Dropping it makes the server idle again,
/// unless it was launched.
pub(super) struct Preparation {
    slot: Arc<Slot>,
    reservation: Option<Reservation<Arc<Store>>>,
    /// Cancelled by stopping or killing the server.
    pub(super) cancel: CancellationToken,
    over: CancellationToken,
}

impl Preparation {
    pub(super) fn new(slot: Arc<Slot>, reservation: Reservation<Arc<Store>>) -> Preparation {
        let preparation = Preparation {
            slot,
            reservation: Some(reservation),
            cancel: CancellationToken::new(),
            over: CancellationToken::new(),
        };
        // The one before, if any, gave its reservation back under this lock.
        *preparation.slot.lock() = Phase::Preparing {
            cancel: preparation.cancel.clone(),
            over: preparation.over.clone(),
        };
        preparation
    }

    /// Starts the server's process, which `command` describes, in `dir`. It will
    /// listen at `address`.
    pub(super) fn launch(
        &mut self,
        mut command: Command,
        dir: &Path,
        address: Option<SocketAddr>,
        ignore_low_memory: bool,
    ) -> Result<()> {
        let slot = &self.slot;
        let id = &slot.id;
        let ended = CancellationToken::new();
        let (commands, typed) = mpsc::channel();
        let (reading, drained) = mpsc::channel::<()>();

        // All that can fail comes before the process, which nothing here may end.
        let writer = waiting(id, move |stdin| pass_on(stdin, &typed))?;
        let read = |reading: mpsc::Sender<()>| {
            let (slot, ended) = (slot.clone(), ended.clone());
            waiting(id, move |(pipe, process): (Box<dyn Read + Send>, _)| {
                slot.read(pipe, &process, &ended);
                drop(reading);
            })
        };
        let out = read(reading.clone())?;
        let err = read(reading)?;
        let timer = slot.clone();
        let timer = waiting(id, move |process| timer.keep_time(&process, address))?;
        let watcher = slot.clone();
        let watcher = waiting(id, move |(process, last)| watcher.see_off(&process, &last))?;

        // Without a job: the server goes on, and can save, if this app dies.
        command
            .current_dir(dir)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut phase = slot.lock();
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        slot.console.begin();
        let now = SystemTime::now();
        let mut child = command.spawn().map_err(process_error)?;

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let process = Arc::new(Process::from(child));
        let record = match Record::of(id, &process) {
            Ok(record) => {
                slot.shared.records.add(record.clone());
                Some(record)
            }
            Err(error) => {
                tracing::warn!(server = %id, kind = %error.kind(), "cannot record a server");
                None
            }
        };
        // The threads are there and wait, so none of these can be refused.
        if let Some(stdin) = stdin {
            let _ = writer.send(stdin);
        }
        if let Some(pipe) = stdout {
            let _ = out.send((Box::new(pipe), process.clone()));
        }
        if let Some(pipe) = stderr {
            let _ = err.send((Box::new(pipe), process.clone()));
        }
        let _ = timer.send(process.clone());
        let last = Ending {
            drained,
            dir: dir.to_path_buf(),
            after: record.as_ref().map_or(now, |record| time(record.started)),
        };
        let _ = watcher.send((process.clone(), last));
        tracing::info!(server = %id, "server started");
        *phase = Phase::Live(Live {
            process,
            record,
            commands,
            ended,
            asked: None,
            told: false,
            killed: false,
            ignore_low_memory,
            _reservation: self.reservation.take(),
        });
        slot.set(RunState::Starting {
            since: SystemTime::now(),
        });
        Ok(())
    }
}

impl Drop for Preparation {
    fn drop(&mut self) {
        // Not there any more if the server was launched.
        if let Some(reservation) = self.reservation.take() {
            let mut phase = self.slot.lock();
            self.slot.shared.release(&self.slot.id);
            drop(reservation);
            *phase = Phase::Idle;
            if self.cancel.is_cancelled() {
                self.slot.set(RunState::Stopped);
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
) -> Result<mpsc::Sender<T>> {
    let (give, take) = mpsc::channel();
    std::thread::Builder::new()
        .name(format!("server {id}"))
        .spawn(move || {
            if let Ok(what) = take.recv() {
                work(what);
            }
        })
        .map_err(process_error)?;
    Ok(give)
}

/// Writes what is typed to the server until it has ended.
fn pass_on(mut stdin: ChildStdin, typed: &mpsc::Receiver<String>) {
    for mut line in typed {
        line.push('\n');
        if stdin.write_all(line.as_bytes()).is_err() {
            break;
        }
    }
}

fn is_of(phase: &Phase, process: &Arc<Process>) -> bool {
    matches!(phase, Phase::Live(live) if Arc::ptr_eq(&live.process, process))
}

/// Whether something listens at the port of a server.
fn answers(address: SocketAddr) -> bool {
    let ip = match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    TcpStream::connect_timeout(&(ip, address.port()).into(), PORT_LIMIT).is_ok()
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
