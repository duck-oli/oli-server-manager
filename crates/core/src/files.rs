//! The server folder, looked at and changed from the app.
//!
//! Nothing is reached through a link or another reparse point: every folder on
//! the way to a place is checked and then held open while the place is worked
//! on, so that none of them can be turned into a link meanwhile. What is
//! trashed or replaced goes to the Recycle Bin; only what the bin refuses can be
//! deleted for good, and only on request.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use encoding_rs::EUC_KR;
use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, GetFileInformationByHandle, GetLongPathNameW, MoveFileExW,
};

use crate::config::{self, Document, Format, ParseError};
use crate::http::handle;
use crate::model::{LaunchSpec, Server};
use crate::paths::is_file_name;
use crate::store::{folder_key, stage};
use crate::{Error, Result};

/// The largest file that is edited as text.
pub const MAX_TEXT_BYTES: u64 = 5 * 1024 * 1024;

const SERVER_FILE: &str = "server.json";
/// What a running server reads from, besides the files it was started with.
const NEEDED_FOLDERS: [&str; 3] = ["libraries", "versions", "cache"];
/// The most entries one search looks at, so that a huge world does not hang it.
const MAX_SEARCHED: usize = 100_000;
/// How much of a file `list` reads to tell whether it is text.
const HEAD: u64 = 8 * 1024;
/// Begins the name of the folder an import copies into first.
const STAGE_PREFIX: &str = ".mcsm-import-";
const BOM: &[u8] = b"\xEF\xBB\xBF";
/// Extensions of files that are never text.
const BINARY: [&str; 26] = [
    "7z", "bin", "class", "dat", "dat_old", "db", "dll", "exe", "gif", "gz", "ico", "jar", "jpeg",
    "jpg", "mca", "mcr", "mp3", "nbt", "ogg", "png", "rar", "sqlite", "tar", "ttf", "webp", "zip",
];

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
    ManagerFile,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Utf8Bom,
    /// The Korean encoding of Windows, which holds all Hangul syllables.
    Cp949,
}

/// A text file as it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFile {
    /// Without the byte order mark, and with `\n` alone if `crlf`.
    pub text: String,
    pub encoding: TextEncoding,
    /// Every line ends in `\r\n`. A file that mixes endings keeps them in `text`.
    pub crlf: bool,
    /// SHA-256 of the file's bytes.
    pub digest: [u8; 32],
}

/// Where trashed things go. Tests replace it.
trait RecycleBin: Send + Sync {
    fn recycle(&self, path: &Path) -> std::result::Result<Recycled, Refused>;
    fn restore(&self, item: &Recycled) -> std::result::Result<(), String>;
}

/// What it takes to find a trashed thing again.
#[derive(Debug, Clone)]
struct Recycled {
    was: PathBuf,
    /// Seconds since 1970 just before and just after it was moved.
    since: i64,
    until: i64,
}

#[derive(Debug, Clone)]
enum Refused {
    NoBin,
    InUse,
    Other(String),
}

struct WindowsBin;

impl RecycleBin for WindowsBin {
    fn recycle(&self, path: &Path) -> std::result::Result<Recycled, Refused> {
        let since = now();
        // The crate only ever recycles: what cannot go to the bin stays.
        trash::delete(path).map_err(|error| match error {
            trash::Error::Os { code, description } => refusal(code, description),
            other => Refused::Other(other.to_string()),
        })?;
        Ok(Recycled {
            was: path.to_path_buf(),
            since,
            until: now(),
        })
    }

    fn restore(&self, item: &Recycled) -> std::result::Result<(), String> {
        let wanted = folder_key(&item.was);
        // The shell may round the time it notes.
        let when = item.since - 2..=item.until + 2;
        let found = trash::os_limited::list()
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|found| when.contains(&found.time_deleted))
            .filter(|found| folder_key(&found.original_path()) == wanted)
            .max_by_key(|found| found.time_deleted)
            .ok_or("it is not in the Recycle Bin any more")?;
        trash::os_limited::restore_all([found]).map_err(|error| error.to_string())
    }
}

/// Why the shell did not recycle something.
fn refusal(code: i32, description: String) -> Refused {
    match code as u32 {
        // COPYENGINE_E_RECYCLE_*: no bin on the drive, too large, too deep, bin
        // not found. Not the unknown error: this answer allows deleting for good.
        0x8027_0036..=0x8027_0038 | 0x8027_003A => Refused::NoBin,
        // COPYENGINE_E_SHARING_VIOLATION_SRC, ERROR_SHARING_VIOLATION.
        0x8027_0027 | 0x8007_0020 => Refused::InUse,
        _ => Refused::Other(description),
    }
}

/// Which file or folder is at a path, and as it is: its volume, its number
/// there, when it was last written, and its size.
type Identity = (u32, u64, u64, u64);

/// What is guarded, as the settings and the folder are when asked.
struct Guards {
    running: bool,
    /// Places below the server folder, as lowercase names.
    worlds: Vec<Vec<String>>,
    launch: Vec<Vec<String>>,
}

impl Guards {
    /// Refuses to make something under a name that is the app's own.
    fn not_the_apps(&self, key: &[String], name: &str) -> Result<()> {
        match self.at(key, None) {
            guard @ Guard::Locked(LockReason::ManagerFile) => unlocked(guard, name),
            _ => Ok(()),
        }
    }

