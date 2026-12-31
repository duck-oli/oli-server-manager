//! The server folder, looked at and changed from the app.
//!
//! The server folder is the very one that was there when `ServerFiles` was
//! opened; should something else take its place, everything is refused.
//!
//! Nothing is reached through a link or another reparse point: every folder on
//! the way to a place is checked and then held open while the place is worked
//! on, so that none of them can be turned into a link meanwhile. What is
//! trashed or replaced goes to the Recycle Bin; only what the bin refuses can be
//! deleted for good, and only on request.

mod bin;
mod guard;
pub(crate) mod handles;
#[cfg(test)]
mod tests;
mod text;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::{File, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use encoding_rs::EUC_KR;
use tempfile::TempDir;
use trash::TrashItem;

use self::bin::{Instead, RecycleBin, Refused, WindowsBin, moved_item, now};
use self::guard::{Guards, unlocked};
use self::handles::{
    Copied, Identity, Place, Root, Stamp, copy, erase, failed, held_by_another, hold, identity,
    is_link, long_name, look, move_new, name_of, open_unwritable, read_bounded, read_start, stamp,
    take_back,
};
use self::text::{BOM, decode, digest, starts_as_text};
use crate::config;
use crate::http::handle;
use crate::model::{LaunchSpec, Server};
use crate::paths::is_file_name;
use crate::store::{
    Expected, folder_key, holds_listed_server, may_remove, persist_unchanged, stage,
};
use crate::{Error, Result};

pub(crate) use self::guard::runs_elsewhere;
pub use self::guard::{Guard, LockReason};
pub(crate) use self::handles::open_plain;
pub use self::handles::{HeldFolder, own_bin, pin};
pub use self::text::{MAX_TEXT_BYTES, TextEncoding, TextFile, check_syntax};

/// Takes what is trashed in the place of the Recycle Bin, see
/// [`Options::bin`](crate::backup::service::Options::bin).
pub type Recycle = dyn Fn(&Path) -> std::io::Result<()> + Send + Sync;

/// The most entries one search looks at, so that a huge world does not hang it.
const MAX_SEARCHED: usize = 100_000;

/// Begins the name of the folder an import copies into first.
pub(crate) const STAGE_PREFIX: &str = ".mcsm-import-";

/// The folder in a server's in which a backup is unpacked before it is put back,
/// and what it takes the place of is kept until that is done. It is the app's own,
/// neither shown nor to be changed from here.
pub(crate) const RESTORE_DIR: &str = ".mcsm-restore";

/// A place inside a server's folder, with `/` between the names. Empty is the
/// folder itself.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RelPath(String);

impl RelPath {
    pub fn root() -> RelPath {
        RelPath(String::new())
    }

    /// Takes only names Windows keeps as they are, so that no path can leave the
    /// folder.
    pub fn parse(s: &str) -> Result<RelPath> {
        if s.is_empty() || s.split('/').all(is_file_name) {
            Ok(RelPath(s.to_string()))
        } else {
            Err(Error::BadName(s.to_string()))
        }
    }

    pub fn join(&self, name: &str) -> Result<RelPath> {
        if !is_file_name(name) {
            return Err(Error::BadName(name.to_string()));
        }
        Ok(RelPath(if self.0.is_empty() {
            name.to_string()
        } else {
            format!("{}/{name}", self.0)
        }))
    }

