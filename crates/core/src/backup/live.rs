//! Keeping a running server from saving while its world is copied.
//!
//! A server that is left like that loses all that is played from then on when it
//! crashes, and nobody sees it. So before it is told, it is written down, and that
//! goes away only once the server was told to save again or has ended.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::{self, error::TryRecvError};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::auto::locked;
use crate::paths::Paths;
use crate::run::{ConsoleLine, Level, Process, RunSnapshot, RunState, Supervisor, message_of};
use crate::store::{read_json, write_json};
use crate::{Error, Result};

/// How often it is looked whether something has come about.
pub(super) const POLL: Duration = Duration::from_millis(20);

/// What a server says once its world is on the disk: today, up to 1.12, and before
/// 1.7.
const SAVED: [&str; 3] = ["Saved the game", "Saved the world", "Save complete."];
/// What it says when it is ending, and then it writes to its world whatever it was
/// told.
const ENDING: [&str; 2] = ["Stopping the server", "Stopping server"];

/// A server that was told not to save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    server_id: String,
    pid: u32,
    /// As Windows counts.
    started: u64,
    /// How it stands, as far as this run of the app knows.
    #[serde(skip)]
    known: Known,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Known {
    /// It may never have been told to save again.
    #[default]
    Nothing,
    /// A backup is being made and will tell it.
    Paused,
    /// This run of it was told, and has not read that yet.
    Told(u64),
}

impl Mark {
    fn is_alive(&self) -> bool {
        // One that may not be opened is no server of ours: its number went to
        // another program.
        let Ok(Some(process)) = Process::open(self.pid, false) else {
            return false;
        };
        process.started().is_ok_and(|at| at == self.started) && !process.has_ended()
    }
}

/// `saving-off.json`, which names the servers that may not be saving.
pub(super) struct Marks {
    file: PathBuf,
    marks: Mutex<Vec<Mark>>,
}

impl Marks {
    /// Reads what an earlier run of the app left.
    pub(super) fn open(paths: &Paths) -> Marks {
        let file = paths.state.join("saving-off.json");
        let marks = read_json(&file).unwrap_or_else(|_| {
            tracing::warn!("cannot read which servers may not be saving");
            None
        });
        Marks {
            file,
            marks: Mutex::new(marks.unwrap_or_default()),
        }
    }

    /// The servers that may not be saving, but for those that are being backed up.
    pub(super) fn left(&self, supervisor: &Supervisor) -> Vec<String> {
        let mut marks = locked(&self.marks);
        let before = marks.len();
        marks.retain(|mark| {
            let has_read = matches!(mark.known, Known::Told(run)
                if supervisor.is_written(&mark.server_id, run, Duration::ZERO));
            !has_read && mark.is_alive()
        });
        if marks.len() != before {
            self.write_down(&marks);
        }
        let left = marks.iter().filter(|mark| mark.known != Known::Paused);
        left.map(|mark| mark.server_id.clone()).collect()
    }

    /// Tells a run of a server not to save, until what this gives is dropped. `None`
    /// if that run is over.
    pub(super) fn pause<'a>(
        &'a self,
        supervisor: &'a Supervisor,
        id: &'a str,
        run: u64,
        limit: Duration,
    ) -> Result<Option<Paused<'a>>> {
        let Some((pid, started)) = supervisor.process_of(id, run)? else {
            return Ok(None);
        };
        let mark = Mark {
            server_id: id.to_string(),
            pid,
            started,
            known: Known::Paused,
        };
        let before = {
            let mut marks = locked(&self.marks);
            let mut now = marks.clone();
            now.retain(|other| other.server_id != id);
            now.push(mark);
            // Not told unless it is written down.
            write_json(&self.file, &now)?;
            std::mem::replace(&mut *marks, now)
        };
        let mut paused = Paused {
            marks: self,
            supervisor,
            id,
            run,
            limit,
            is_over: false,
        };
        let Err(error) = supervisor.send_to(id, run, "save-off") else {
            return Ok(Some(paused));
        };
        // Only these say that it never got the line. With any other it may have, and
        // `paused` tells it to save again as it goes.
        if matches!(error, Error::NotRunning(_) | Error::CommandsWaiting(_)) {
            // What was known of it before still holds.
            paused.is_over = true;
            let before = before.into_iter().find(|mark| mark.server_id == id);
            self.set(id, before);
        }
        match error {
            Error::NotRunning(_) => Ok(None),
            error => Err(error),
        }
    }

    /// Puts what is known of a server in the place of its mark.
    fn set(&self, id: &str, mark: Option<Mark>) {
        let mut marks = locked(&self.marks);
        marks.retain(|other| other.server_id != id);
        marks.extend(mark);
        self.write_down(&marks);
    }

    /// Leaves the mark, with what came of telling the server to save again.
    fn leave(&self, id: &str, known: Known) {
        let mut marks: MutexGuard<Vec<Mark>> = locked(&self.marks);
        for mark in marks.iter_mut().filter(|mark| mark.server_id == id) {
            mark.known = known;
        }
    }

    fn write_down(&self, marks: &[Mark]) {
        // A mark too many warns once more than it had to.
        if write_json(&self.file, &marks).is_err() {
            tracing::warn!("cannot write down that a server saves again");
        }
    }
}

