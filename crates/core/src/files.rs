//! The server folder, looked at and changed from the app.
//!
//! Nothing is reached through a link or another reparse point: every folder on
//! the way to a place is checked and then held open while the place is worked
//! on, so that none of them can be turned into a link meanwhile. What is
//! trashed or replaced goes to the Recycle Bin; only what the bin refuses can be
//! deleted for good, and only on request.

mod bin;
mod guard;
mod handles;
#[cfg(test)]
mod tests;
mod text;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::Metadata;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use encoding_rs::EUC_KR;

use self::bin::{RecycleBin, Recycled, Refused, WindowsBin};
use self::guard::{Guards, unlocked};
use self::handles::{
    Identity, Place, copy, erase, failed, held_by_another, hold, identity, is_link, long_name,
    move_new, name_of, read_bounded,
};
use self::text::{BOM, decode, digest, starts_as_text};
use crate::model::{LaunchSpec, Server};
use crate::paths::is_file_name;
use crate::store::{folder_key, stage};
use crate::{Error, Result};

pub use self::guard::{Guard, LockReason};
pub use self::text::{MAX_TEXT_BYTES, TextEncoding, TextFile, check_syntax};

/// The most entries one search looks at, so that a huge world does not hang it.
const MAX_SEARCHED: usize = 100_000;

/// Begins the name of the folder an import copies into first.
const STAGE_PREFIX: &str = ".mcsm-import-";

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
    items: Vec<Trashed>,
}

#[derive(Debug, Clone)]
struct Trashed {
    at: RelPath,
    recycled: Recycled,
}

/// Something `import` is to copy.
struct Incoming {
    source: PathBuf,
    /// The name it gets.
    name: String,
    /// Something of that name was there when the guards were checked.
    replaces: bool,
}

pub struct ServerFiles {
    dir: PathBuf,
    running: bool,
    /// The files the server is started with, as lowercase names.
    launch: Vec<Vec<String>>,
    bin: Box<dyn RecycleBin>,
    /// What the bin would not take, by place.
    refused: Mutex<HashMap<Vec<String>, Identity>>,
}

