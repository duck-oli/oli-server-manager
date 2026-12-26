//! The console of a server: the last lines it printed, and what they say.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use tokio::sync::broadcast;

/// How many lines are kept.
const MAX_LINES: usize = 5000;
/// How many lines someone listening can be behind before losing some.
const WAITING: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
    /// What the user typed.
    Input,
}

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

/// Whether a line of the log says that the server is ready, as in
/// `[12:00:00] [Server thread/INFO]: Done (3.123s)! For help, type "help"`.
///
/// What players write comes with their name before it, so it never matches.
pub(super) fn is_ready(line: &str) -> bool {
    let Some((Level::Info, message)) = parse(line) else {
        return false;
    };
    // The number is written the way the PC's language does.
    message
        .strip_prefix("Done (")
        .and_then(|rest| rest.split_once("s)! For help"))
        .is_some_and(|(time, _)| {
            time.starts_with(char::is_numeric)
                && time.chars().all(|c| c.is_numeric() || ".,٫".contains(c))
        })
}

/// The level of a line of the log and what it says after its tags. `None` for a
/// line that has no level, such as one of a stack trace.
///
/// The tags are `[time] [thread/LEVEL]:` or `[time LEVEL]:`. Forge adds the
/// logger as a third one, Fabric as `(logger)` and without the colon.
fn parse(line: &str) -> Option<(Level, &str)> {
    let mut level = None;
    let mut rest = line;
    while let Some((tag, after)) = rest
        .strip_prefix('[')
        .and_then(|inner| inner.split_once(']'))
    {
        level = level.or_else(|| tag_level(tag));
        // One space at most is between tags.
        rest = after.strip_prefix(' ').unwrap_or(after);
        if after.starts_with(':') {
            break;
        }
    }
    let level = level?;
    if let Some((_, after)) = rest
        .strip_prefix('(')
        .and_then(|inner| inner.split_once(") "))
    {
        rest = after;
    }
    Some((level, rest.strip_prefix(':').unwrap_or(rest).trim_start()))
}

fn tag_level(tag: &str) -> Option<Level> {
    match tag.rsplit(['/', ' ']).next()? {
        "TRACE" | "DEBUG" | "INFO" => Some(Level::Info),
        "WARN" | "WARNING" => Some(Level::Warn),
        "ERROR" | "FATAL" | "SEVERE" => Some(Level::Error),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_of_ready_is_known() {
        for line in [
            // Vanilla, from 1.7 on
            r#"[12:00:00] [Server thread/INFO]: Done (3.123s)! For help, type "help" or "?""#,
            r#"[12:00:00] [Server thread/INFO]: Done (3.123s)! For help, type "help""#,
            // Paper and Purpur
            r#"[12:00:00 INFO]: Done (13.123s)! For help, type "help""#,
            // Forge and NeoForge
            r#"[12:00:00] [Server thread/INFO] [minecraft/DedicatedServer]: Done (3.123s)! For help, type "help""#,
            r#"[26Dec2026 12:00:00.123] [Server thread/INFO] [net.minecraft.server.dedicated.DedicatedServer/]: Done (3.123s)! For help, type "help""#,
            // Fabric and Quilt
            r#"[12:00:00] [Server thread/INFO] (Minecraft) Done (3.123s)! For help, type "help""#,
            // Another language of the PC
            r#"[12:00:00] [Server thread/INFO]: Done (3,123s)! For help, type "help""#,
        ] {
            assert!(is_ready(line), "{line}");
        }
    }

    #[test]
    fn what_players_write_is_not_ready() {
        for line in [
            "[12:00:00] [Server thread/INFO]: <a> Done (1s)! For help",
            "[12:00:00] [Server thread/INFO]: [Not Secure] <a> Done (1s)! For help",
            "[12:00:00] [Server thread/INFO]: [a] Done (1s)! For help",
            "[12:00:00] [Server thread/INFO]: * a Done (1s)! For help",
            "[12:00:00 INFO]: <a> [12:00:00 INFO]: Done (1s)! For help",
            "[12:00:00] [Server thread/INFO] (Minecraft) [Not Secure] <a> Done (1s)! For help",
            "Done (1s)! For help",
            "[a] Done (1s)! For help",
            "[12:00:00] [Server thread/INFO]: Done (a b)! For help (1s)! For help",
            "[12:00:00] [Server thread/INFO]: Done preparing level \"world\" (3.1s)",
            "[12:00:00] [Server thread/WARN]: Done (1s)! For help",
        ] {
            assert!(!is_ready(line), "{line}");
        }
    }

    #[test]
    fn levels_come_from_the_tag_only() {
        let level = |line| parse(line).map(|(level, _)| level);
        assert_eq!(level("[12:00:00] [main/FATAL]: x"), Some(Level::Error));
        assert_eq!(level("[12:00:00 WARN]: [ERROR] x"), Some(Level::Warn));
        assert_eq!(
            level("[12:00:00] [a/DEBUG] [b/ERROR]: x"),
            Some(Level::Info)
        );
        for line in [
            "",
            "\tat a.b(C.java:1)",
            "x [a/WARN]: y",
            "[a",
            "[a]",
            "[]:",
        ] {
            assert_eq!(level(line), None, "{line}");
        }
    }
}
