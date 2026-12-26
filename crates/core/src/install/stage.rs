//! The folder a server is made in, `<parent>/.installing/<uuid>`, and the record
//! that lets the next start remove what a crash left of it.

use std::collections::HashSet;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_SHARING_VIOLATION,
};
use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

use super::file_error;
use crate::config::remove_scratches;
use crate::http::full_name;
use crate::model::Server;
use crate::paths::{Paths, dir_name, simplified};
use crate::store::{NewFolders, Store, read_json, write_json};
use crate::{Error, Result};

const HOLDER: &str = ".installing";
const RECORD: &str = "installing.json";
/// How long files that something holds open are waited for. Virus scanners do
/// that to new files for a while.
const HELD_LIMIT: Duration = Duration::from_secs(5);
const HELD_POLL: Duration = Duration::from_millis(100);
/// Longest path of a file that Java is told to start, in UTF-16 units. A program
/// cannot be started in a longer folder, whatever this Windows allows otherwise.
const MAX_PATH: usize = 259;
/// Room for a number behind a name that is taken by the time the server is made.
const NUMBER: usize = " (99)".len();

/// The folders this process installs to now. Held while the record is changed.
static LIVE: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn live() -> MutexGuard<'static, Option<HashSet<PathBuf>>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One folder and the record that names it.
#[derive(Clone)]
struct Place {
    dir: PathBuf,
    record: PathBuf,
    /// The folders above that were made for this install. Whoever is the last to
    /// let go of the place removes those still empty.
    _made: Arc<NewFolders>,
}

impl Place {
    /// Writes the folder down, before it is made.
    fn enter(&self) -> Result<()> {
        let mut live = live();
        let mut folders = match read_json::<Vec<PathBuf>>(&self.record) {
            Ok(folders) => folders.unwrap_or_default(),
            // What it said is lost either way.
            Err(Error::Json { .. }) => Vec::new(),
            Err(error) => return Err(error),
        };
        folders.push(self.dir.clone());
        write_json(&self.record, &folders)?;
        live.get_or_insert_default().insert(self.dir.clone());
        Ok(())
    }

    /// Removes the folder, trying for as long as `limit`, and then its entry. One
    /// that stays keeps its entry, for `clean_leftovers`.
    fn clear(&self, limit: Duration) -> bool {
        let start = Instant::now();
        let gone = loop {
            match remove(&self.dir) {
                Ok(()) => break true,
                Err(_) if start.elapsed() < limit => std::thread::sleep(HELD_POLL),
                Err(_) => break false,
            }
        };
        if gone {
            self.leave();
        }
        gone
    }

    fn leave(&self) {
        if let Some(holder) = self.dir.parent() {
            remove_holder(holder);
        }
        let mut live = live();
        let left = read_json::<Vec<PathBuf>>(&self.record).and_then(|folders| {
            let mut folders = folders.unwrap_or_default();
            folders.retain(|folder| *folder != self.dir);
            write_json(&self.record, &folders)
        });
        if left.is_err() {
            tracing::warn!("cannot update {RECORD}");
        }
        if let Some(live) = live.as_mut() {
            live.remove(&self.dir);
        }
    }

    /// The folder stays, and is this process's concern no longer.
    fn give_up(&self) {
        tracing::warn!("a folder of an install that ended is left for the next start");
        if let Some(live) = live().as_mut() {
            live.remove(&self.dir);
        }
    }
}

/// The folder a server is made in. Dropping it removes the folder, if it is
/// still there, and its entry in the record.
pub(super) struct Stage {
    place: Place,
    parent: PathBuf,
    settled: bool,
}

impl Stage {
    /// Makes a folder under `parent`, which is made too if it is missing.
    pub(super) fn new(paths: &Paths, store: &Store, parent: &Path) -> Result<Stage> {
        let unusable = |source: io::Error| match source.kind() {
            io::ErrorKind::StorageFull => Error::DiskFull { need: None },
            _ => Error::FolderNotWritable(parent.to_path_buf()),
        };
        let full = std::path::absolute(parent).map_err(unusable)?;
        let made = NewFolders::of(&full);
        std::fs::create_dir_all(&full).map_err(unusable)?;
        let parent = simplified(std::fs::canonicalize(&full).map_err(unusable)?);
        let holder = parent.join(HOLDER);
        let dir = holder.join(Uuid::new_v4().to_string());
        // Known now rather than after the download.
        store.check_folder(&dir)?;

        std::fs::create_dir_all(&paths.state).map_err(|source| file_error(&paths.state, source))?;
        let place = Place {
            dir,
            record: paths.state.join(RECORD),
            _made: Arc::new(made),
        };
        place.enter()?;
        // Removes the entry again if the folder cannot be made.
        let stage = Stage {
            place,
            parent,
            settled: false,
        };
        let mut tries = 0;
        loop {
            // With the folders above: another install that ended may have taken
            // those it made away.
            match std::fs::create_dir_all(&holder) {
                Err(error) if error.kind() == io::ErrorKind::NotFound && tries < 10 => {
                    tries += 1;
                    continue;
                }
                made => made.map_err(unusable)?,
            }
            // Through a link the server could not be moved to its place, and
            // cleaning up would touch what is not ours.
            if !is_folder(&holder) {
                return Err(unusable(io::ErrorKind::NotADirectory.into()));
            }
            match std::fs::create_dir(stage.dir()) {
                // Another install that ended took the empty folder away.
                Err(error) if error.kind() == io::ErrorKind::NotFound && tries < 10 => tries += 1,
                made => return made.map(|()| stage).map_err(unusable),
            }
        }
    }