impl ServerFiles {
    /// `running` decides what is locked, so it is opened anew when that changes.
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
            running,
            launch,
            bin: Box::new(WindowsBin),
            refused: Mutex::default(),
        }
    }

    /// Folders first, then names ignoring case.
    pub fn list(&self, dir: &RelPath) -> Result<Vec<FileEntry>> {
        let place = self.place(dir)?;
        let _held = hold(&place.path)?;
        let guards = self.guards();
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
            found.push(describe(&guards, &entry.path(), &key, name, &meta));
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
        let mut found = Vec::new();
        let query = query.to_lowercase();
        if query.is_empty() || limit == 0 {
            return found;
        }
        let Ok(root) = self.place(&RelPath::root()) else {
            return found;
        };
        let guards = self.guards();
        let mut left = most;
        let mut folders = VecDeque::from([(root.path, RelPath::root(), root.key)]);
        while let Some((folder, at, key)) = folders.pop_front() {
            // A folder that cannot be read, or became a link, is passed over.
            let (Ok(_held), Ok(entries)) = (hold(&folder), std::fs::read_dir(&folder)) else {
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
                let mut key = key.clone();
                key.push(name.to_lowercase());
                if key.last().is_some_and(|name| name.contains(&query)) {
                    let described = describe(&guards, &entry.path(), &key, name, &meta);
                    found.push((at.clone(), described));
                    if found.len() == limit {
                        return found;
                    }
                }
                if !is_link(&meta) && meta.is_dir() {
                    folders.push_back((entry.path(), at, key));
                }
            }
        }
        found
    }

    /// Makes one folder. The folder it goes into must be there.
    pub fn create_dir(&self, at: &RelPath) -> Result<()> {
        let place = self.place(at)?;
        self.guards().not_the_apps(&place.key, at.name())?;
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
        let place = self.place(from)?;
        place.existing()?;
        let guards = self.guards();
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
    /// them are checked before the first is moved. When one cannot be moved,
    /// those moved before it are brought back and the error is returned. Any
    /// that cannot be brought back stay in the bin and are named by
    /// [`Error::LeftInRecycleBin`] instead.
    pub fn trash(&self, paths: &[RelPath], confirmed: bool) -> Result<Undo> {
        let chosen = self.removable(paths, confirmed)?;
        let mut moved = Vec::with_capacity(chosen.len());
        for (_, at) in chosen {
            match self.recycle(at) {
                Ok(item) => moved.push(item),
                Err(error) => {
                    if matches!(error, Error::NoRecycleBin { .. }) {
                        self.remember_refused(at);
                    }
                    self.bring_back(moved)?;
                    return Err(error);
                }
            }
        }
        Ok(Undo { items: moved })
    }

    /// Deletes for good what [`ServerFiles::trash`] answered
    /// [`Error::NoRecycleBin`] for. The screen must have said that it will be
    /// gone for good, and asked, before this is called.
    ///
    /// It takes only what the bin refused through this very `ServerFiles`,
    /// while the same file or folder is at that place; for anything else it is
    /// [`Error::BinWouldTake`] and nothing is touched. `trash` tries no more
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
        let chosen = self.removable(paths, confirmed)?;
        for (key, at) in &chosen {
            let now = identity(&self.place(at)?.path)?;
            if self.refused().get(key) != Some(&now) {
                return Err(Error::BinWouldTake {
                    name: at.name().to_string(),
                });
            }
        }
        // Nothing is deleted while something among them is in use.
        for (_, at) in &chosen {
            erase(&self.place(at)?.path, false)?;
        }
        before_delete();
        for (index, (key, at)) in chosen.iter().enumerate() {
            let done = self.place(at).and_then(|place| erase(&place.path, true));
            if let Err(error) = done {
                let left = chosen[index..].iter();
                return Err(Error::NotDeleted {
                    names: left.map(|(_, at)| at.as_str().to_string()).collect(),
                    source: Box::new(error),
                });
            }
            self.refused().remove(key);
        }
        Ok(())
    }

    /// Brings back what was trashed. When something is where one of them was,
    /// nothing is brought back.
    pub fn undo(&self, u: Undo) -> Result<()> {
        for item in &u.items {
            match self.place(&item.at) {
                Ok(place) if place.meta.is_some() => {
                    return Err(Error::Exists {
                        name: item.at.name().to_string(),
                    });
                }
                Ok(_) => {}
                // Its folder is gone too, and is made again.
                Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        self.bring_back(u.items)
    }

    /// Copies files and folders from anywhere into a folder of the server. Links
    /// inside a copied folder are left out. Everything is checked before the
    /// first write, and copied under other names before anything is replaced, so
    /// that a failed call leaves the folder as it was.
    ///
    /// `server.json` is never replaced. Replacing a world of a stopped server is
    /// asked about by the screen, going by [`FileEntry::guard`].
    pub fn import(
        &self,
        sources: &[PathBuf],
        into: &RelPath,
        on_conflict: OnConflict,
    ) -> Result<Imported> {
        let place = self.place(into)?;
        let _held = hold(&place.path)?;
        let guards = self.guards();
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

            let on_disk = std::fs::symlink_metadata(place.path.join(&name)).is_ok();
            let twin = !taken.insert(name.to_lowercase());
            if on_disk || twin {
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
                    }
                }
            }
            let mut key = place.key.clone();
            key.push(name.to_lowercase());
            let replaced = std::fs::symlink_metadata(place.path.join(&name)).ok();
            let folder = replaced
                .as_ref()
                .filter(|meta| !is_link(meta) && meta.is_dir())
                .map(|_| place.path.join(&name));
            let guard = guards.at(&key, folder.as_deref());
            // `server.json` is not written even where there is none.
            if replaced.is_some() || guard == Guard::Locked(LockReason::ManagerFile) {
                unlocked(guard, &name)?;
            }
            incoming.push(Incoming {
                source,
                name,
                replaces: replaced.is_some(),
            });
        }
        if !conflicts.is_empty() {
            return Ok(Imported::Conflicts(conflicts));
        }

        // Dropping the stage removes whatever is left in it.
        let staging = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .tempdir_in(&place.path)
            // Not `failed`: the handle held on the folder would look like use.
            .map_err(|source| Error::Io {
                path: place.path.clone(),
                source,
            })?;
        let mut skipped = Vec::new();
        for (index, item) in incoming.iter().enumerate() {
            copy(
                &item.source,
                &staging.path().join(index.to_string()),
                &mut skipped,
            )?;
        }

        let mut added = Vec::with_capacity(incoming.len());
        let mut placed = Vec::new();
        let mut replaced = Vec::new();
        for (index, item) in incoming.iter().enumerate() {
            let staged = staging.path().join(index.to_string());
            let to = place.path.join(&item.name);
            let step = (|| {
                let at = into.join(&item.name)?;
                // What has appeared since the check is not replaced: the rename
                // below refuses it.
                if item.replaces && std::fs::symlink_metadata(&to).is_ok() {
                    replaced.push(self.recycle(&at)?);
                }
                move_new(&staged, &to)?;
                Ok(at)
            })();
            match step {
                Ok(at) => {
                    added.push(at);
                    placed.push((staged, to));
                }
                Err(error) => {
                    // The new ones go back into the stage, the old ones out of
                    // the bin.
                    for (staged, to) in placed.into_iter().rev() {
                        if move_new(&to, &staged).is_err() {
                            let name = name_of(&to);
                            tracing::warn!(file = %name, "cannot take back an imported file");
                        }
                    }
                    self.bring_back(replaced)?;
                    return Err(error);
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
    /// kept. For a CP949 file that cannot hold the text this is
    /// [`Error::NeedsUtf8`]; with the encoding of `original` changed to
    /// [`TextEncoding::Utf8`] it is written as UTF-8.
    pub fn write_text(&self, p: &RelPath, original: &TextFile, text: &str) -> Result<TextFile> {
        self.write_text_with(p, original, text, || {})
    }

    /// `before_swap` runs between writing the temporary file and putting it in
    /// place, so that a test can write to the file there.
    fn write_text_with(
        &self,
        p: &RelPath,
        original: &TextFile,
        text: &str,
        before_swap: impl FnOnce(),
    ) -> Result<TextFile> {
        let place = self.place(p)?;
        unlocked(self.guards().at(&place.key, None), p.name())?;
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

        let unchanged = || match read_bounded(&place.path) {
            Ok(now) if digest(&now) == original.digest => Ok(()),
            Ok(_) => Err(Error::ChangedOnDisk(place.path.clone())),
            Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                Err(Error::ChangedOnDisk(place.path.clone()))
            }
            Err(error) => Err(error),
        };
        if written.digest == original.digest {
            unchanged()?;
            return Ok(written);
        }
        let replacement = stage(&place.path, &bytes)?;
        before_swap();
        // A program that writes in the instant between this check and the swap
        // is still overwritten. That window is microseconds.
        unchanged()?;
        replacement
            .persist(&place.path)
            .map_err(|error| failed(&place.path, error.error))?;
        Ok(written)
    }

    /// What a removal of `paths` takes, after checking all of them: each with
    /// its place in lowercase, and without what another of them holds.
    fn removable<'a>(
        &self,
        paths: &'a [RelPath],
        confirmed: bool,
    ) -> Result<Vec<(Vec<String>, &'a RelPath)>> {
        let guards = self.guards();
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
            chosen.push((place.key, at));
        }
        // What is inside another chosen folder goes with it. Sorted, it follows
        // that folder.
        chosen.sort_by(|a, b| a.0.cmp(&b.0));
        chosen.dedup_by(|inner, outer| inner.0.starts_with(&outer.0));
        Ok(chosen)
    }

    /// Notes that the bin would not take what is at `at`. If it cannot be told
    /// what that is, nothing is noted, and it cannot be deleted for good.
    fn remember_refused(&self, at: &RelPath) {
        if let Ok(place) = self.place(at)
            && let Ok(identity) = identity(&place.path)
        {
            self.refused().insert(place.key, identity);
        }
    }

    fn refused(&self) -> MutexGuard<'_, HashMap<Vec<String>, Identity>> {
        // Each change is a single call, so a panic leaves the map whole.
        self.refused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn guards(&self) -> Guards {
        Guards::read(&self.dir, self.running, &self.launch)
    }

    /// Goes to a place, checking each folder on the way and holding it.
    fn place(&self, at: &RelPath) -> Result<Place> {
        let mut path =
            std::fs::canonicalize(&self.dir).map_err(|error| failed(&self.dir, error))?;
        let mut held = Vec::new();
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
        let mut key: Vec<String> = path
            .components()
            .rev()
            .take(parts)
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        key.reverse();
        Ok(Place {
            path,
            key,
            meta,
            _held: held,
        })
    }

    /// Moves one entry to the Recycle Bin.
    fn recycle(&self, at: &RelPath) -> Result<Trashed> {
        let place = self.place(at)?;
        place.existing()?;
        let name = || at.name().to_string();
        let recycled = self
            .bin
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
            at: at.clone(),
            recycled,
        })
    }

    /// Takes entries out of the Recycle Bin, the last one moved first.
    fn bring_back(&self, items: Vec<Trashed>) -> Result<()> {
        let mut left = Vec::new();
        for item in items.into_iter().rev() {
            if self.restore(&item).is_err() {
                let name = item.at.name().to_string();
                tracing::warn!(file = %name, "cannot bring back from the Recycle Bin");
                left.push(name);
            }
        }
        if left.is_empty() {
            Ok(())
        } else {
            Err(Error::LeftInRecycleBin { names: left })
        }
    }

    fn restore(&self, item: &Trashed) -> Result<()> {
        // The folders it was in may be gone too.
        let mut folders: Vec<RelPath> =
            std::iter::successors(item.at.parent(), RelPath::parent).collect();
        folders.pop();
        for folder in folders.iter().rev() {
            let place = self.place(folder)?;
            if place.meta.is_none() {
                std::fs::create_dir(&place.path).map_err(|error| failed(&place.path, error))?;
            }
        }
        let place = self.place(&item.at)?;
        if place.meta.is_some() {
            return Err(Error::Exists {
                name: item.at.name().to_string(),
            });
        }
        self.bin
            .restore(&item.recycled)
            .map_err(|reason| Error::Trash {
                path: place.path.clone(),
                reason,
            })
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
