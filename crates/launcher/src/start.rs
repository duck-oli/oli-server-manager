//! Starting the game. The rest of the launcher does not know how that is done: now
//! the official launcher does it, and one day the app itself will.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use async_trait::async_trait;

use crate::Result;

mod official;
mod pc;
mod profiles;

pub use official::Official;
pub use pc::{Id, Installed, Pc, Running, ThisPc};
pub(crate) use pc::{is_gone, started};

/// How much of the end of a log is looked through for the end of the game.
const TAIL: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// The number of the game, or the id of a loader's version, which is among the
    /// versions of the official launcher already.
    pub version: String,
    pub game_dir: PathBuf,
    /// The server that is joined right away.
    pub address: SocketAddr,
    pub memory_mb: u32,
    /// Options for Java that were looked through already: none runs a program.
    pub jvm: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ready {
    Yes,
    NoLauncher,
    /// It has its list of installations in memory and writes it when it closes.
    LauncherOpen,
    GameOpen,
}

#[async_trait]
pub trait Start: Send + Sync {
    /// Whether [`Start::start`] would go now. Looks at the processes of the PC.
    fn ready(&self) -> Ready;
    async fn start(&self, launch: &Launch) -> Result<Started>;
}

/// How far the game is, as the files in its folder tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Game {
    /// Nobody has seen it run yet: the user has not pressed play, or it takes its time.
    Waiting,
    Running,
    Ended,
    /// It ended with an error, and this is its report.
    Crashed(PathBuf),
}

/// A game that is about to begin.
pub struct Started {
    /// Options for Java that could not be passed on whole, so not at all.
    pub left_out: Vec<String>,
    game_dir: PathBuf,
    /// The crash reports from before.
    reports: HashSet<OsString>,
    /// The log from before.
    log: Option<(SystemTime, u64)>,
    official: Official,
    /// Which start of that one it is.
    number: u64,
    seen: Mutex<Seen>,
}

/// What a [`Started`] has seen of its game.
#[derive(Default)]
struct Seen {
    /// Its process, once it was there.
    process: Option<Id>,
    /// How it was found to have ended, once the process was gone.
    end: Option<Game>,
}

impl fmt::Debug for Started {
    fn fmt(&self, to: &mut fmt::Formatter) -> fmt::Result {
        to.debug_struct("Started")
            .field("left_out", &self.left_out)
            .finish_non_exhaustive()
    }
}

impl Started {
    /// To be made before the game can begin.
    fn new(official: &Official, game_dir: &Path, left_out: Vec<String>) -> Started {
        Started {
            left_out,
            game_dir: game_dir.to_path_buf(),
            reports: reports(game_dir).into_iter().collect(),
            log: open_log(game_dir).map(|(_, state)| state),
            number: official.next_start(),
            official: official.clone(),
            seen: Mutex::default(),
        }
    }

    /// Looks into the folder of the game, and whether it runs: one that was ended from
    /// outside leaves no word there. Once its process was seen, it is that one: a game
    /// that comes after it is another start's, or nobody's.
    pub fn game(&self) -> Game {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(end) = &seen.end {
            return end.clone();
        }
        if seen.process.is_none() && self.official.last_start() != self.number {
            // What is there now can be of the start that followed.
            return Game::Waiting;
        }
        // Not being able to look says nothing about the game.
        let running = self.official.running();
        if let (None, Some(running)) = (seen.process, &running) {
            let folders = [official::plain(&self.game_dir)];
            seen.process = self.official.game(running, &folders).map(|it| it.id);
        }
        let gone = match (&seen.process, &running) {
            (Some(own), Some(running)) => !running.iter().any(|it| it.id.is(own)),
            _ => false,
        };
        // Looked for after the process, which writes them before it goes.
        let told = self.told();
        if gone {
            return seen.end.insert(told.unwrap_or(Game::Ended)).clone();
        }
        told.unwrap_or(match seen.process {
            Some(_) => Game::Running,
            None => Game::Waiting,
        })
    }

    /// The end of the game, if its folder tells of it.
    fn told(&self) -> Option<Game> {
        let mut new = reports(&self.game_dir);
        new.retain(|name| !self.reports.contains(name));
        // Their names begin with the time.
        if let Some(name) = new.into_iter().max() {
            let report = self.game_dir.join("crash-reports").join(name);
            return Some(Game::Crashed(report));
        }
        let (file, state) = open_log(&self.game_dir)?;
        (Some(state) != self.log && says_the_end(file, state.1)).then_some(Game::Ended)
    }
}

fn reports(game_dir: &Path) -> Vec<OsString> {
    let Ok(found) = std::fs::read_dir(game_dir.join("crash-reports")) else {
        return Vec::new();
    };
    found
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| Path::new(name).extension().is_some_and(|it| it == "txt"))
        .collect()
}

/// The log of the game with its time and length. Asked of the open file, as the
/// folder tells them late while the game writes.
fn open_log(game_dir: &Path) -> Option<(File, (SystemTime, u64))> {
    let file = File::open(game_dir.join("logs").join("latest.log")).ok()?;
    let meta = file.metadata().ok()?;
    let state = (meta.modified().ok()?, meta.len());
    Some((file, state))
}

/// Whether the game has said in its log that it stops.
fn says_the_end(mut log: File, length: u64) -> bool {
    let mut tail = Vec::new();
    let read = log
        .seek(SeekFrom::Start(length.saturating_sub(TAIL)))
        .and_then(|_| log.take(TAIL).read_to_end(&mut tail));
    // After the first `]: `, as what others chat stands further behind.
    read.is_ok()
        && String::from_utf8_lossy(&tail).lines().any(|line| {
            line.split_once("]: ")
                .is_some_and(|(_, said)| said.trim_end() == "Stopping!")
        })
}