/// A server that does not save. Dropping this tells it to, also in a panic.
pub(super) struct Paused<'a> {
    marks: &'a Marks,
    supervisor: &'a Supervisor,
    id: &'a str,
    run: u64,
    /// How long the server is given to take the command.
    limit: Duration,
    is_over: bool,
}

impl Paused<'_> {
    /// Tells it to save again. [`Error::SavingMayBeOff`] if it may not have heard.
    pub(super) fn resume(mut self) -> Result<()> {
        self.tell()
    }

    fn tell(&mut self) -> Result<()> {
        if std::mem::replace(&mut self.is_over, true) {
            return Ok(());
        }
        let (supervisor, id, run) = (self.supervisor, self.id, self.run);
        let end = Instant::now() + self.limit;
        let is_told = loop {
            match supervisor.send_to(id, run, "save-on") {
                Ok(()) => break true,
                // The next run saves by itself.
                Err(Error::NotRunning(_)) => {
                    self.marks.set(id, None);
                    return Ok(());
                }
                Err(Error::CommandsWaiting(_)) if Instant::now() < end => {
                    std::thread::sleep(POLL);
                }
                Err(_) => break false,
            }
        };
        let left = end.saturating_duration_since(Instant::now());
        let has_heard = is_told && supervisor.is_written(id, run, left);
        if has_heard || matches!(supervisor.process_of(id, run), Ok(None)) {
            self.marks.set(id, None);
            return Ok(());
        }
        tracing::warn!(server = %id, "a server may not have heard that it is to save again");
        self.marks.leave(
            id,
            if is_told {
                Known::Told(run)
            } else {
                Known::Nothing
            },
        );
        Err(Error::SavingMayBeOff(id.to_string()))
    }
}

impl Drop for Paused<'_> {
    fn drop(&mut self) {
        // Whoever drops it has an error of its own to tell.
        let _ = self.tell();
    }
}

/// Follows what one run of a server prints.
pub(super) struct Follow<'a> {
    supervisor: &'a Supervisor,
    id: &'a str,
    run: u64,
    state: watch::Receiver<RunSnapshot>,
    lines: broadcast::Receiver<ConsoleLine>,
    /// The last line that was looked at.
    last: u64,
    /// How often it was told to save everything without having said that it did. It
    /// answers in turn: one that was asked for before is not the one waited for.
    unanswered: usize,
    is_ending: bool,
    /// Whether someone typed `save-on`. To be set back before the server is told not
    /// to save: what was typed until then does not matter.
    pub(super) is_resumed: bool,
}

impl<'a> Follow<'a> {
    /// Follows the run that is `Running` since then. What it was told longer than
    /// `limit` ago it will not answer any more.
    pub(super) fn new(
        supervisor: &'a Supervisor,
        id: &'a str,
        run: u64,
        since: SystemTime,
        limit: Duration,
    ) -> Follow<'a> {
        let (kept, lines) = supervisor.console(id);
        let mut follow = Follow {
            supervisor,
            id,
            run,
            state: supervisor.state(id),
            lines,
            last: 0,
            unanswered: 0,
            is_ending: false,
            is_resumed: false,
        };
        let now = SystemTime::now();
        let is_old = |at| now.duration_since(at).is_ok_and(|age| age > limit);
        for line in kept {
            if line.time >= since && !is_old(line.time) {
                follow.take_in(&line);
            }
        }
        follow
    }

    /// Has the server write its world to the disk, and waits until it says that it
    /// did. `false` if it ends instead.
    pub(super) fn save(
        &mut self,
        command: &str,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        match self.supervisor.send_to(self.id, self.run, command) {
            Err(Error::NotRunning(_)) => return Ok(false),
            sent => sent?,
        }
        let end = Instant::now() + limit;
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            // The command itself is among the lines by now.
            if self.is_over() {
                return Ok(false);
            }
            if self.unanswered == 0 {
                return Ok(true);
            }
            if Instant::now() >= end {
                return Err(Error::NotSaved(self.id.to_string()));
            }
            std::thread::sleep(POLL);
        }
    }

    /// Whether the server has ended or is about to, and so writes to its world.
    pub(super) fn is_over(&mut self) -> bool {
        self.read();
        let now = self.state.borrow();
        let runs = matches!(now.state, RunState::Running { .. }) && now.run == Some(self.run);
        self.is_ending || !runs
    }

    fn read(&mut self) {
        loop {
            match self.lines.try_recv() {
                Ok(line) => self.take_in(&line),
                Err(TryRecvError::Lagged(_)) => {
                    let (kept, lines) = self.supervisor.console(self.id);
                    self.lines = lines;
                    for line in kept {
                        self.take_in(&line);
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
    }

    fn take_in(&mut self, line: &ConsoleLine) {
        if line.seq <= self.last {
            return;
        }
        self.last = line.seq;
        let message = message_of(&line.text);
        if line.level == Level::Input {
            let command = line.text.trim();
            let command = command.strip_prefix('/').unwrap_or(command);
            match command.split(' ').next() {
                Some("save-all") => self.unanswered += 1,
                // Never ours while something is copied.
                Some("save-on") => self.is_resumed = true,
                _ => {}
            }
        } else if message.len() == line.text.len() {
            // Without what the log puts before it, it is not from the game.
        } else if SAVED.contains(&message) {
            self.unanswered = self.unanswered.saturating_sub(1);
        } else if ENDING.contains(&message) {
            self.is_ending = true;
        }
    }
}
