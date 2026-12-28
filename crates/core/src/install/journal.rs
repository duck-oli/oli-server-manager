//! The folders this app made to install in, and the record that lets the next
//! start remove what a crash left of them. Only what is still the very folder
//! that was made is removed: whatever else is at its path stays.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES};

use super::file_error;
use crate::files::handles::{
    Identity, Stamp, erase_resolved, id_of, identity, locate, open_number, open_to_move,
};
use crate::http::handle;
use crate::paths::simplified;
use crate::store::{holds_listed_server, holds_made_server, log_kept, read_json, write_json};
use crate::{Error, Result};

pub(super) const RECORD: &str = "installing.json";
/// The folder beside the servers that holds those being installed.
pub(crate) const HOLDER: &str = ".installing";

/// The folders this process works in now. Held while the record is changed.
static LIVE: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn live() -> MutexGuard<'static, Option<HashSet<PathBuf>>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A folder that was made, as it is written down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    /// Where it was made, resolved: no link is on the way.
    dir: PathBuf,
    /// Which folder it is: its volume, its number there and when it was made.
    /// ReFS numbers are longer than the 64 bits kept here, so the time is
    /// compared too.
    volume: u32,
    number: u64,
    made: u64,
    /// Whether a server is copied into it. Then a `server.json` below it is a file
    /// of the user's like any other, and no reason to keep the folder. An entry
    /// that does not say so, as those of installs and of earlier versions, is of
    /// a folder that only the app's own files were put into.
    #[serde(default, skip_serializing_if = "is_false")]
    copy: bool,
}

fn is_false(flag: &bool) -> bool {
    !flag
}

impl Entry {
    fn id(&self) -> Identity {
        (self.volume, self.number, self.made)
    }
}

/// The folders written down in `state`: those that installs work in, and those that
/// are still to be removed. None if the record cannot be read.
pub(crate) fn noted(state: &Path) -> Vec<PathBuf> {
    let entries: Vec<Entry> = read(&state.join(RECORD)).unwrap_or_default();
    entries.into_iter().map(|entry| entry.dir).collect()
}

/// What became of a folder that was to be removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Nothing of it is left: its entry can go.
    Gone,
    /// Something holds it or what is in it. Trying again may help.
    Held,
    /// It is not where it was made, or cannot be told to be, or a server is in it
    /// by now: it is left alone.
    Elsewhere,
}

/// A folder this process made and wrote down.
#[derive(Debug, Clone)]
pub(super) struct Noted {
    /// The folder as it was made, which may be through a link.
    dir: PathBuf,
    entry: Entry,
    record: PathBuf,
}

impl Noted {
    /// Writes down the folder at `dir`, which the caller has just made, and
    /// whether a server is copied into it. If that fails the folder is removed
    /// again, being empty.
    pub(super) fn new(record: &Path, dir: PathBuf, copy: bool) -> Result<Noted> {
        // Without this nothing may ever remove it. A folder exchanged between
        // making it and this look would be taken for ours: all that could be
        // lost by that is the empty folder that was just made.
        let ((volume, number, made), resolved) =
            locate(&dir).map_err(|source| file_error(&dir, source))?;
        let entry = Entry {
            dir: simplified(resolved),
            volume,
            number,
            made,
            copy,
        };
        let mut live = live();
        let written = read(record).and_then(|mut entries| {
            entries.push(entry.clone());
            write_json(record, &entries)
        });
        if let Err(error) = written {
            let _ = std::fs::remove_dir(&dir);
            return Err(error);
        }
        live.get_or_insert_default().insert(entry.dir.clone());
        Ok(Noted {
            dir,
            entry,
            record: record.to_path_buf(),
        })
    }

    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Removes the folder if it is still the one that was made, and then its
    /// entry.
    pub(super) fn remove(&self) -> Outcome {
        let outcome = settle(&self.entry, &self.record);
        if outcome == Outcome::Gone {
            self.leave();
        }
        outcome
    }

    /// Renames the folder at `from` to `to`, where nothing is, if it is the one
    /// that was made. `false` if it is another. It is compared and renamed
    /// through one handle.
    pub(super) fn rename(&self, from: &Path, to: &Path) -> io::Result<bool> {
        let folder = open_to_move(from)?;
        if id_of(&folder)? != self.entry.id() {
            return Ok(false);
        }
        handle::rename_new(&folder, to)?;
        Ok(true)
    }

    /// Removes the folder where it is now, at `at`, a resolved path, if it is
    /// the one that was made.
    pub(super) fn erase_at(&self, at: &Path) -> Result<()> {
        if has_server(&self.record, &self.entry, at, true)? {
            return Err(Error::HoldsServer(at.to_path_buf()));
        }
        erase_resolved(at, whole(self.entry.id()))
    }

    /// The entry goes: what it names is gone, or is to be kept for good.
    pub(super) fn leave(&self) {
        remove_holder(&self.entry.dir);
        let mut live = live();
        let left = read(&self.record).and_then(|mut entries| {
            entries.retain(|entry| *entry != self.entry);
            write_json(&self.record, &entries)
        });
        if left.is_err() {
            tracing::warn!("cannot update {RECORD}");
        }
        if let Some(live) = live.as_mut() {
            live.remove(&self.entry.dir);
        }
    }