    pub(super) fn dir(&self) -> &Path {
        &self.place.dir
    }

    /// Where a server called `name` would go now.
    fn target(&self, store: &Store, name: &str) -> PathBuf {
        let taken = |name: &str| {
            let dir = self.parent.join(name);
            // A listed server's folder may be missing for now.
            !is_missing(&dir) || matches!(store.check_folder(&dir), Err(Error::AlreadyListed(_)))
        };
        self.parent.join(dir_name(name, &taken))
    }

    /// Fails if Windows could not start a program with this folder, or that of the
    /// server called `name`, as the current one. `tool` is the file to be started
    /// here, if any, and `server` the one to be started there.
    pub(super) fn check_length(
        &self,
        store: &Store,
        name: &str,
        tool: Option<&str>,
        server: &str,
    ) -> Result<()> {
        let units = |path: &Path| path.as_os_str().encode_wide().count();
        let fits = |dir: &Path, file: &str, spare: usize| {
            units(dir) + spare + 1 + file.encode_utf16().count() <= MAX_PATH
        };
        let target = self.target(store, name);
        if tool.is_none_or(|tool| fits(self.dir(), tool, 0)) && fits(&target, server, NUMBER) {
            Ok(())
        } else {
            Err(Error::PathTooLong(self.parent.clone()))
        }
    }

    /// Gives the folder, which has its `server.json`, a name of its own beside the
    /// other servers and lists it. If that fails the folder is back, or gone.
    pub(super) async fn publish(
        &self,
        store: &Store,
        name: &str,
        cancel: &CancellationToken,
    ) -> Result<Server> {
        let start = Instant::now();
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let target = self.target(store, name);
            let error = match move_new(self.dir(), &target) {
                // Listed at once: nothing can come between.
                Ok(()) => match store.adopt(&target) {
                    Ok(server) => return Ok(server),
                    Err(error) => {
                        take_back(&target, self.dir()).await;
                        return Err(error);
                    }
                },
                Err(error) => error,
            };
            let code = error.raw_os_error().unwrap_or_default() as u32;
            let passing = [
                // Someone took the name just now.
                ERROR_ALREADY_EXISTS,
                ERROR_FILE_EXISTS,
                // Something holds a file open.
                ERROR_ACCESS_DENIED,
                ERROR_SHARING_VIOLATION,
            ];
            if !passing.contains(&code) || start.elapsed() > HELD_LIMIT {
                return Err(file_error(&target, error));
            }
            tokio::time::sleep(HELD_POLL).await;
        }
    }

    /// Removes the folder without holding up the other tasks. It goes on even if
    /// the caller does not wait for it.
    pub(super) async fn discard(mut self) {
        let removing = tokio::task::spawn_blocking(move || self.settle(HELD_LIMIT));
        if removing.await.is_err() {
            tracing::warn!("removing the folder of an install broke off");
        }
    }

    fn settle(&mut self, limit: Duration) {
        self.settled = true;
        if !self.place.clear(limit) {
            self.place.give_up();
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if self.settled || self.place.clear(Duration::ZERO) {
            return;
        }
        // Waiting here would hold up whatever else this thread does.
        let place = self.place.clone();
        std::thread::spawn(move || {
            if !place.clear(HELD_LIMIT) {
                place.give_up();
            }
        });
    }
}

/// Undoes a move, or removes the folder where that is not possible.
async fn take_back(target: &Path, dir: &Path) {
    if move_new(target, dir).is_ok() {
        return;
    }
    let target = target.to_path_buf();
    let removing = tokio::task::spawn_blocking(move || {
        let start = Instant::now();
        while remove(&target).is_err() {
            if start.elapsed() > HELD_LIMIT {
                tracing::warn!("the folder of a server that could not be listed stays");
                break;
            }
            std::thread::sleep(HELD_POLL);
        }
    });
    let _ = removing.await;
}