    /// The guard of the place `key`. `folder` is where it is, if it is a folder,
    /// whose contents then count too.
    fn at(&self, key: &[String], folder: Option<&Path>) -> Guard {
        if key == [SERVER_FILE] {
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
            return if self.running {
                Guard::Locked(LockReason::WorldInUse)
            } else {
                Guard::Confirm
            };
        }
        let needed = key
            .first()
            .is_some_and(|first| NEEDED_FOLDERS.contains(&first.as_str()))
            || self.launch.iter().any(|file| file.starts_with(key));
        if self.running && needed {
            Guard::Locked(LockReason::NeededToStart)
        } else {
            Guard::Free
        }
    }
}

/// A place in the folder, checked on the way there.
struct Place {
    /// With the long names Windows has for what is there.
    path: PathBuf,
    /// The names below the server folder, in lowercase.
    key: Vec<String>,
    /// Of the place itself, a link not followed. `None` when nothing is there.
    meta: Option<Metadata>,
    /// The folders on the way.
    _held: Vec<File>,
}

impl Place {
    fn existing(&self) -> Result<&Metadata> {
        self.meta
            .as_ref()
            .ok_or_else(|| failed(&self.path, ErrorKind::NotFound.into()))
    }

    /// The path, if it is a folder and no link.
    fn folder(&self) -> Option<&Path> {
        let is_folder = self
            .meta
            .as_ref()
            .is_some_and(|meta| !is_link(meta) && meta.is_dir());
        is_folder.then_some(self.path.as_path())
    }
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
        let name = config::world(&self.dir).unwrap_or_else(|| "world".to_string());
        let mut named = vec![name.split('/').map(str::to_lowercase).collect::<Vec<_>>()];
        // A folder that is a world counts whatever the settings say by now: a
        // running server may have been started with another name.
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                if entry.path().join("level.dat").is_file() {
                    named.push(vec![entry.file_name().to_string_lossy().to_lowercase()]);
                }
            }
        }
        let worlds = named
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
            .collect();
        Guards {
            running: self.running,
            worlds,
            launch: self.launch.clone(),
        }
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

/// The problem in a settings file's text, for yml, toml, json and properties.
pub fn check_syntax(name: &str, text: &str) -> Option<ParseError> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let (_, extension) = name.rsplit_once('.')?;
    let format = match extension.to_ascii_lowercase().as_str() {
        "yml" | "yaml" => Format::Yaml,
        "toml" => Format::Toml,
        "properties" => Format::Properties,
        "json" => {
            let error = serde_json::from_str::<serde::de::IgnoredAny>(text).err()?;
            return Some(ParseError {
                line: error.line().max(1),
                message: error.to_string(),
            });
        }
        _ => return None,
    };
    Document::parse(format, text).err()
}

