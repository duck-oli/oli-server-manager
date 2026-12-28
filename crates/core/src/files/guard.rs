//! What of a server folder may be changed now.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::RESTORE_DIR;
use super::handles::{is_sharing_violation, long_name};
use crate::config;
use crate::{Error, Result};

pub(super) const SERVER_FILE: &str = "server.json";

/// What a running server reads from, besides the files it was started with.
pub(super) const NEEDED_FOLDERS: [&str; 3] = ["libraries", "versions", "cache"];

/// What may be done with an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guard {
    Free,
    /// Part of a world of a stopped server: the user is asked first.
    Confirm,
    Locked(LockReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockReason {
    WorldInUse,
    NeededToStart,
    /// Another program than this app runs the server, such as the app of another
    /// Windows account.
    RunsElsewhere,
    ManagerFile,
}

/// What is guarded, as the settings and the folder are when asked.
pub(super) struct Guards {
    pub(super) running: bool,
    /// It is not this app that runs the server, but something else does.
    pub(super) elsewhere: bool,
    /// Places below the server folder, as lowercase names.
    pub(super) worlds: Vec<Vec<String>>,
    pub(super) launch: Vec<Vec<String>>,
}

impl Guards {
    /// What is guarded in the server folder `dir` now. `started` is the world a
    /// running server was started with, if that is known.
    pub(super) fn read(
        dir: &Path,
        running: bool,
        launch: &[Vec<String>],
        started: Option<&str>,
    ) -> Guards {
        let worlds = worlds_in(dir, started);
        Guards {
            running,
            elsewhere: !running && is_locked(dir, &worlds),
            worlds,
            launch: launch.to_vec(),
        }
    }

    /// Refuses to make something under a name that is the app's own.
    pub(super) fn not_the_apps(&self, key: &[String], name: &str) -> Result<()> {
        match self.at(key, None) {
            guard @ Guard::Locked(LockReason::ManagerFile) => unlocked(guard, name),
            _ => Ok(()),
        }
    }

    /// The guard of the place `key`. `folder` is where it is, if it is a folder,
    /// whose contents then count too.
    pub(super) fn at(&self, key: &[String], folder: Option<&Path>) -> Guard {
        // Also what is in the folder that a backup is put back from.
        let is_apps = |name: &String| name == SERVER_FILE || name == crate::content::CARRIED;
        if key.first().is_some_and(|first| first == RESTORE_DIR)
            || matches!(key, [name] if is_apps(name))
        {
            return Guard::Locked(LockReason::ManagerFile);
        }
        let in_world = self.worlds.iter().any(|world| key.starts_with(world));
        let holds_world = folder.is_some_and(|folder| {
            self.worlds.iter().any(|world| {
                world.len() > key.len()
                    && world.starts_with(key)
                    && std::fs::symlink_metadata(
                        folder.join(world[key.len()..].iter().collect::<PathBuf>()),
                    )
                    .is_ok()
            })
        });
        if in_world || holds_world {
            return if self.elsewhere {
                Guard::Locked(LockReason::RunsElsewhere)
            } else if self.running {
                Guard::Locked(LockReason::WorldInUse)
            } else {
                Guard::Confirm
            };
        }
        let needed = key
            .first()
            .is_some_and(|first| NEEDED_FOLDERS.contains(&first.as_str()))
            || self.launch.iter().any(|file| file.starts_with(key));
        if self.elsewhere && needed {
            Guard::Locked(LockReason::RunsElsewhere)
        } else if self.running && needed {
            Guard::Locked(LockReason::NeededToStart)
        } else {
            Guard::Free
        }
    }
}

/// The places of the worlds in the server folder `dir`, as lowercase names.
fn worlds_in(dir: &Path, started: Option<&str>) -> Vec<Vec<String>> {
    let name = config::world(dir).unwrap_or_else(|| "world".to_string());
    // Each name as written and with the long names of what it leads to. The
    // folders a server puts beside a world have the last part as written, in
    // the folder that the parts before it lead to.
    let mut named: Vec<Vec<String>> = [Some(name.as_str()), started]
        .into_iter()
        .flatten()
        .flat_map(|name| {
            let written: Vec<String> = name.split('/').map(str::to_lowercase).collect();
            let long = long_parts(dir, name);
            let mut beside = long.clone();
            if let (Some(last), Some(leaf)) = (beside.last_mut(), written.last()) {
                last.clone_from(leaf);
            }
            [written, long, beside]
        })
        .collect();
    // A folder that is a world counts whatever the settings say by now: a
    // running server may have been started with another name.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.path().join("level.dat").is_file() {
                named.push(vec![entry.file_name().to_string_lossy().to_lowercase()]);
            }
        }
    }
    named
        .iter()
        .flat_map(|world| {
            ["", "_nether", "_the_end"].map(|suffix| {
                let mut other = world.clone();
                if let Some(last) = other.last_mut() {
                    last.push_str(suffix);
                }
                other
            })
        })
        .collect()
}

/// Whether another program than this app runs the server in `dir`: another Windows
/// account, or a `start.bat`. See [`is_locked`].
pub(crate) fn runs_elsewhere(dir: &Path) -> bool {
    is_locked(dir, &worlds_in(dir, None))
}

/// Whether the game has one of `worlds` open, which it says by a lock on a file in
/// it. Old versions set none. The lock is only run into by reading, never
/// taken: a server that is just starting would fail by that.
fn is_locked(dir: &Path, worlds: &[Vec<String>]) -> bool {
    worlds.iter().any(|world| {
        let mut path = dir.to_path_buf();
        path.extend(world);
        path.push("session.lock");
        let read = File::open(path).and_then(|mut file| file.read(&mut [0]));
        read.is_err_and(|error| is_sharing_violation(&error))
    })
}

/// The parts of `name`, a place below `dir`, in lowercase, each that is a short
/// one such as `MAPS~1` as the long one, as far as the place exists.
fn long_parts(dir: &Path, name: &str) -> Vec<String> {
    let mut there = Some(dir.to_path_buf());
    name.split('/')
        .map(|part| {
            there = there.take().and_then(|at| long_name(&at.join(part)).ok());
            let long = there.as_ref().and_then(|at| at.file_name());
            long.map_or_else(|| part.into(), |long| long.to_string_lossy())
                .to_lowercase()
        })
        .collect()
}

pub(super) fn unlocked(guard: Guard, name: &str) -> Result<()> {
    match guard {
        Guard::Locked(reason) => Err(Error::Locked {
            name: name.to_string(),
            reason,
        }),
        Guard::Free | Guard::Confirm => Ok(()),
    }
}