    pub fn parent(&self) -> Option<RelPath> {
        if self.0.is_empty() {
            return None;
        }
        let parent = self.0.rsplit_once('/').map_or("", |(parent, _)| parent);
        Some(RelPath(parent.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The last name, which is empty for the folder itself.
    pub fn name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or_default()
    }

    fn parts(&self) -> impl Iterator<Item = &str> {
        self.0.split('/').filter(|part| !part.is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    Text,
    Other,
    /// A link or another reparse point, which is never entered.
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub kind: EntryKind,
    /// `None` for folders and links.
    pub size: Option<u64>,
    pub modified: SystemTime,
    pub guard: Guard,
}

/// What an import does with a name that is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnConflict {
    /// Writes nothing and says which names are taken.
    Ask,
    /// Sends what is there to the Recycle Bin.
    Replace,
    /// Adds a number to the new name.
    KeepBoth,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Imported {
    Done {
        added: Vec<RelPath>,
        /// Links found in the copied folders, which were left out.
        skipped: Vec<String>,
    },
    /// The names that are taken. Nothing was written.
    Conflicts(Vec<String>),
}

/// What one call to [`ServerFiles::trash`] moved.
#[derive(Debug, Clone)]
pub struct Undo {
    /// The server folder these came from.
    root: Identity,
    items: Vec<Trashed>,
}

impl Undo {
    /// Keeps only the relative paths reported in `Error::LeftInRecycleBin`
    /// after an attempted undo.
    pub fn retain_pending(&mut self, paths: &[String]) {
        self.items
            .retain(|item| paths.iter().any(|path| path == item.at.as_str()));
    }
}

#[derive(Debug, Clone)]
struct Trashed {
    /// Where it was, by the names on disk.
    at: RelPath,
    was: PathBuf,
    /// Seconds since 1970 just before and just after it was moved.
    since: i64,
    until: i64,
    /// Its item in the bin, when that could be told for certain.
    item: Option<TrashItem>,
}

/// Something a removal is to take, as it was checked.
struct Chosen<'a> {
    /// The names below the server folder, in lowercase.
    key: Vec<String>,
    at: &'a RelPath,
    /// As it was before anything was done with it.
    stamp: Stamp,
}

/// Something `import` is to copy.
struct Incoming {
    source: PathBuf,
    /// The name it gets.
    name: String,
    /// What it replaces, as it was when the guards were checked, and its guard.
    replaces: Option<(Stamp, Guard)>,
}

/// What became of the first step of an import.
pub enum CopiedIn {
    /// The names that are taken. Nothing was written.
    Conflicts(Vec<String>),
    Ready(Box<Import>),
}

/// Copies that stand beside the places they are to go to. Dropping this removes
/// them.
pub struct Import {
    // First, so that it goes while the folder it is in is still held.
    staging: Staging,
    into: RelPath,
    /// The server folder that was copied into.
    root: Identity,
    place: Place,
    _held: File,
    incoming: Vec<Incoming>,
    made: Vec<Copied>,
    skipped: Vec<String>,
}

/// The folder of the copies. Dropping it removes it with all that is in it, unless a
/// server is.
pub(crate) struct Staging {
    /// Only taken by the drop.
    dir: Option<TempDir>,
    /// Where the list of servers is, if there is one.
    state: Option<PathBuf>,
    /// Only a listed server in it keeps it: see [`Staging::for_unpacked`].
    only_listed: bool,
}

impl Staging {
    /// For what is unpacked, where a file of any name is one of the things it
    /// was unpacked from, also a `server.json`, and goes with the rest.
    pub(crate) fn for_unpacked(mut self) -> Staging {
        self.only_listed = true;
        self
    }

    /// A new one in `folder`, under a name that says it is the app's.
    pub(crate) fn new(folder: &Path, state: Option<PathBuf>) -> Result<Staging> {
        let made = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .tempdir_in(folder)
            // Not `failed`: a handle held on the folder would look like use.
            .map_err(|source| Error::Io {
                path: folder.to_path_buf(),
                source,
            })?;
        Ok(Staging {
            dir: Some(made),
            state,
            only_listed: false,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        self.dir.as_ref().map_or(Path::new(""), TempDir::path)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let Some(dir) = self.dir.take() else {
            return;
        };
        // Without a list, that of nowhere: there is none in the folder.
        let state = self.state.as_deref().unwrap_or(dir.path());
        let may_go = match self.only_listed {
            true => matches!(holds_listed_server(state, dir.path()), Ok(false)),
            false => may_remove(state, dir.path()),
        };
        if !may_go {
            let _ = dir.keep();
        }
    }
}

/// The server folder, checked to be the one that was opened, and held.
struct Entered<'a> {
    root: &'a Root,
    _held: File,
}

pub struct ServerFiles {
    dir: PathBuf,
    /// The id of the server, by which the log names it.
    id: String,
    /// What `dir` led to when this was opened.
    root: std::io::Result<Root>,
    running: bool,
    /// The files the server is started with, as lowercase names.
    launch: Vec<Vec<String>>,
    /// The world the running server was started with.
    started: Option<String>,
    /// Where the list of servers is.
    state: Option<PathBuf>,
    bin: Box<dyn RecycleBin>,
    /// What the bin would not take, by place.
    refused: Mutex<HashMap<Vec<String>, Stamp>>,
    /// Items seen in the bin before, which no later call can have put there.
    known: Mutex<HashSet<OsString>>,
    /// Puts a file in the place of one that is open. Tests replace it.
    swap: fn(&File, &Path) -> std::io::Result<()>,
}

impl ServerFiles {
    /// `running` decides what is locked, so it is opened anew when that changes.
    ///
    /// The folder may lie behind a link. Where it really is, and which folder
    /// that is, are settled here for good: every call is refused with
    /// [`Error::RootChanged`] once something else is there. What goes wrong here
    /// comes out of the first call.
    pub fn open(server: &Server, running: bool) -> ServerFiles {
        let files = match &server.config.launch {
            LaunchSpec::Jar { file } => std::slice::from_ref(file),
            LaunchSpec::ArgFiles { files } => files,
        };
        let launch = files
            .iter()
            .map(|file| {
                file.split(['/', '\\'])
                    .filter(|part| !matches!(*part, "" | "."))
                    .map(str::to_lowercase)
                    .collect()
            })
            .collect();
        ServerFiles {
            dir: server.dir.clone(),
            id: server.config.id.clone(),
            root: Root::find(&server.dir),
            running,
            launch,
            started: None,
            state: None,
            bin: Box::new(WindowsBin),
            refused: Mutex::default(),
            known: Mutex::default(),
            swap: handle::rename,
        }
    }

    /// Tells where the list of servers is, so that none is removed with the copies of
    /// an import.
    pub(crate) fn with_list_in(mut self, state: &Path) -> ServerFiles {
        self.state = Some(state.to_path_buf());
        self
    }

    /// Puts `bin` in the place of the Recycle Bin.
    pub(crate) fn with_bin(mut self, bin: Arc<Recycle>) -> ServerFiles {
        self.bin = Box::new(Instead(bin));
        self
    }

    /// Adds the world a running server was started with, which may no longer be
    /// the one the settings name. It is guarded like that one. A name that
    /// leaves the server folder is ignored.
    pub fn with_world(mut self, level_name: &str) -> ServerFiles {
        self.started = config::world_path(level_name);
        self
    }

    /// Folders first, then names ignoring case.
    pub fn list(&self, dir: &RelPath) -> Result<Vec<FileEntry>> {
        let entered = self.enter()?;
        let place = self.place(dir)?;
        let _held = hold(&place.path)?;
        let guards = self.guards(&entered);
        let mut found = Vec::new();
        let read = std::fs::read_dir(&place.path).map_err(|error| failed(&place.path, error))?;
        for entry in read {
            let entry = entry.map_err(|error| failed(&place.path, error))?;
            // It may be gone by now.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let mut key = place.key.clone();
            key.push(name.to_lowercase());
            if is_hidden(&key) {
                continue;
            }
            let mut described = describe(&guards, &entry.path(), &key, name, &meta);
            // The folder it is in tells of a change of this one a moment late.
            if described.kind == EntryKind::Dir
                && let Some(written) = handles::written_at(&entry.path())
            {
                described.modified = written;
            }
            found.push(described);
        }
        found.sort_by_cached_key(|entry| {
            (
                entry.kind != EntryKind::Dir,
                entry.name.to_lowercase(),
                entry.name.clone(),
            )
        });
        Ok(found)
    }

    /// Entries whose name holds `query`, ignoring case, those nearest the top
    /// first. Stops at `limit` hits, or after looking at 100,000 entries.
    pub fn search(&self, query: &str, limit: usize) -> Vec<(RelPath, FileEntry)> {
        self.search_within(query, limit, MAX_SEARCHED)
    }

    fn search_within(&self, query: &str, limit: usize, most: usize) -> Vec<(RelPath, FileEntry)> {
        self.search_with(query, limit, most, |_| {})
    }

    /// `before_folder` runs before each folder is gone to, so that a test can
    /// change the way there.
    fn search_with(
        &self,
        query: &str,
        limit: usize,
        most: usize,
        mut before_folder: impl FnMut(&RelPath),
    ) -> Vec<(RelPath, FileEntry)> {
        let mut found = Vec::new();
        let query = query.to_lowercase();
        if query.is_empty() || limit == 0 {
            return found;
        }
        let Ok(entered) = self.enter() else {
            return found;
        };
        let guards = self.guards(&entered);
        let mut left = most;
        let mut folders = VecDeque::from([RelPath::root()]);
        while let Some(at) = folders.pop_front() {
            before_folder(&at);
            // By its path below the server folder again, through the same
            // checks: a folder on the way may have become a link meanwhile. One
            // that cannot be held, or read, is passed over.
            let Ok(place) = self.place(&at) else {
                continue;
            };
            let Ok(_held) = hold(&place.path) else {
                continue;
            };
            let Ok(entries) = std::fs::read_dir(&place.path) else {
                continue;
            };
            for entry in entries {
                if left == 0 {
                    return found;
                }
                left -= 1;
                let Ok(entry) = entry else { continue };
                let Ok(meta) = entry.metadata() else { continue };
                let name = entry.file_name().to_string_lossy().into_owned();
                // What no path can name could not be opened from the result.
                let Ok(at) = at.join(&name) else { continue };
                let mut key = place.key.clone();
                key.push(name.to_lowercase());
                if is_hidden(&key) {
                    continue;
                }
                if key.last().is_some_and(|name| name.contains(&query)) {
                    let described = describe(&guards, &entry.path(), &key, name, &meta);
                    found.push((at.clone(), described));
                    if found.len() == limit {
                        return found;
                    }
                }
                if !is_link(&meta) && meta.is_dir() {
                    folders.push_back(at);
                }
            }
        }
        found
    }

    /// Makes one folder. The folder it goes into must be there.
    pub fn create_dir(&self, at: &RelPath) -> Result<()> {
        let entered = self.enter()?;
        let place = self.place(at)?;
        self.guards(&entered).not_the_apps(&place.key, at.name())?;
        if place.meta.is_some() {
            return Err(Error::Exists {
                name: at.name().to_string(),
            });
        }
        std::fs::create_dir(&place.path).map_err(|error| failed(&place.path, error))
    }

    /// Gives an entry another name in the same folder, never over another one.
    /// A link is renamed itself. For a world of a stopped server the screen asks
    /// first, going by [`FileEntry::guard`].
    pub fn rename(&self, from: &RelPath, name: &str) -> Result<()> {
        if !is_file_name(name) {
            return Err(Error::BadName(name.to_string()));
        }
        if *from == RelPath::root() {
            return Err(Error::RootFolder);
        }
        let entered = self.enter()?;
        let place = self.place(from)?;
        place.existing()?;
        let guards = self.guards(&entered);
        unlocked(guards.at(&place.key, place.folder()), from.name())?;
        // The new name must not be one that is the app's.
        let mut key = place.key.clone();
        if let Some(last) = key.last_mut() {
            *last = name.to_lowercase();
        }
        guards.not_the_apps(&key, name)?;
        move_new(&place.path, &place.path.with_file_name(name))
    }

    /// Moves entries to the Recycle Bin; of a link only the link goes. All of
    /// them are checked before the first is moved. When one cannot be moved, or
    /// something else has taken its place, those moved before it are brought
    /// back and the error is returned. Any that cannot be brought back stay in
    /// the bin and are named by [`Error::LeftInRecycleBin`] instead.
    pub fn trash(&self, paths: &[RelPath], confirmed: bool) -> Result<Undo> {
        let entered = self.enter()?;
        let chosen = self.removable(&entered, paths, confirmed)?;
        self.move_to_bin(&entered, chosen)
    }

    /// [`ServerFiles::trash`] without its guards, for one who has seen to it
    /// that the server uses none of these. Each comes with what it was when the
    /// user was asked: [`Error::Changed`] if something else is there by now.
    pub(crate) fn trash_checked(&self, paths: &[(RelPath, Identity)]) -> Result<()> {
        let entered = self.enter()?;
        let mut chosen = Vec::with_capacity(paths.len());
        for (at, seen) in paths {
            let place = self.place(at)?;
            place.existing()?;
            let stamp = stamp(&place.path)?;
            if stamp.id != *seen {
                return Err(Error::Changed {
                    name: at.name().to_string(),
                });
            }
            chosen.push(Chosen {
                key: place.key,
                at,
                stamp,
            });
        }
        self.move_to_bin(&entered, chosen).map(drop)
    }

    /// Moves what was checked, all of it or nothing.
    fn move_to_bin(&self, entered: &Entered, chosen: Vec<Chosen>) -> Result<Undo> {
        let mut moved = Vec::with_capacity(chosen.len());
        let mut failure = None;
        for item in chosen {
            match self.recycle(item.at, item.stamp.id) {
                Ok(trashed) => moved.push(trashed),
                Err(error) => {
                    if matches!(error, Error::NoRecycleBin { .. }) {
                        // What was there before the shell was asked.
                        self.refused().insert(item.key, item.stamp);
                    }
                    failure = Some(error);
                    break;
                }
            }
        }
        self.identify(&mut moved);
        if let Some(error) = failure {
            let left = self.bring_back(moved);
            return Err(if left.is_empty() {
                error
            } else {
                Error::LeftInRecycleBin { names: left }
            });
        }
        Ok(Undo {
            root: entered.root.id,
            items: moved,
        })
    }

    /// Deletes for good what [`ServerFiles::trash`] answered
    /// [`Error::NoRecycleBin`] for. The screen must have said that it will be
    /// gone for good, and asked, before this is called.
    ///
    /// It takes only what the bin refused through this very `ServerFiles`,
    /// while the same file or folder is at that place, a file also with the same
    /// size and time of last write; for anything else it is
    /// [`Error::BinWouldTake`] and nothing is touched. As in Explorer, the yes
    /// for a folder covers the folder with all it holds at the moment of
    /// deleting, also what was put into it since. What has to match is the
    /// folder itself, or the file. `trash` tries no more
    /// after the first refusal, so of several paths each is trashed on its own
    /// to learn which are refused.
    ///
    /// The checks are those of `trash`, and links are removed, never followed.
    /// When it stops halfway, [`Error::NotDeleted`] names what is left.
    pub fn delete_for_good(&self, paths: &[RelPath], confirmed: bool) -> Result<()> {
        self.delete_for_good_with(paths, confirmed, || {})
    }

    /// `before_delete` runs between the checks and the first deletion, so that a
    /// test can lock a file there.
    fn delete_for_good_with(
        &self,
        paths: &[RelPath],
        confirmed: bool,
        before_delete: impl FnOnce(),
    ) -> Result<()> {
        let entered = self.enter()?;
        let chosen = self.removable(&entered, paths, confirmed)?;
        for item in &chosen {
            if self.refused().get(&item.key) != Some(&item.stamp) {
                return Err(Error::BinWouldTake {
                    name: item.at.name().to_string(),
                });
            }
        }
        // Nothing is deleted while something among them is in use.
        for item in &chosen {
            erase(&self.place(item.at)?.path, item.stamp, false)?;
        }
        before_delete();
        for (index, item) in chosen.iter().enumerate() {
            let done = self
                .place(item.at)
                .and_then(|place| erase(&place.path, item.stamp, true));
            if let Err(error) = done {
                let left = chosen[index..].iter();
                return Err(Error::NotDeleted {
                    names: left.map(|item| item.at.as_str().to_string()).collect(),
                    source: Box::new(error),
                });
            }
            self.refused().remove(&item.key);
        }
        Ok(())
    }

    /// Brings back what was trashed, into the server folder it came from: any
    /// other is [`Error::OtherFolder`]. When something is where one of them was,
    /// nothing is brought back. What cannot be told apart in the bin stays there
    /// and is named by [`Error::LeftInRecycleBin`].
    pub fn undo(&self, u: Undo) -> Result<()> {
        let entered = self.enter()?;
        if u.root != entered.root.id {
            return Err(Error::OtherFolder);
        }
        for trashed in u.items.iter().filter(|trashed| trashed.item.is_some()) {
            match self.place(&trashed.at) {
                Ok(place) if place.meta.is_some() => {
                    return Err(Error::Exists {
                        name: trashed.at.name().to_string(),
                    });
                }
                Ok(_) => {}
                // Its folder is gone too, and is made again.
                Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let left = self.bring_back(u.items);
        if left.is_empty() {
            Ok(())
        } else {
            Err(Error::LeftInRecycleBin { names: left })
        }
    }

    /// Copies files and folders in, both steps in one: `copy_in` and `publish`. For
    /// one who asked no user anything before.
    pub fn import(
        &self,
        sources: &[PathBuf],
        into: &RelPath,
        on_conflict: OnConflict,
    ) -> Result<Imported> {
        match self.copy_in(sources, into, on_conflict, None)? {
            CopiedIn::Conflicts(names) => Ok(Imported::Conflicts(names)),
            CopiedIn::Ready(import) => self.publish(*import),
        }
    }

    /// Copies files and folders from anywhere into a folder of the server. Links
    /// inside a copied folder are left out. Everything is checked before the
    /// first write, and copied under other names before anything is replaced, so
    /// that a failed call leaves the folder as it was.
    ///
    /// A name that is taken is the one the thing there has on disk, also when a
    /// source is named by its short form. Something else than was checked is not
    /// replaced. A failed call deletes only what it put there, piece by piece:
    /// what was exchanged, added or written since stays where it is, and the
    /// entries holding any of it are named by [`Error::NotTakenBack`].
    ///
    /// `server.json` is never replaced. Replacing a world of a stopped server is
    /// asked about by the screen, going by [`FileEntry::guard`].
    ///
    /// This is the first step: the copies stand beside where they are to go, and
    /// nothing else has changed. It can take long, and the server may do anything
    /// meanwhile. `shown` are the entries of `into` as the user saw them who said
    /// yes to replacing some: one that is another by now is [`Error::Changed`].
    pub fn copy_in(
        &self,
        sources: &[PathBuf],
        into: &RelPath,
        on_conflict: OnConflict,
        shown: Option<&[FileEntry]>,
    ) -> Result<CopiedIn> {
        let entered = self.enter()?;
        let place = self.place(into)?;
        let held = hold(&place.path)?;
        let guards = self.guards(&entered);
        let real_into = folder_key(&place.path);

        let mut incoming = Vec::with_capacity(sources.len());
        let mut conflicts = Vec::new();
        let mut taken = HashSet::new();
        for source in sources {
            let source = std::path::absolute(source).map_err(|error| failed(source, error))?;
            let meta =
                std::fs::symlink_metadata(&source).map_err(|error| failed(&source, error))?;
            let mut name = source
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| is_file_name(name))
                .ok_or_else(|| Error::BadName(name_of(&source)))?
                .to_string();
            if is_link(&meta) {
                return Err(Error::Link { name });
            }
            if meta.is_dir() {
                let real =
                    std::fs::canonicalize(&source).map_err(|error| failed(&source, error))?;
                if real_into.starts_with(&folder_key(&real)) {
                    return Err(Error::IntoItself { name });
                }
            }

            let mut existing = look(&place.path, &name)?;
            // A short name stands for the long one, which is what is there.
            if let Some(found) = &existing
                && found.name.to_lowercase() != name.to_lowercase()
            {
                name.clone_from(&found.name);
            }
            let twin = !taken.insert(name.to_lowercase());
            if existing.is_some() || twin {
                match on_conflict {
                    OnConflict::Ask => {
                        conflicts.push(name);
                        continue;
                    }
                    // One of the two would be lost.
                    OnConflict::Replace if twin => return Err(Error::Exists { name }),
                    OnConflict::Replace => {}
                    OnConflict::KeepBoth => {
                        name = free_name(&name, meta.is_dir(), |candidate| {
                            taken.contains(&candidate.to_lowercase())
                                || std::fs::symlink_metadata(place.path.join(candidate)).is_ok()
                        });
                        taken.insert(name.to_lowercase());
                        existing = None;
                    }
                }
            }
            let mut key = place.key.clone();
            key.push(name.to_lowercase());
            let replaces = match &existing {
                Some(found) => {
                    let guard = guards.at(&key, found.folder.as_deref());
                    unlocked(guard, &name)?;
                    let there = place.path.join(&found.name);
                    // Before it is compared, so that no change goes unseen.
                    let stamp = stamp(&there)?;
                    if shown.is_some_and(|shown| !is_shown(shown, &guards, &there, &key)) {
                        return Err(Error::Changed { name });
                    }
                    Some((stamp, guard))
                }
                // `server.json` is not written even where there is none.
                None => {
                    guards.not_the_apps(&key, &name)?;
                    None
                }
            };
            incoming.push(Incoming {
                source,
                name,
                replaces,
            });
        }
        if !conflicts.is_empty() {
            return Ok(CopiedIn::Conflicts(conflicts));
        }

        // Dropping the stage removes whatever is left in it.
        let staging = Staging::new(&place.path, self.state.clone())?;
        let mut skipped = Vec::new();
        let mut made = Vec::with_capacity(incoming.len());
        for (index, item) in incoming.iter().enumerate() {
            made.push(copy(
                &item.source,
                &staging.path().join(index.to_string()),
                &mut skipped,
            )?);
        }

        Ok(CopiedIn::Ready(Box::new(Import {
            staging,
            into: into.clone(),
            root: entered.root.id,
            place,
            _held: held,
            incoming,
            made,
            skipped,
        })))
    }

    /// The second step of an import: moves the copies to their places, and what they
    /// replace to the Recycle Bin. Nothing is touched, and the copies go, if what is
    /// there or what guards it is not as it was before the copying.
    ///
    /// Whoever calls this sees to it that the server is not started meanwhile.
    pub fn publish(&self, import: Import) -> Result<Imported> {
        let entered = self.enter()?;
        if entered.root.id != import.root {
            return Err(Error::RootChanged(self.dir.clone()));
        }
        let guards = self.guards(&entered);
        let Import {
            staging,
            into,
            place,
            _held,
            incoming,
            made,
            skipped,
            ..
        } = import;
        for item in &incoming {
            let name = || item.name.clone();
            let mut key = place.key.clone();
            key.push(item.name.to_lowercase());
            match (item.replaces, look(&place.path, &item.name)?) {
                (None, None) => guards.not_the_apps(&key, &item.name)?,
                (Some((was, guard)), Some(found)) => {
                    let now = guards.at(&key, found.folder.as_deref());
                    unlocked(now, &item.name)?;
                    if now != guard || stamp(&place.path.join(&item.name))? != was {
                        return Err(Error::Changed { name: name() });
                    }
                }
                _ => return Err(Error::Changed { name: name() }),
            }
        }

        let mut added = Vec::with_capacity(incoming.len());
        let mut placed = Vec::new();
        let mut replaced = Vec::new();
        for ((index, item), mut copied) in incoming.iter().enumerate().zip(made) {
            let staged = staging.path().join(index.to_string());
            let to = place.path.join(&item.name);
            let step = (|| {
                let at = into.join(&item.name)?;
                // What has appeared since the check is not replaced: the rename
                // below refuses it.
                if let Some((checked, _)) = item.replaces
                    && std::fs::symlink_metadata(&to).is_ok()
                {
                    if stamp(&to)? != checked {
                        return Err(Error::Changed {
                            name: item.name.clone(),
                        });
                    }
                    replaced.push(self.recycle(&at, checked.id)?);
                }
                move_new(&staged, &to)?;
                Ok(at)
            })();
            match step {
                Ok(at) => {
                    note_published(&mut copied, &to);
                    added.push(at.clone());
                    placed.push((at, to, copied));
                }
                Err(error) => {
                    // The new ones are deleted, the old ones come out of the
                    // bin.
                    let mut kept = Vec::new();
                    for (at, to, copied) in placed.into_iter().rev() {
                        if !take_back(&to, &copied) {
                            let name = at.name();
                            tracing::warn!(file = %name, "cannot take back an imported file");
                            kept.push(at.as_str().to_string());
                        }
                    }
                    self.identify(&mut replaced);
                    let in_bin = self.bring_back(replaced);
                    return Err(if !kept.is_empty() {
                        Error::NotTakenBack {
                            names: kept,
                            in_bin,
                            source: Box::new(error),
                        }
                    } else if !in_bin.is_empty() {
                        Error::LeftInRecycleBin { names: in_bin }
                    } else {
                        error
                    });
                }
            }
        }
        Ok(Imported::Done { added, skipped })
    }

    /// Reads a file as UTF-8 or else CP949.
    pub fn read_text(&self, p: &RelPath) -> Result<TextFile> {
        let place = self.place(p)?;
        let bytes = read_bounded(&place.path)?;
        let not_text = || Error::NotText {
            name: p.name().to_string(),
        };
        let (mut text, encoding) = decode(&bytes).ok_or_else(not_text)?;
        let crlf = text.contains("\r\n")
            && text.matches('\n').count() == text.matches("\r\n").count()
            && !text.contains("\r\r\n");
        if crlf {
            text = text.replace("\r\n", "\n");
        }
        Ok(TextFile {
            text,
            encoding,
            crlf,
            digest: digest(&bytes),
        })
    }

    /// Replaces the text of a file in the encoding and line endings of
    /// `original`, unless the file is no longer what was read. No backup is
    /// kept. Nobody can write to the file between that comparison and the
    /// replacement, where the file system can replace an open file. For a CP949
    /// file that cannot hold the text this is
    /// [`Error::NeedsUtf8`]; with the encoding of `original` changed to
    /// [`TextEncoding::Utf8`] it is written as UTF-8.
    pub fn write_text(&self, p: &RelPath, original: &TextFile, text: &str) -> Result<TextFile> {
        self.write_text_with(p, original, text, || {})
    }

    /// `after_compare` runs between comparing the file and replacing it, so that
    /// a test can try to write to it there.
    fn write_text_with(
        &self,
        p: &RelPath,
        original: &TextFile,
        text: &str,
        after_compare: impl FnOnce(),
    ) -> Result<TextFile> {
        let entered = self.enter()?;
        let place = self.place(p)?;
        unlocked(self.guards(&entered).at(&place.key, None), p.name())?;
        let name = || p.name().to_string();

        let text = if original.crlf {
            text.replace("\r\n", "\n")
        } else {
            text.to_string()
        };
        let lines = if original.crlf {
            text.replace('\n', "\r\n")
        } else {
            text.clone()
        };
        let bytes = match original.encoding {
            TextEncoding::Utf8 => lines.into_bytes(),
            TextEncoding::Utf8Bom => [BOM, lines.as_bytes()].concat(),
            TextEncoding::Cp949 => {
                let (bytes, _, lost) = EUC_KR.encode(&lines);
                if lost {
                    return Err(Error::NeedsUtf8 { name: name() });
                }
                bytes.into_owned()
            }
        };
        // What could not be opened again is not written.
        if decode(&bytes).is_none() {
            return Err(Error::NotText { name: name() });
        }
        let written = TextFile {
            text,
            encoding: original.encoding,
            crlf: original.crlf,
            digest: digest(&bytes),
        };

        let changed = || Error::ChangedOnDisk(place.path.clone());
        let compare = |read: Result<Vec<u8>>| match read {
            Ok(now) if digest(&now) == original.digest => Ok(()),
            Ok(_) => Err(changed()),
            Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => Err(changed()),
            Err(error) => Err(error),
        };
        if written.digest == original.digest {
            compare(read_bounded(&place.path))?;
            return Ok(written);
        }
        let replacement = stage(&place.path, &bytes)?;
        let held = open_unwritable(&place.path).map_err(|error| match error.kind() {
            ErrorKind::NotFound => changed(),
            _ => failed(&place.path, error),
        })?;
        compare(read_start(&held, &place.path))?;
        after_compare();
        // Replaced while the handle still keeps writers out. A program that
        // replaces the file itself in this instant is still overwritten.
        if (self.swap)(replacement.as_file(), &place.path).is_ok() {
            return Ok(written);
        }
        // Another program has it open, or this file system cannot replace an open
        // file.
        drop(held);
        // Compared before every try: the save may wait for another program.
        persist_unchanged(replacement, &place.path, Expected::File, || {
            compare(read_bounded(&place.path))
        })
        .map_err(|error| failed(&place.path, error))??;
        Ok(written)
    }

    /// What a removal of `paths` takes, after checking all of them, without
    /// what another of them holds.
    fn removable<'a>(
        &self,
        entered: &Entered,
        paths: &'a [RelPath],
        confirmed: bool,
    ) -> Result<Vec<Chosen<'a>>> {
        let guards = self.guards(entered);
        let mut chosen = Vec::with_capacity(paths.len());
        for at in paths {
            if *at == RelPath::root() {
                return Err(Error::RootFolder);
            }
            let place = self.place(at)?;
            let meta = place.existing()?;
            let name = || at.name().to_string();
            let guard = guards.at(&place.key, place.folder());
            unlocked(guard, at.name())?;
            if guard == Guard::Confirm && !confirmed {
                return Err(Error::Unconfirmed { name: name() });
            }
            if !meta.is_dir() && held_by_another(&place.path) {
                return Err(Error::InUse { name: name() });
            }
            let stamp = stamp(&place.path)?;
            chosen.push(Chosen {
                key: place.key,
                at,
                stamp,
            });
        }
        // What is inside another chosen folder goes with it. Sorted, it follows
        // that folder.
        chosen.sort_by(|a, b| a.key.cmp(&b.key));
        chosen.dedup_by(|inner, outer| inner.key.starts_with(&outer.key));
        Ok(chosen)
    }

    fn refused(&self) -> MutexGuard<'_, HashMap<Vec<String>, Stamp>> {
        // Each change is a single call, so a panic leaves the map whole.
        self.refused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens the server folder and checks that it is the one of `open`.
    fn enter(&self) -> Result<Entered<'_>> {
        let root = self.root.as_ref().map_err(|error| {
            // The same error again, which cannot be cloned.
            let again = error
                .raw_os_error()
                .map_or_else(|| error.kind().into(), std::io::Error::from_raw_os_error);
            failed(&self.dir, again)
        })?;
        Ok(Entered {
            root,
            _held: root.enter()?,
        })
    }

    fn guards(&self, entered: &Entered) -> Guards {
        Guards::read(
            &entered.root.path,
            self.running,
            &self.launch,
            self.started.as_deref(),
        )
    }

    /// Goes to a place, checking each folder on the way and holding it.
    fn place(&self, at: &RelPath) -> Result<Place> {
        go_to(self.enter()?, at)
    }

    /// Moves one entry to the Recycle Bin, if it is still what was `checked`.
    fn recycle(&self, at: &RelPath, checked: Identity) -> Result<Trashed> {
        let place = self.place(at)?;
        place.existing()?;
        let name = || at.name().to_string();
        // Compared as late as it can be. The shell takes only a path, so what is
        // put there in the moment before it opens the path itself goes instead.
        if identity(&place.path)? != checked {
            return Err(Error::Changed { name: name() });
        }
        let since = now();
        self.bin
            .recycle(&place.path)
            .map_err(|refused| match refused {
                Refused::NoBin => Error::NoRecycleBin { name: name() },
                Refused::InUse => Error::InUse { name: name() },
                Refused::Other(reason) => Error::Trash {
                    path: place.path.clone(),
                    reason,
                },
            })?;
        Ok(Trashed {
            at: RelPath(place.names.join("/")),
            was: place.path,
            since,
            until: now(),
            item: None,
        })
    }

    /// Finds which item of the bin each of `moved` became, with one look into
    /// the bin. What cannot be told stays unknown.
    fn identify(&self, moved: &mut [Trashed]) {
        if moved.is_empty() {
            return;
        }
        let Ok(listed) = self.bin.items() else {
            tracing::warn!("cannot list the Recycle Bin");
            return;
        };
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        for trashed in moved {
            trashed.item = moved_item(&listed, &known, &trashed.was, trashed.since, trashed.until);
        }
        known.extend(listed.into_iter().map(|item| item.id));
    }

    /// Takes entries out of the Recycle Bin, the last one moved first, and
    /// returns the paths of those that stay in it.
    fn bring_back(&self, items: Vec<Trashed>) -> Vec<String> {
        let mut left = Vec::new();
        for trashed in items.into_iter().rev() {
            if let Err(error) = self.restore(&trashed) {
                let kind = match &error {
                    Error::Io { source, .. } => source.kind().to_string(),
                    _ => "not of the disk".to_string(),
                };
                tracing::warn!(server = %self.id, %kind, "cannot bring back from the Recycle Bin");
                left.push(trashed.at.as_str().to_string());
            }
        }
        left
    }

    fn restore(&self, trashed: &Trashed) -> Result<()> {
        let stays = || Error::LeftInRecycleBin {
            names: vec![trashed.at.as_str().to_string()],
        };
        let item = trashed.item.as_ref().ok_or_else(stays)?;
        // The shell puts it back where it was, which has to be its place in this
        // folder. Checked before anything is made here.
        let mut here = self.enter()?.root.path.clone();
        here.extend(trashed.at.parts());
        if folder_key(&item.original_path()) != folder_key(&here) {
            return Err(stays());
        }
        // The folders it was in may be gone too.
        let mut folders: Vec<RelPath> =
            std::iter::successors(trashed.at.parent(), RelPath::parent).collect();
        folders.pop();
        for folder in folders.iter().rev() {
            let place = self.place(folder)?;
            if place.meta.is_none() {
                std::fs::create_dir(&place.path).map_err(|error| failed(&place.path, error))?;
            }
        }
        let place = self.place(&trashed.at)?;
        if place.meta.is_some() {
            return Err(Error::Exists {
                name: trashed.at.name().to_string(),
            });
        }
        // The shell, too, takes only paths: what appears here in the moment
        // before it moves the item may be written over.
        self.bin.restore(item).map_err(|reason| Error::Trash {
            path: place.path.clone(),
            reason,
        })
    }
}

/// Goes to a place below a server folder, checking each folder on the way and
/// holding it.
fn go_to(entered: Entered, at: &RelPath) -> Result<Place> {
    let mut path = entered.root.path.clone();
    let mut held = vec![entered._held];
    for part in at.parts() {
        held.push(hold(&path)?);
        path.push(part);
    }
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => Some(meta),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(failed(&path, error)),
    };
    // A short name such as `LIBRAR~1` must not pass for another place.
    let path = match (&meta, path.parent(), path.file_name()) {
        (None, Some(parent), Some(name)) => long_name(parent)?.join(name),
        _ => long_name(&path)?,
    };
    let parts = at.parts().count();
    let mut names: Vec<String> = path
        .components()
        .rev()
        .take(parts)
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    names.reverse();
    Ok(Place {
        path,
        key: names.iter().map(|name| name.to_lowercase()).collect(),
        names,
        meta,
        _held: held,
    })
}

/// A place in the folder of a server that was reached through no link, as all of
/// this module are. While it is kept, no folder on the way can be exchanged.
pub(crate) struct Reached(Place);

impl Reached {
    /// The place as Windows names it, for opening what was checked.
    pub(crate) fn path(&self) -> &Path {
        &self.0.path
    }

