//! The console of a server: the last lines it printed, and what they say.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use tokio::sync::broadcast;

use super::log::{Level, parse};

/// How many lines are kept.
const MAX_LINES: usize = 5000;
/// How many lines someone listening can be behind before losing some.
const WAITING: usize = 1024;

/// A line of the console, for the screen only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleLine {
    /// One more than that of the line before, also from one run to the next.
    pub seq: u64,
    pub time: SystemTime,
    pub level: Level,
    pub text: String,
}

pub(super) struct Console {
    kept: Mutex<Kept>,
    listeners: broadcast::Sender<ConsoleLine>,
}

struct Kept {
    lines: VecDeque<ConsoleLine>,
    next: u64,
    /// Of the last line the server printed.
    level: Level,
}

impl Console {
    pub(super) fn new() -> Console {
        Console {
            kept: Mutex::new(Kept {
                lines: VecDeque::new(),
                next: 1,
                level: Level::Info,
            }),
            listeners: broadcast::Sender::new(WAITING),
        }
    }

    /// The lines there are, and the ones that follow them.
    pub(super) fn read(&self) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>) {
        // Under the lock, so that no line is missing or there twice.
        let kept = self.lock();
        let lines = kept.lines.iter().cloned().collect();
        (lines, self.listeners.subscribe())
    }

    /// A new process prints from now on.
    pub(super) fn begin(&self) {
        self.lock().level = Level::Info;
    }

    /// Takes a line the server printed.
    pub(super) fn printed(&self, text: String) {
        let mut kept = self.lock();
        if let Some((level, _)) = parse(&text) {
            kept.level = level;
        }
        let level = kept.level;
        self.push(&mut kept, level, text);
    }

    /// Takes a line the user typed.
    pub(super) fn typed(&self, text: String) {
        self.push(&mut self.lock(), Level::Input, text);
    }

    fn push(&self, kept: &mut Kept, level: Level, text: String) {
        let line = ConsoleLine {
            seq: kept.next,
            time: SystemTime::now(),
            level,
            text,
        };
        kept.next += 1;
        if kept.lines.len() == MAX_LINES {
            kept.lines.pop_front();
        }
        kept.lines.push_back(line.clone());
        // Never waits, and no one may be listening.
        let _ = self.listeners.send(line);
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        // Whole whatever a panic interrupts.
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