    /// The folder stays, and is this process's concern no longer.
    pub(super) fn give_up(&self) {
        tracing::warn!("a folder of an install that ended is left for the next start");
        if let Some(live) = live().as_mut() {
            live.remove(&self.entry.dir);
        }
    }
}

/// Removes what the entries of the record name, as far as it is still what was
/// made, except for the folders this process works in. Nothing is removed if
/// the record cannot be read.
pub(super) fn sweep(record: &Path) {
    let live = live();
    let Ok(recorded) = read_json::<Vec<Entry>>(record) else {
        tracing::warn!("cannot read {RECORD}, so nothing is cleaned up");
        return;
    };
    let recorded = recorded.unwrap_or_default();
    let is_live = |dir: &Path| live.as_ref().is_some_and(|live| live.contains(dir));
    let kept: Vec<&Entry> = recorded
        .iter()
        .filter(|entry| {
            if is_live(&entry.dir) {
                return true;
            }
            let gone = settle(entry, record) == Outcome::Gone;
            if gone {
                remove_holder(&entry.dir);
            } else {
                tracing::warn!("the folder of an unfinished install is left");
            }
            !gone
        })
        .collect();
    if kept.len() != recorded.len() && write_json(record, &kept).is_err() {
        tracing::warn!("cannot update {RECORD}");
    }
}

/// The entries, for changing them. What a damaged record said is lost.
fn read(record: &Path) -> Result<Vec<Entry>> {
    match read_json(record) {
        Ok(entries) => Ok(entries.unwrap_or_default()),
        Err(Error::Json { .. }) => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// Whether a server is in the folder of `entry`, which is at `dir`, so that it
/// stays. It is logged.
fn has_server(record: &Path, entry: &Entry, dir: &Path, unfinished: bool) -> Result<bool> {
    let state = record.parent().unwrap_or(record);
    let holds = match entry.copy {
        true => holds_listed_server(state, dir)?,
        false => holds_made_server(state, dir, unfinished)?,
    };
    if holds {
        log_kept();
    }
    Ok(holds)
}

/// Removes what an entry of `record` names, if it is still that. A folder is opened without
/// following a link, compared, and emptied and removed through what is open.
fn settle(entry: &Entry, record: &Path) -> Outcome {
    match identity(&entry.dir) {
        Ok(found) if found == entry.id() => {
            // A server that is made has its `server.json` before its place.
            let stage = entry.dir.parent().and_then(Path::file_name);
            let unfinished = stage.is_some_and(|name| name == HOLDER);
            match has_server(record, entry, &entry.dir, unfinished) {
                Ok(false) => {}
                Ok(true) => return Outcome::Elsewhere,
                Err(_) => return Outcome::Held,
            }
            return match erase_resolved(&entry.dir, whole(found)) {
                Ok(()) => Outcome::Gone,
                // Reached through a link by now, or replaced just now.
                Err(Error::Changed { .. }) => Outcome::Elsewhere,
                Err(_) => Outcome::Held,
            };
        }
        Ok(_) => {}
        Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Outcome::Held,
    }
    if surely_gone(entry) {
        Outcome::Gone
    } else {
        Outcome::Elsewhere
    }
}

/// Whether the folder an entry names, which is not at its path, is surely gone:
/// its drive is there and has nothing of its number any more. One that was moved
/// is not gone, and nothing is known while its drive is away or another one has
/// its letter. Should a file system say so wrongly, only the entry is lost: the
/// folder stays, and nothing of anyone else is removed.
fn surely_gone(entry: &Entry) -> bool {
    // The nearest folder above that is there says which drive this is now.
    let volume = entry.dir.ancestors().skip(1).find_map(|folder| {
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder)
            .ok()
    });
    let same_drive = |volume: &File| id_of(volume).is_ok_and(|(number, ..)| number == entry.volume);
    let Some(volume) = volume.filter(same_drive) else {
        return false;
    };
    match open_number(&volume, entry.number) {
        // The number may have been given to something else since.
        Ok(found) => id_of(&found).is_ok_and(|found| found != entry.id()),
        Err(error) => error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32),
    }
}

/// What `erase` is to find: the folder of this identity.
fn whole(id: Identity) -> Stamp {
    Stamp { id, file: None }
}

/// Removes the `.installing` folder a stage was in, if it is empty: others may
/// be installing there. A link of that name is not ours, and Windows would
/// remove it whatever it leads to. It is removed by name, with no record of who
/// made it: Windows removes only an empty one, and an empty folder is no loss.
fn remove_holder(stage: &Path) {
    if let Some(holder) = stage.parent()
        && holder.file_name().is_some_and(|name| name == HOLDER)
        && is_folder(holder)
    {
        let _ = std::fs::remove_dir(holder);
    }
}

/// Whether there is a folder here itself, not a link to one.
pub(super) fn is_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|found| found.is_dir())
}
