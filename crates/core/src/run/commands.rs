//! The commands that wait to be written to a server's console.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How many commands, and how many bytes of them, wait at most. More only wait
/// when the server does not read.
const MAX_COMMANDS: usize = 256;
const MAX_BYTES: usize = 64 * 1024;

/// Why a command was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refused {
    /// Too many wait already.
    Full,
    /// The server has closed its input.
    Closed,
}

/// A command that ends the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StopCommand {
    /// Every server knows it.
    Plain,
    /// Only newer ones do.
    Slash,
}

impl StopCommand {
    pub(super) fn of(command: &str) -> Option<StopCommand> {
        match command.trim() {
            "stop" => Some(StopCommand::Plain),
            "/stop" => Some(StopCommand::Slash),
            _ => None,
        }
    }

    fn text(self) -> &'static str {
        match self {
            StopCommand::Plain => "stop",
            StopCommand::Slash => "/stop",
        }
    }
}

#[derive(Default)]
pub(super) struct Commands {
    queue: Mutex<Queue>,
    changed: Condvar,
}

#[derive(Default)]
struct Queue {
    /// These go first and always have room: each is in here once at most.
    stops: VecDeque<StopCommand>,
    others: VecDeque<String>,
    /// Of `others`.
    bytes: usize,
    /// Whether one is being written now.
    writing: bool,
    /// Whether writing failed.
    broken: bool,
    /// Whether the server has ended.
    over: bool,
}

impl Commands {
    pub(super) fn stop(&self, command: StopCommand) -> Result<(), Refused> {
        let mut queue = self.lock();
        if queue.broken {
            return Err(Refused::Closed);
        }
        if !queue.stops.contains(&command) {
            queue.stops.push_back(command);
            self.changed.notify_all();
        }
        Ok(())
    }

    /// Whether there is room for a command of this length.
    pub(super) fn room(&self, bytes: usize) -> Result<(), Refused> {
        self.lock().room(bytes)
    }

    pub(super) fn push(&self, command: String) -> Result<(), Refused> {
        let mut queue = self.lock();
        queue.room(command.len())?;
        queue.bytes += command.len();
        queue.others.push_back(command);
        self.changed.notify_all();
        Ok(())
    }

    /// Waits until all is written, but no longer than `limit`: a server that has
    /// closed its input is only known by trying.
    pub(super) fn settle(&self, limit: Duration) -> Result<(), Refused> {
        if self.wait(limit).broken {
            Err(Refused::Closed)
        } else {
            Ok(())
        }
    }

    /// Waits like `settle`, and tells whether all is written or the server has
    /// ended, to which nothing needs to be written any more.
    pub(super) fn is_written(&self, limit: Duration) -> bool {
        let queue = self.wait(limit);
        queue.over || !(queue.broken || queue.is_waiting())
    }

    fn wait(&self, limit: Duration) -> MutexGuard<'_, Queue> {
        let unsettled = |queue: &mut Queue| queue.is_waiting() && !queue.broken && !queue.over;
        let waited = self
            .changed
            .wait_timeout_while(self.lock(), limit, unsettled);
        waited.unwrap_or_else(PoisonError::into_inner).0
    }

    /// Writes the commands as they come, until the server has ended or closed its
    /// input. `true` if it did that.
    pub(super) fn write_to(&self, mut pipe: impl Write) -> bool {
        while let Some(mut line) = self.next() {
            line.push('\n');
            let written = pipe.write_all(line.as_bytes());
            let mut queue = self.lock();
            queue.writing = false;
            if written.is_err() {
                queue.broken = true;
                queue.stops.clear();
                queue.others.clear();
                queue.bytes = 0;
            }
            self.changed.notify_all();
            if queue.broken {
                return true;
            }
        }
        false
    }

    fn next(&self) -> Option<String> {
        let mut queue = self.lock();
        loop {
            if queue.over {
                return None;
            }
            let command = match queue.stops.pop_front() {
                Some(stop) => Some(stop.text().to_string()),
                None => queue.others.pop_front().inspect(|command| {
                    queue.bytes -= command.len();
                }),
            };
            if command.is_some() {
                queue.writing = true;
                return command;
            }
            queue = self
                .changed
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// The server has ended.
    pub(super) fn end(&self) {
        self.lock().over = true;
        self.changed.notify_all();
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        // Whole whatever a panic interrupts.
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Queue {
    /// Whether something is not written yet.
    fn is_waiting(&self) -> bool {
        self.writing || !(self.stops.is_empty() && self.others.is_empty())
    }

    fn room(&self, bytes: usize) -> Result<(), Refused> {
        if self.broken {
            Err(Refused::Closed)
        } else if self.others.len() == MAX_COMMANDS || self.bytes + bytes > MAX_BYTES {
            Err(Refused::Full)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    #[test]
    fn commands_and_their_bytes_are_limited() {
        let commands = Commands::default();
        for _ in 0..MAX_COMMANDS {
            commands.push("a".to_string()).unwrap();
        }
        assert_eq!(commands.push("a".to_string()), Err(Refused::Full));
        let commands = Commands::default();
        commands.push("a".repeat(MAX_BYTES)).unwrap();
        assert_eq!(commands.push("a".to_string()), Err(Refused::Full));
        // What was taken out makes room again.
        commands.next().unwrap();
        commands.push("a".to_string()).unwrap();
    }

    #[test]
    fn a_stop_always_has_room_and_goes_first() {
        let commands = Commands::default();
        while commands.push("say a".to_string()).is_ok() {}
        for _ in 0..3 {
            commands.stop(StopCommand::Slash).unwrap();
            commands.stop(StopCommand::Plain).unwrap();
        }
        let first: Vec<_> = (0..3).map(|_| commands.next().unwrap()).collect();
        assert_eq!(first, ["/stop", "stop", "say a"]);
    }

    #[test]
    fn a_failed_write_refuses_what_follows() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let commands = Commands::default();
        commands.push("a".to_string()).unwrap();
        commands.push("b".to_string()).unwrap();
        assert!(commands.write_to(Broken));
        assert_eq!(commands.settle(Duration::ZERO), Err(Refused::Closed));
        assert_eq!(commands.push("c".to_string()), Err(Refused::Closed));
        assert_eq!(commands.stop(StopCommand::Plain), Err(Refused::Closed));
        assert!(!commands.is_written(Duration::ZERO));
    }

    #[test]
    fn what_waits_is_not_written() {
        let commands = Commands::default();
        assert!(commands.is_written(Duration::ZERO));
        commands.push("a".to_string()).unwrap();
        // Unlike an error this is no reason to refuse more.
        assert_eq!(commands.settle(Duration::ZERO), Ok(()));
        assert!(!commands.is_written(Duration::ZERO));
        commands.end();
        assert!(commands.is_written(Duration::ZERO));
    }
}