    pub(crate) fn is_file(&self) -> bool {
        self.0.meta.as_ref().is_some_and(Metadata::is_file)
    }

    pub(crate) fn is_dir(&self) -> bool {
        self.0.meta.as_ref().is_some_and(Metadata::is_dir)
    }
}

/// Goes to `at`, with `/` between the names, in the server folder `dir`, for other
/// parts of the app. [`Error::Link`] if it or a folder on the way there is a link.
/// It need not be there itself, but the folder it is in has to be.
pub(crate) fn reach(dir: &Path, at: &str) -> Result<Reached> {
    let at = RelPath::parse(at)?;
    let root = Root::find(dir).map_err(|error| failed(dir, error))?;
    let entered = Entered {
        root: &root,
        _held: root.enter()?,
    };
    let place = go_to(entered, &at)?;
    if place.meta.as_ref().is_some_and(is_link) {
        return Err(Error::Link {
            name: at.name().to_string(),
        });
    }
    Ok(Reached(place))
}

/// NTFS gives what is renamed to a name the creation time of what had that name
/// just before, as a replaced entry had. So the one of the entry at `to` is
/// noted again, if it is still the one that was moved there.
fn note_published(copied: &mut Copied, to: &Path) {
    if let Some(noted) = copied.get_mut(Path::new(""))
        && let Ok(now) = stamp(to)
        && (now.id.0, now.id.1, now.file) == (noted.id.0, noted.id.1, noted.file)
    {
        *noted = now;
    }
}

fn describe(
    guards: &Guards,
    path: &Path,
    key: &[String],
    name: String,
    meta: &Metadata,
) -> FileEntry {
    let kind = if is_link(meta) {
        EntryKind::Link
    } else if meta.is_dir() {
        EntryKind::Dir
    } else if starts_as_text(path, &name, meta.len()) {
        EntryKind::Text
    } else {
        EntryKind::Other
    };
    let is_file = matches!(kind, EntryKind::Text | EntryKind::Other);
    FileEntry {
        kind,
        size: is_file.then_some(meta.len()),
        modified: meta.modified().unwrap_or(UNIX_EPOCH),
        guard: guards.at(key, (kind == EntryKind::Dir).then_some(path)),
        name,
    }
}

/// Whether the place `key`, in lowercase names, is one that is not shown.
fn is_hidden(key: &[String]) -> bool {
    key == [RESTORE_DIR]
}

/// Whether what is at `path` is among the entries that were `shown`, as it was then.
fn is_shown(shown: &[FileEntry], guards: &Guards, path: &Path, key: &[String]) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let now = describe(guards, path, key, name_of(path), &meta);
    shown.contains(&now)
}

/// `name (2).ext`, or the next number that is not taken.
fn free_name(name: &str, is_folder: bool, taken: impl Fn(&str) -> bool) -> String {
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 && !is_folder => name.split_at(dot),
        _ => (name, ""),
    };
    let mut number = 2u32;
    loop {
        let candidate = format!("{stem} ({number}){extension}");
        if !taken(&candidate) {
            return candidate;
        }
        number += 1;
    }
}