/// Removes what installs that were cut off left behind: the folders the record
/// names, if they lie directly in a folder called `.installing`, and all that is
/// in the default one. Links are removed, never followed. None of these is
/// removed if the record cannot be read. The folders that runs for the settings
/// left among the temporary files go too.
pub fn clean_leftovers(paths: &Paths) {
    remove_scratches(&paths.tmp);
    let record = paths.state.join(RECORD);
    let live = live();
    let recorded = match read_json::<Vec<PathBuf>>(&record) {
        Ok(folders) => folders.unwrap_or_default(),
        Err(_) => {
            tracing::warn!("cannot read {RECORD}, so nothing is cleaned up");
            return;
        }
    };
    let is_live = |dir: &Path| live.as_ref().is_some_and(|live| live.contains(dir));

    let mut kept = Vec::new();
    for dir in &recorded {
        if is_live(dir) || (is_ours(dir) && !clean(dir)) {
            kept.push(dir.clone());
        }
    }
    // Spelled as the folders in use are: the parent first, since with the holder
    // it can be long enough to keep its prefix.
    let servers = std::fs::canonicalize(&paths.servers);
    let default = servers
        .map_or_else(|_| paths.servers.clone(), simplified)
        .join(HOLDER);
    if is_folder(&default) {
        for entry in std::fs::read_dir(&default).into_iter().flatten().flatten() {
            let dir = entry.path();
            if !is_live(&dir) {
                clean(&dir);
            }
        }
        remove_holder(&default);
    }
    if kept != recorded && write_json(&record, &kept).is_err() {
        tracing::warn!("cannot update {RECORD}");
    }
}

/// Whether a recorded folder is one an install could have made.
fn is_ours(dir: &Path) -> bool {
    let plain = dir.is_absolute()
        && dir
            .components()
            .all(|part| !matches!(part, Component::ParentDir | Component::CurDir));
    let holder = dir.parent();
    let ours = plain
        && holder.is_some_and(|holder| {
            holder.file_name().is_some_and(|name| name == HOLDER)
                // One that is missing, as with its drive, has nothing to remove.
                && (is_missing(holder) || is_folder(holder))
        });
    if !ours {
        tracing::warn!("{RECORD} names a folder that is no install's");
    }
    ours
}

/// Removes one leftover. `false` if it is, or may be, still there.
fn clean(dir: &Path) -> bool {
    let removed = remove(dir).is_ok();
    if !removed {
        tracing::warn!("cannot remove the folder of an unfinished install");
    }
    let Some(holder) = dir.parent() else {
        return removed;
    };
    remove_holder(holder);
    // Without the folder above, such as on a drive that is not plugged in, a
    // missing folder says nothing.
    removed && holder.parent().is_some_and(Path::exists)
}

/// Removes an `.installing` folder that is empty: others may be installing there.
/// A link of that name is not ours, and Windows would remove it whatever it leads
/// to.
fn remove_holder(holder: &Path) {
    if is_folder(holder) {
        let _ = std::fs::remove_dir(holder);
    }
}

/// Removes the file or folder at `path`, if there is one. Links are removed, not
/// followed, also inside a folder.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    let removed = std::fs::symlink_metadata(path).and_then(|found| {
        if found.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            // A link to a folder is removed as a folder.
            std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
        }
    });
    match removed {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// `remove` that waits a while for files something holds open.
pub(crate) async fn remove_patiently(path: &Path) -> Result<()> {
    let start = Instant::now();
    loop {
        match remove(path) {
            Err(_) if start.elapsed() < HELD_LIMIT => tokio::time::sleep(HELD_POLL).await,
            result => return result.map_err(|source| file_error(path, source)),
        }
    }
}

/// Whether there is a folder here itself, not a link to one.
fn is_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|found| found.is_dir())
}

fn is_missing(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Moves a folder on its drive, to a name that is not in use. `std::fs::rename`
/// would replace an empty folder.
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (full_name(from)?, full_name(to)?);
    // SAFETY: both names end in a zero and outlive the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The folder below the servers can be too long for the plain spelling when
    /// the one above is not.
    #[test]
    fn cleaning_knows_a_folder_in_use_however_long_its_path_is() {
        let root = tempfile::tempdir().unwrap();
        let mut paths = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
        let full = simplified(std::fs::canonicalize(root.path()).unwrap());
        let left = 255 - full.as_os_str().len() - 2;
        paths.servers = full
            .join("d".repeat(left / 2))
            .join("e".repeat(left - left / 2));
        let store = Store::open(&paths).unwrap();
        let stage = Stage::new(&paths, &store, &paths.servers).unwrap();

        clean_leftovers(&paths);

        assert!(stage.dir().is_dir());
        drop(stage);
        assert!(!paths.servers.exists());
    }
}