fn unlocked(guard: Guard, name: &str) -> Result<()> {
    match guard {
        Guard::Locked(reason) => Err(Error::Locked {
            name: name.to_string(),
            reason,
        }),
        Guard::Free | Guard::Confirm => Ok(()),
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

/// Whether a file looks like text, going by its name and its first piece.
fn starts_as_text(path: &Path, name: &str, size: u64) -> bool {
    let binary = name
        .rsplit_once('.')
        .is_some_and(|(_, extension)| BINARY.contains(&extension.to_ascii_lowercase().as_str()));
    if binary || size > MAX_TEXT_BYTES {
        return false;
    }
    let mut head = Vec::new();
    let read = open_plain(path).and_then(|file| file.take(HEAD).read_to_end(&mut head));
    if read.is_err() || head.contains(&0) {
        return false;
    }
    let whole = head.len() as u64 >= size;
    // A character may be cut off at the end of the piece.
    let utf8 = head.strip_prefix(BOM).unwrap_or(&head);
    match std::str::from_utf8(utf8) {
        Ok(_) => true,
        Err(error) if !whole && error.error_len().is_none() => true,
        Err(_) => {
            let mut decoder = EUC_KR.new_decoder_without_bom_handling();
            let mut text = String::with_capacity(head.len() * 3);
            let (result, _) = decoder.decode_to_string_without_replacement(&head, &mut text, whole);
            result == encoding_rs::DecoderResult::InputEmpty
        }
    }
}

/// The text of a whole file, or `None` if it is not one that can be edited.
fn decode(bytes: &[u8]) -> Option<(String, TextEncoding)> {
    if bytes.len() as u64 > MAX_TEXT_BYTES || bytes.contains(&0) {
        return None;
    }
    if let Some(rest) = bytes.strip_prefix(BOM) {
        let text = std::str::from_utf8(rest).ok()?;
        return Some((text.to_string(), TextEncoding::Utf8Bom));
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some((text.to_string(), TextEncoding::Utf8));
    }
    let text = EUC_KR.decode_without_bom_handling_and_without_replacement(bytes)?;
    // A file that would be written back differently is left alone.
    let (back, _, lost) = EUC_KR.encode(&text);
    (!lost && back == bytes).then(|| (text.into_owned(), TextEncoding::Cp949))
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// The bytes of a file, no more than one past the limit of a text file.
fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let file = open_plain(path).map_err(|error| failed(path, error))?;
    let meta = file.metadata().map_err(|error| failed(path, error))?;
    if is_link(&meta) {
        return Err(Error::Link {
            name: name_of(path),
        });
    }
    let mut bytes = Vec::new();
    file.take(MAX_TEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| failed(path, error))?;
    Ok(bytes)
}

/// Opens a file for reading, a link itself rather than what it points at.
fn open_plain(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        // Backup semantics also open a junction, to tell that it is a link.
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Checks that `folder` is a folder and no link. While the handle is open it
/// cannot be renamed or removed, so it stays one.
fn hold(folder: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(folder)
        .map_err(|error| failed(folder, error))?;
    let meta = file.metadata().map_err(|error| failed(folder, error))?;
    if is_link(&meta) {
        return Err(Error::Link {
            name: name_of(folder),
        });
    }
    if !meta.is_dir() {
        return Err(failed(folder, ErrorKind::NotADirectory.into()));
    }
    Ok(file)
}

fn is_link(meta: &Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Whether another handle keeps `path` from being renamed or deleted.
fn held_by_another(path: &Path) -> bool {
    let opened = OpenOptions::new()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    opened.is_err_and(|error| is_sharing_violation(&error))
}

/// `ERROR_SHARING_VIOLATION` or `ERROR_LOCK_VIOLATION`.
fn is_sharing_violation(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

fn failed(path: &Path, source: std::io::Error) -> Error {
    // Replacing a file that is open is refused as "access denied".
    let busy = is_sharing_violation(&source)
        || (source.kind() == ErrorKind::PermissionDenied && held_by_another(path));
    if busy {
        Error::InUse {
            name: name_of(path),
        }
    } else {
        Error::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// `path` with the long name of each part that was given as a short one.
fn long_name(path: &Path) -> Result<PathBuf> {
    let short = wide(path);
    let mut long = vec![0u16; 32_768];
    // SAFETY: `short` ends in a zero, and `long` has the length that is given.
    let length =
        unsafe { GetLongPathNameW(short.as_ptr(), long.as_mut_ptr(), long.len() as u32) } as usize;
    if length == 0 || length >= long.len() {
        return Err(failed(path, std::io::Error::last_os_error()));
    }
    Ok(OsString::from_wide(&long[..length]).into())
}

/// Renames, never over something that is there. Both are full `\\?\` paths.
fn move_new(from: &Path, to: &Path) -> Result<()> {
    let (old, new) = (wide(from), wide(to));
    // SAFETY: both end in a zero and outlive the call.
    if unsafe { MoveFileExW(old.as_ptr(), new.as_ptr(), 0) } != 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == ErrorKind::AlreadyExists {
        Err(Error::Exists { name: name_of(to) })
    } else {
        Err(failed(from, error))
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

/// Copies a file or a folder to where nothing is. Links inside a folder are left
/// out and named in `skipped`.
fn copy(source: &Path, to: &Path, skipped: &mut Vec<String>) -> Result<()> {
    let mut left = vec![(source.to_path_buf(), to.to_path_buf(), name_of(source))];
    while let Some((from, to, shown)) = left.pop() {
        let meta = std::fs::symlink_metadata(&from).map_err(|error| failed(&from, error))?;
        if is_link(&meta) {
            skipped.push(shown);
        } else if meta.is_dir() {
            std::fs::create_dir(&to).map_err(|error| failed(&to, error))?;
            for entry in std::fs::read_dir(&from).map_err(|error| failed(&from, error))? {
                let name = entry.map_err(|error| failed(&from, error))?.file_name();
                let shown = format!("{shown}/{}", name.to_string_lossy());
                left.push((from.join(&name), to.join(&name), shown));
            }
        } else {
            std::fs::copy(&from, &to).map_err(|error| failed(&from, error))?;
        }
    }
    Ok(())
}

fn identity(path: &Path) -> Result<Identity> {
    let file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| failed(path, error))?;
    // SAFETY: a structure of numbers, for which zeroes are values.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle stays open for the call, which fills `info`.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(failed(path, std::io::Error::last_os_error()));
    }
    let long = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
    Ok((
        info.dwVolumeSerialNumber,
        long(info.nFileIndexHigh, info.nFileIndexLow),
        long(
            info.ftLastWriteTime.dwHighDateTime,
            info.ftLastWriteTime.dwLowDateTime,
        ),
        long(info.nFileSizeHigh, info.nFileSizeLow),
    ))
}

/// Deletes a file, a link, or a folder with all in it, each through the handle
/// it was checked on, so that a link is removed and never followed. Without
/// `really`, only finds out whether all of it can be opened for that.
fn erase(path: &Path, really: bool) -> Result<()> {
    // The folders being emptied, each held so that it stays the folder it is,
    // with the names still in it.
    let mut open: Vec<(File, PathBuf, Vec<OsString>)> = Vec::new();
    let mut next = Some(path.to_path_buf());
    loop {
        if let Some(path) = next.take() {
            let file = open_to_delete(&path)?;
            let meta = file.metadata().map_err(|error| failed(&path, error))?;
            if !is_link(&meta) && meta.is_dir() {
                let names = std::fs::read_dir(&path)
                    .and_then(|entries| {
                        entries
                            .map(|entry| Ok(entry?.file_name()))
                            .collect::<std::io::Result<Vec<_>>>()
                    })
                    .map_err(|error| failed(&path, error))?;
                open.push((file, path, names));
            } else if really {
                remove(file, &path)?;
            }
        }
        let Some((_, folder, names)) = open.last_mut() else {
            return Ok(());
        };
        if let Some(name) = names.pop() {
            next = Some(folder.join(name));
        } else {
            let emptied = open.pop();
            if really && let Some((file, path, _)) = emptied {
                remove(file, &path)?;
            }
        }
    }
}

/// Opens what is at `path`, a link itself, so that nobody else can write to a
/// file, or rename or delete either, until it is closed.
fn open_to_delete(path: &Path) -> Result<File> {
    let meta = std::fs::symlink_metadata(path).map_err(|error| failed(path, error))?;
    // Others may make things in a folder; that only keeps it from being removed.
    let share = if meta.is_dir() {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    } else {
        FILE_SHARE_READ
    };
    OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE | FILE_WRITE_ATTRIBUTES)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| failed(path, error))
}

/// Deletes what `open_to_delete` opened, also when it is read-only.
fn remove(file: File, path: &Path) -> Result<()> {
    // Not `failed`: the handle held here would look like another's use.
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let attributes = file.metadata().map_err(io)?.file_attributes();
    if attributes & FILE_ATTRIBUTE_READONLY != 0 {
        handle::clear_readonly(&file, attributes).map_err(io)?;
    }
    handle::delete(&file).map_err(io)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tempfile::TempDir;

    use super::*;
    use crate::Error;
    use crate::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};

    /// A Recycle Bin that keeps things in a folder of the test.
    #[derive(Clone)]
    struct Fake(Arc<Mutex<Held>>);

    struct Held {
        folder: PathBuf,
        /// Where each thing was and where it is kept.
        items: Vec<(PathBuf, PathBuf)>,
        count: usize,
        /// Names that are refused, and how.
        refuses: Vec<(String, Refused)>,
        restores: bool,
        asked: usize,
        /// Written the next time something is recycled, as another program
        /// might meanwhile.
        meanwhile: Option<PathBuf>,
    }

    impl Fake {
        fn held(&self) -> std::sync::MutexGuard<'_, Held> {
            self.0.lock().unwrap()
        }

        fn refuse(&self, name: &str, how: Refused) {
            self.held().refuses.push((name.into(), how));
        }

        /// The names of what is in the bin.
        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = self
                .held()
                .items
                .iter()
                .map(|(was, _)| was.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl RecycleBin for Fake {
        fn recycle(&self, path: &Path) -> std::result::Result<Recycled, Refused> {
            let mut held = self.held();
            held.asked += 1;
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if let Some((_, how)) = held.refuses.iter().find(|(refused, _)| *refused == name) {
                return Err(how.clone());
            }
            if let Some(appears) = held.meanwhile.take() {
                std::fs::write(appears, "theirs").unwrap();
            }
            held.count += 1;
            let kept = held.folder.join(held.count.to_string());
            std::fs::rename(path, &kept).map_err(|error| Refused::Other(error.to_string()))?;
            held.items.push((path.to_path_buf(), kept));
            Ok(Recycled {
                was: path.to_path_buf(),
                since: 0,
                until: 0,
            })
        }

        fn restore(&self, item: &Recycled) -> std::result::Result<(), String> {
            let mut held = self.held();
            if !held.restores {
                return Err("locked".into());
            }
            let at = held
                .items
                .iter()
                .rposition(|(was, _)| *was == item.was)
                .ok_or("not in the bin")?;
            let (was, kept) = held.items.remove(at);
            std::fs::rename(kept, was).map_err(|error| error.to_string())
        }
    }

    struct Sandbox {
        tmp: TempDir,
        dir: PathBuf,
        bin: Fake,
    }

    impl Sandbox {
        fn new() -> Sandbox {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("server");
            let folder = tmp.path().join("bin");
            std::fs::create_dir(&dir).unwrap();
            std::fs::create_dir(&folder).unwrap();
            let bin = Fake(Arc::new(Mutex::new(Held {
                folder,
                items: Vec::new(),
                count: 0,
                refuses: Vec::new(),
                restores: true,
                asked: 0,
                meanwhile: None,
            })));
            Sandbox { tmp, dir, bin }
        }

        fn files(&self, running: bool) -> ServerFiles {
            let config = ServerConfig {
                schema: 1,
                id: "a".into(),
                name: "a".into(),
                kind: ServerKind::Vanilla,
                loader: None,
                game: "26.4.1".into(),
                build: "26.4.1".into(),
                java: JavaChoice::Auto,
                java_major: 25,
                memory_mb: 2048,
                jvm_args: String::new(),
                launch: LaunchSpec::Jar {
                    file: "server.jar".into(),
                },
                color: 0,
            };
            let server = Server {
                dir: self.dir.clone(),
                config,
            };
            let mut files = ServerFiles::open(&server, running);
            files.bin = Box::new(self.bin.clone());
            files
        }

        fn put(&self, name: &str, text: &str) -> PathBuf {
            let path = self.tmp.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }

        fn read(&self, name: &str) -> Option<String> {
            std::fs::read_to_string(self.tmp.path().join(name)).ok()
        }

        /// The names in a folder of the test, sorted.
        fn names(&self, folder: &str) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.tmp.path().join(folder))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn junction(&self, link: &str, target: &str) {
            let plain = |name: &str| self.tmp.path().join(name).components().collect::<PathBuf>();
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([plain(link), plain(target)])
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        }
    }

    fn rel(path: &str) -> RelPath {
        RelPath::parse(path).unwrap()
    }

    fn is_link<T: std::fmt::Debug>(result: Result<T>) {
        assert!(matches!(result, Err(Error::Link { .. })), "{result:?}");
    }

    #[test]
    fn links_are_not_followed() {
        let sandbox = Sandbox::new();
        sandbox.put("outside/a.txt", "outside");
        sandbox.put("outside/deep/b.txt", "outside");
        sandbox.put("from/a.txt", "imported");
        sandbox.put("from/link", "a file of the link's name");
        sandbox.junction("server/link", "outside");
        let files = sandbox.files(false);

        let listed = files.list(&RelPath::root()).unwrap();
        assert_eq!((listed[0].kind, listed[0].size), (EntryKind::Link, None));
        is_link(files.list(&rel("link")));
        is_link(files.list(&rel("link/deep")));
        is_link(files.read_text(&rel("link/a.txt")));
        is_link(files.read_text(&rel("link")));
        is_link(files.create_dir(&rel("link/new")));
        is_link(files.rename(&rel("link/a.txt"), "c.txt"));
        is_link(files.trash(&[rel("link/a.txt")], true));
        let source = sandbox.tmp.path().join("from/a.txt");
        for on_conflict in [OnConflict::Ask, OnConflict::Replace, OnConflict::KeepBoth] {
            let sources = std::slice::from_ref(&source);
            is_link(files.import(sources, &rel("link"), on_conflict));
        }
        assert!(files.search("b.txt", 10).is_empty());

        // A folder that became a link after it was read is not written through.
        sandbox.put("server/sub/a.txt", "outside");
        let read = files.read_text(&rel("sub/a.txt")).unwrap();
        std::fs::remove_dir_all(sandbox.dir.join("sub")).unwrap();
        sandbox.junction("server/sub", "outside");
        is_link(files.write_text(&rel("sub/a.txt"), &read, "changed"));

        // Replacing a link replaces the link.
        let source = sandbox.tmp.path().join("from/link");
        files
            .import(&[source], &RelPath::root(), OnConflict::Replace)
            .unwrap();
        assert_eq!(
            sandbox.read("server/link").as_deref(),
            Some("a file of the link's name")
        );

        files.trash(&[rel("sub")], false).unwrap();
        assert!(std::fs::symlink_metadata(sandbox.dir.join("sub")).is_err());
        assert_eq!(sandbox.bin.names(), ["link", "sub"]);
        assert_eq!(sandbox.names("outside"), ["a.txt", "deep"]);
        assert_eq!(sandbox.read("outside/a.txt").as_deref(), Some("outside"));
        assert_eq!(sandbox.names("outside/deep"), ["b.txt"]);
    }

    #[test]
    fn the_folders_on_the_way_are_held() {
        let sandbox = Sandbox::new();
        sandbox.put("server/a/b/c.txt", "x");
        let files = sandbox.files(false);
        let place = files.place(&rel("a/b/c.txt")).unwrap();
        // None of them can be swapped for a link.
        for folder in ["server", "server/a", "server/a/b"] {
            let moved = sandbox.tmp.path().join("moved");
            let renamed = std::fs::rename(sandbox.tmp.path().join(folder), moved);
            assert!(renamed.is_err(), "{folder}");
        }
        drop(place);
        std::fs::rename(sandbox.dir.join("a"), sandbox.dir.join("z")).unwrap();
    }

    #[test]
    fn no_recycle_bin() {
        let sandbox = Sandbox::new();
        sandbox.put("server/a.txt", "old");
        sandbox.put("from/a.txt", "new");
        sandbox.bin.refuse("a.txt", Refused::NoBin);
        let files = sandbox.files(false);

        let trashed = files.trash(&[rel("a.txt")], true);
        assert!(
            matches!(&trashed, Err(Error::NoRecycleBin { name }) if name == "a.txt"),
            "{trashed:?}"
        );
        let source = sandbox.tmp.path().join("from/a.txt");
        let replaced = files.import(&[source], &RelPath::root(), OnConflict::Replace);
        assert!(
            matches!(replaced, Err(Error::NoRecycleBin { .. })),
            "{replaced:?}"
        );
        assert_eq!(sandbox.read("server/a.txt").as_deref(), Some("old"));
        assert_eq!(sandbox.names("server"), ["a.txt"]);
    }

    #[test]
    fn the_shell_says_why_it_cannot_recycle() {
        let why = |code: u32| refusal(code as i32, "why".into());
        for code in [0x8027_0036, 0x8027_0037, 0x8027_0038, 0x8027_003A] {
            assert!(matches!(why(code), Refused::NoBin), "{code:#x}");
        }
        for code in [0x8027_0027, 0x8007_0020] {
            assert!(matches!(why(code), Refused::InUse), "{code:#x}");
        }
        // Only a stated reason lets anything be deleted for good.
        for code in [0x8027_0035, 0x8007_0005] {
            assert!(
                matches!(why(code), Refused::Other(text) if text == "why"),
                "{code:#x}"
            );
        }
    }

    #[test]
    fn several_are_all_checked_and_all_or_none_are_trashed() {
        let sandbox = Sandbox::new();
        for name in ["a", "b", "c", "world/level.dat"] {
            sandbox.put(&format!("server/{name}"), name);
        }
        let files = sandbox.files(false);
        for bad in ["missing", "world", "server.json"] {
            assert!(files.trash(&[rel("a"), rel(bad)], false).is_err(), "{bad}");
        }
        assert_eq!(sandbox.bin.held().asked, 0);

        sandbox.bin.refuse("c", Refused::InUse);
        let trashed = files.trash(&[rel("a"), rel("b"), rel("c")], false);
        assert!(
            matches!(&trashed, Err(Error::InUse { name }) if name == "c"),
            "{trashed:?}"
        );
        assert_eq!(sandbox.names("server"), ["a", "b", "c", "world"]);
        assert!(sandbox.bin.names().is_empty());

        // What cannot be brought back is named.
        sandbox.bin.held().restores = false;
        let trashed = files.trash(&[rel("a"), rel("b"), rel("c")], false);
        assert!(
            matches!(&trashed, Err(Error::LeftInRecycleBin { names }) if *names == ["b", "a"]),
            "{trashed:?}"
        );
        assert_eq!(sandbox.bin.names(), ["a", "b"]);
    }

    #[test]
    fn a_confirmed_world_is_trashed_and_comes_back() {
        let sandbox = Sandbox::new();
        sandbox.put("server/world/level.dat", "level");
        sandbox.put("server/maps/deep/a.txt", "a");
        let files = sandbox.files(false);
        let undo = files
            .trash(&[rel("World"), rel("maps/deep/a.txt")], true)
            .unwrap();
        assert_eq!(sandbox.names("server"), ["maps"]);
        // The folder it was in is made again.
        std::fs::remove_dir_all(sandbox.dir.join("maps")).unwrap();
        files.undo(undo).unwrap();
        assert_eq!(
            sandbox.read("server/world/level.dat").as_deref(),
            Some("level")
        );
        assert_eq!(sandbox.read("server/maps/deep/a.txt").as_deref(), Some("a"));
        assert!(sandbox.bin.names().is_empty());
    }

    #[test]
    fn replaced_things_go_to_the_recycle_bin() {
        let sandbox = Sandbox::new();
        sandbox.put("server/mods/a.jar", "old a");
        sandbox.put("server/mods/pack/keep.txt", "old");
        sandbox.put("from/A.jar", "new a");
        sandbox.put("from/pack/new.txt", "new");
        let files = sandbox.files(false);
        let from = |name: &str| sandbox.tmp.path().join("from").join(name);
        let done = files
            .import(
                &[from("A.jar"), from("pack")],
                &rel("mods"),
                OnConflict::Replace,
            )
            .unwrap();
        assert_eq!(
            done,
            Imported::Done {
                added: vec![rel("mods/A.jar"), rel("mods/pack")],
                skipped: Vec::new(),
            }
        );
        assert_eq!(sandbox.names("server/mods"), ["A.jar", "pack"]);
        assert_eq!(sandbox.names("server/mods/pack"), ["new.txt"]);
        assert_eq!(sandbox.read("server/mods/A.jar").as_deref(), Some("new a"));
        assert_eq!(sandbox.bin.names(), ["a.jar", "pack"]);

        // A file put over itself is still there.
        let own = sandbox.dir.join("mods/A.jar");
        files
            .import(&[own], &rel("mods"), OnConflict::Replace)
            .unwrap();
        assert_eq!(sandbox.read("server/mods/A.jar").as_deref(), Some("new a"));
    }

    #[test]
    fn a_failed_replacement_puts_everything_back() {
        let sandbox = Sandbox::new();
        sandbox.put("server/a", "old a");
        sandbox.put("server/c", "old c");
        for name in ["a", "b", "c"] {
            sandbox.put(&format!("from/{name}"), "new");
        }
        sandbox.bin.refuse("c", Refused::InUse);
        let sources = ["a", "b", "c"].map(|name| sandbox.tmp.path().join("from").join(name));
        let result = sandbox
            .files(false)
            .import(&sources, &RelPath::root(), OnConflict::Replace);
        assert!(matches!(result, Err(Error::InUse { .. })), "{result:?}");
        assert_eq!(sandbox.names("server"), ["a", "c"]);
        assert_eq!(sandbox.read("server/a").as_deref(), Some("old a"));
        assert_eq!(sandbox.read("server/c").as_deref(), Some("old c"));
        assert!(sandbox.bin.names().is_empty());
    }

    #[test]
    fn only_what_was_checked_is_replaced() {
        let sandbox = Sandbox::new();
        sandbox.put("server/a", "old");
        sandbox.put("from/a", "new");
        sandbox.put("from/b", "new");
        sandbox.bin.held().meanwhile = Some(sandbox.dir.join("b"));
        let sources = ["a", "b"].map(|name| sandbox.tmp.path().join("from").join(name));
        let result = sandbox
            .files(false)
            .import(&sources, &RelPath::root(), OnConflict::Replace);
        assert!(
            matches!(&result, Err(Error::Exists { name }) if name == "b"),
            "{result:?}"
        );
        assert_eq!(sandbox.read("server/a").as_deref(), Some("old"));
        assert_eq!(sandbox.read("server/b").as_deref(), Some("theirs"));
        assert_eq!(sandbox.names("server"), ["a", "b"]);
    }

    #[test]
    fn import_respects_the_guards() {
        let sandbox = Sandbox::new();
        sandbox.put("server/world/level.dat", "old");
        sandbox.put("server/server.jar", "old");
        sandbox.put("from/level.dat", "new");
        sandbox.put("from/server.jar", "new");
        sandbox.put("from/world/level.dat", "new");
        let from = |name: &str| sandbox.tmp.path().join("from").join(name);
        let running = sandbox.files(true);
        for (source, into) in [("level.dat", "world"), ("server.jar", ""), ("world", "")] {
            let result = running.import(&[from(source)], &rel(into), OnConflict::Replace);
            assert!(
                matches!(result, Err(Error::Locked { .. })),
                "{source}: {result:?}"
            );
        }
        assert_eq!(sandbox.bin.held().asked, 0);
        // Keeping both replaces nothing.
        running
            .import(&[from("level.dat")], &rel("world"), OnConflict::KeepBoth)
            .unwrap();
        // Nothing to confirm with: the screen asks before it replaces.
        sandbox
            .files(false)
            .import(&[from("world")], &RelPath::root(), OnConflict::Replace)
            .unwrap();
        assert_eq!(
            sandbox.read("server/world/level.dat").as_deref(),
            Some("new")
        );
    }

    /// Has the bin refuse `path`, as a drive without one would.
    fn refused(sandbox: &Sandbox, files: &ServerFiles, path: &str) {
        let name = rel(path).name().to_string();
        sandbox.bin.refuse(&name, Refused::NoBin);
        let trashed = files.trash(&[rel(path)], true);
        assert!(
            matches!(trashed, Err(Error::NoRecycleBin { .. })),
            "{path}: {trashed:?}"
        );
    }

    fn not_refused(result: Result<()>, expected: &str) {
        assert!(
            matches!(&result, Err(Error::BinWouldTake { name }) if name == expected),
            "{result:?}"
        );
    }

    /// Lets others read the file, but neither write, rename nor delete it.
    fn lock(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .unwrap()
    }

    #[test]
    fn only_what_the_bin_refused_is_deleted_for_good() {
        let sandbox = Sandbox::new();
        sandbox.put("server/a", "a");
        sandbox.put("server/b", "b");
        let files = sandbox.files(false);
        not_refused(files.delete_for_good(&[rel("a")], true), "a");

        // Other failures of the bin do not count.
        sandbox.bin.refuse("a", Refused::Other("no".into()));
        assert!(files.trash(&[rel("a")], true).is_err());
        not_refused(files.delete_for_good(&[rel("a")], true), "a");
        sandbox.bin.held().refuses.clear();

        // Nor does a replacing import.
        sandbox.put("from/b", "new");
        sandbox.bin.refuse("b", Refused::NoBin);
        let source = sandbox.tmp.path().join("from/b");
        assert!(
            files
                .import(&[source], &RelPath::root(), OnConflict::Replace)
                .is_err()
        );
        not_refused(files.delete_for_good(&[rel("b")], true), "b");
        sandbox.bin.held().refuses.clear();

        refused(&sandbox, &files, "a");
        // All or nothing: `b` was not refused.
        not_refused(files.delete_for_good(&[rel("a"), rel("b")], true), "b");
        assert_eq!(sandbox.names("server"), ["a", "b"]);
        refused(&sandbox, &files, "b");
        files.delete_for_good(&[rel("A"), rel("b")], true).unwrap();
        assert!(sandbox.names("server").is_empty());
        assert!(sandbox.bin.names().is_empty());

        // What has changed at a refused place is not what was refused.
        sandbox.put("server/c", "c");
        refused(&sandbox, &files, "c");
        std::fs::remove_file(sandbox.dir.join("c")).unwrap();
        sandbox.put("server/c", "a new world");
        not_refused(files.delete_for_good(&[rel("c")], true), "c");
        std::fs::remove_file(sandbox.dir.join("c")).unwrap();

        // Another file under an old name is not the one that was refused.
        sandbox.put("server/a", "another");
        not_refused(files.delete_for_good(&[rel("a")], true), "a");
        assert_eq!(sandbox.read("server/a").as_deref(), Some("another"));
    }

    #[test]
    fn deleting_for_good_removes_links_and_leaves_their_targets() {
        let sandbox = Sandbox::new();
        sandbox.put("outside/keep.txt", "outside");
        sandbox.put("server/folder/sub/a.txt", "a");
        sandbox.junction("server/folder/sub/inside", "outside");
        sandbox.junction("server/link", "outside");
        for path in ["server/folder/sub/a.txt", "server/folder/sub"] {
            let path = sandbox.tmp.path().join(path);
            let mut read_only = path.metadata().unwrap().permissions();
            read_only.set_readonly(true);
            std::fs::set_permissions(path, read_only).unwrap();
        }
        // Read-only with no other mark is the hardest to take off.
        let bare = sandbox.put("server/folder/bare", "x");
        let marked = std::process::Command::new("attrib")
            .args(["-A", "+R"])
            .arg(&bare)
            .output()
            .unwrap();
        assert!(marked.status.success(), "{marked:?}");
        let files = sandbox.files(false);
        refused(&sandbox, &files, "folder");
        refused(&sandbox, &files, "link");
        files
            .delete_for_good(&[rel("folder"), rel("link")], false)
            .unwrap();
        assert!(sandbox.names("server").is_empty());
        assert_eq!(sandbox.read("outside/keep.txt").as_deref(), Some("outside"));
        assert_eq!(sandbox.names("outside"), ["keep.txt"]);
    }

    #[test]
    fn a_locked_file_is_not_deleted_for_good() {
        let sandbox = Sandbox::new();
        sandbox.put("server/first", "x");
        sandbox.put("server/folder/a", "a");
        let held = sandbox.put("server/folder/deep/held", "x");
        sandbox.put("server/folder/z", "z");
        let files = sandbox.files(false);
        refused(&sandbox, &files, "first");
        refused(&sandbox, &files, "folder");
        let locked = lock(&held);
        let result = files.delete_for_good(&[rel("first"), rel("folder")], true);
        assert!(
            matches!(&result, Err(Error::InUse { name }) if name == "held"),
            "{result:?}"
        );
        // Found before anything was touched.
        assert_eq!(sandbox.names("server"), ["first", "folder"]);
        assert_eq!(sandbox.names("server/folder"), ["a", "deep", "z"]);
        drop(locked);
        files
            .delete_for_good(&[rel("first"), rel("folder")], true)
            .unwrap();
        assert!(sandbox.names("server").is_empty());
    }

    #[test]
    fn a_deletion_that_stops_names_what_is_left() {
        let sandbox = Sandbox::new();
        let files = sandbox.files(false);
        for name in ["a", "b", "c"] {
            sandbox.put(&format!("server/{name}"), name);
            refused(&sandbox, &files, name);
        }
        let mut locked = None;
        let result = files.delete_for_good_with(&[rel("a"), rel("b"), rel("c")], true, || {
            locked = Some(lock(&sandbox.dir.join("b")));
        });
        assert!(
            matches!(
                &result,
                Err(Error::NotDeleted { names, source })
                    if *names == ["b", "c"] && matches!(**source, Error::InUse { .. })
            ),
            "{result:?}"
        );
        assert_eq!(sandbox.names("server"), ["b", "c"]);
    }

    #[test]
    fn deleting_for_good_keeps_the_guards() {
        let sandbox = Sandbox::new();
        sandbox.put("server/world/level.dat", "x");
        sandbox.put("server/server.json", "x");
        let files = sandbox.files(false);
        refused(&sandbox, &files, "world");

        let unconfirmed = files.delete_for_good(&[rel("world")], false);
        assert!(
            matches!(unconfirmed, Err(Error::Unconfirmed { .. })),
            "{unconfirmed:?}"
        );
        assert!(matches!(
            files.delete_for_good(&[RelPath::root()], true),
            Err(Error::RootFolder)
        ));
        assert!(matches!(
            files.delete_for_good(&[rel("server.json")], true),
            Err(Error::Locked { .. })
        ));
        assert!(matches!(
            sandbox.files(true).delete_for_good(&[rel("world")], true),
            Err(Error::Locked { .. })
        ));
        assert_eq!(sandbox.names("server"), ["server.json", "world"]);
        files.delete_for_good(&[rel("world")], true).unwrap();
        assert_eq!(sandbox.names("server"), ["server.json"]);
    }

    #[test]
    fn a_write_checks_the_file_right_before_the_swap() {
        let sandbox = Sandbox::new();
        let path = sandbox.put("server/a.txt", "read");
        let files = sandbox.files(false);
        let read = files.read_text(&rel("a.txt")).unwrap();
        let result = files.write_text_with(&rel("a.txt"), &read, "mine", || {
            std::fs::write(&path, "theirs").unwrap();
        });
        assert!(matches!(result, Err(Error::ChangedOnDisk(_))), "{result:?}");
        assert_eq!(sandbox.read("server/a.txt").as_deref(), Some("theirs"));
        assert_eq!(sandbox.names("server"), ["a.txt"]);
    }

    #[test]
    fn search_gives_up_after_looking_at_enough() {
        let sandbox = Sandbox::new();
        for name in ["a1", "a2", "a3", "d/a4"] {
            sandbox.put(&format!("server/{name}"), "x");
        }
        let files = sandbox.files(false);
        assert_eq!(files.search_within("a", 10, 100).len(), 4);
        assert_eq!(files.search_within("a", 10, 2).len(), 2);
        assert_eq!(files.search_within("a", 10, 4).len(), 3);
    }
}
