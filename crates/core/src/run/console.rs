//! The console of a server: the last lines it printed, and what they say.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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
}

struct Kept {
    /// Shared, so that whoever reads them all takes no text under the lock.
    lines: VecDeque<Arc<ConsoleLine>>,
    next: u64,
    /// Of the last line the server printed.
    level: Level,
    /// Those who are told of each line, while there are any: the lines that
    /// wait for them take room, and so does the place they wait in.
    listeners: Option<broadcast::Sender<ConsoleLine>>,
}

impl Console {
    pub(super) fn new() -> Console {
        Console {
            kept: Mutex::new(Kept {
                lines: VecDeque::new(),
                next: 1,
                level: Level::Info,
                listeners: None,
            }),
        }
    }

    /// The lines there are, and the ones that follow them.
    pub(super) fn read(&self) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>) {
        let (lines, new) = self.held();
        // The texts are copied once the lock is let go of: a server prints on
        // meanwhile.
        let lines = lines.iter().map(|line| ConsoleLine::clone(line)).collect();
        (lines, new)
    }

    /// The lines themselves, and the ones that follow them.
    fn held(&self) -> (Vec<Arc<ConsoleLine>>, broadcast::Receiver<ConsoleLine>) {
        // Under the lock, so that no line is missing or there twice.
        let mut kept = self.lock();
        let lines = kept.lines.iter().cloned().collect();
        let listeners = kept
            .listeners
            .get_or_insert_with(|| broadcast::Sender::new(WAITING));
        (lines, listeners.subscribe())
    }

    /// The server is gone from the list: its lines go, and whoever still listens
    /// hears that there is nothing more. The numbers go on, so that the lines of
    /// one that is listed again are not taken for these.
    pub(super) fn release(&self) {
        let mut kept = self.lock();
        kept.lines = VecDeque::new();
        kept.level = Level::Info;
        kept.listeners = None;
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
        kept.lines.push_back(Arc::new(line.clone()));
        // Never waits. Once no one listens, nothing is kept for them either.
        let heard = kept.listeners.as_ref();
        match heard.filter(|listeners| listeners.receiver_count() > 0) {
            Some(listeners) => {
                let _ = listeners.send(line);
            }
            None => kept.listeners = None,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        // Whole whatever a panic interrupts.
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::broadcast::error::TryRecvError;

    use super::*;

    #[test]
    fn a_console_that_is_released_gives_its_lines_and_its_listeners_back() {
        let console = Console::new();
        let (_, mut listener) = console.read();
        for n in 0..100 {
            console.printed(format!("line {n}"));
        }
        console.release();
        {
            let kept = console.lock();
            assert_eq!((kept.lines.len(), kept.lines.capacity()), (0, 0));
            assert!(kept.listeners.is_none());
        }
        // What waited is still told, and then that it is over.
        let mut waited = 0;
        let end = loop {
            match listener.try_recv() {
                Ok(_) => waited += 1,
                Err(end) => break end,
            }
        };
        assert_eq!((waited, end), (100, TryRecvError::Closed));

        // Begun anew, with numbers that go on.
        console.printed("again".to_string());
        let (lines, _) = console.read();
        let told: Vec<_> = lines
            .iter()
            .map(|line| (line.seq, line.text.as_str()))
            .collect();
        assert_eq!(told, [(101, "again")]);
    }

    #[test]
    fn nothing_waits_for_listeners_that_are_gone() {
        let console = Console::new();
        console.printed("unheard".to_string());
        assert!(
            console.lock().listeners.is_none(),
            "no place to wait in before one listens"
        );
        let (_, listener) = console.read();
        console.printed("heard".to_string());
        assert!(console.lock().listeners.is_some());
        drop(listener);
        console.printed("unheard".to_string());
        assert!(console.lock().listeners.is_none());
        // And one who comes later is told again.
        let (lines, mut listener) = console.read();
        assert_eq!(lines.len(), 3);
        console.printed("heard".to_string());
        assert_eq!(listener.try_recv().map(|line| line.seq).ok(), Some(4));
    }

    #[test]
    fn reading_all_lines_copies_no_text_under_the_lock() {
        let console = Console::new();
        for n in 0..MAX_LINES + 10 {
            console.printed(format!("line {n}"));
        }
        let (held, _) = console.held();
        let kept = console.lock();
        assert_eq!(held.len(), MAX_LINES);
        // What the lock gave out is what is kept, not a copy of it.
        let same = held.iter().zip(&kept.lines);
        assert!(same.clone().all(|(held, kept)| Arc::ptr_eq(held, kept)));
        drop(kept);

        let (lines, mut new) = console.read();
        assert_eq!(lines.first().map(|line| line.seq), Some(11));
        assert_eq!(
            lines.last().map(|line| line.text.as_str()),
            Some("line 5009")
        );
        console.printed("next".to_string());
        assert_eq!(
            new.try_recv().map(|line| line.seq).ok(),
            Some(MAX_LINES as u64 + 11)
        );
    }
}
