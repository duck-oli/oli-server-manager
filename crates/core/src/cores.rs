//! The cores that were downloaded, kept so that the next server of the same kind
//! and build needs no download. Only what an install has just made is taken in,
//! every file with its checksum, and each is checked again when it is used.
//!
//! In `<cache>/cores` there is a folder for each core, with `core.json` and
//! `files`. It is filled under a name of its own and gets its real one when it is
//! whole, and it loses that one before it is removed.

mod places;

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::files::handles::{hold, is_at, is_link, move_new, open_plain};
use crate::http::long_path;
use crate::install::{file_error, launch_files, remove};
use crate::model::{ArclightLoader, LaunchSpec, ServerKind};
use crate::paths::{Paths, is_file_name};
use crate::places::Kind;
use crate::store::{may_remove, write_json};
use crate::{Error, Result};

pub(crate) use places::is_core;
use places::is_users;

const LIST_FILE: &str = "core.json";
const FILES_DIR: &str = "files";
/// Starts the name of a folder that is being filled or removed.
const TEMP_PREFIX: &str = "tmp-";
/// How long a core stays that nothing uses.
const UNUSED_LIMIT: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The largest `core.json` that is read.
const LIST_LIMIT: u64 = 16 << 20;
/// How long a core waits for its name while something, such as a virus scanner,
/// holds one of its new files open.
const HELD_LIMIT: Duration = Duration::from_secs(5);
const HELD_POLL: Duration = Duration::from_millis(100);

/// What makes one core another than the next.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CoreKey {
    pub kind: ServerKind,
    pub loader: Option<ArclightLoader>,
    pub game: String,
    pub build: String,
}

/// One file of a core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreFile {
    /// Below the server's folder, with `/` in it.
    pub path: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

/// What is kept of a core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreList {
    pub key: CoreKey,
    pub files: Vec<CoreFile>,
    pub launch: LaunchSpec,
    pub java_major: u32,
    /// The checksum the publisher gave, as it was written there.
    pub published: Option<String>,
}

/// The `core.json` of a core.
#[derive(Serialize, Deserialize)]
struct Entry {
    list: CoreList,
    /// When it was last kept or copied from.
    used: SystemTime,
}

/// Why a copy out of the store failed.
enum Fault {
    /// What is in the store is not what was stored.
    Store,
    /// Something that says nothing against the core.
    Other(Error),
}

impl From<Error> for Fault {
    fn from(error: Error) -> Fault {
        Fault::Other(error)
    }
}

pub struct Cores {
    paths: Paths,
    /// The folders of the store that are being copied from or filled, by name,
    /// and by how many. Those are not removed.
    busy: Mutex<HashMap<String, usize>>,
}

/// Keeps a folder of the store from being removed until dropped.
struct Claim<'a> {
    cores: &'a Cores,
    name: String,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let mut busy = self.cores.lock();
        if let Some(count) = busy.get_mut(&self.name) {
            *count -= 1;
            if *count == 0 {
                busy.remove(&self.name);
            }
        }
    }
}

impl Cores {
    /// Removes what was broken off while it was kept or removed.
    pub fn open(paths: &Paths) -> Arc<Cores> {
        let cores = Arc::new(Cores {
            paths: paths.clone(),
            busy: Mutex::default(),
        });
        if let Ok(Some((_held, root))) = cores.root() {
            for name in names(&root).unwrap_or_default() {
                if name.starts_with(TEMP_PREFIX) && cores.discard(&root, &name).is_err() {
                    tracing::warn!("what was left of a core stays for now");
                }
            }
        }
        cores
    }

    /// Whether the core is kept, and is the one the publisher has now. With no
    /// checksum from the publisher, such as offline, what is kept will do. Whether
    /// its files are whole is found out when they are copied.
    pub fn has(&self, key: &CoreKey, published: Option<&str>) -> bool {
        let folder = self.paths.cores().join(folder_name(key));
        self.paths.kind_present(Kind::Cache).is_ok()
            && read(&folder).is_some_and(|entry| will_do(&entry.list, key, published))
    }

    /// Takes in the core that an install has just made in `from`. Of one that is
    /// there already and will do, nothing is replaced, and that one is given.
    /// Takes its time.
    pub fn keep(
        &self,
        from: &Path,
        key: &CoreKey,
        launch: &LaunchSpec,
        java_major: u32,
        published: Option<&str>,
    ) -> Result<CoreList> {
        self.paths.kind_present(Kind::Cache)?;
        let store = self.paths.cores();
        std::fs::create_dir_all(&store).map_err(|source| file_error(&store, source))?;
        let (_held, root) = self
            .root()?
            .ok_or_else(|| file_error(&store, ErrorKind::NotFound.into()))?;
        let temp = self.claim(format!("{TEMP_PREFIX}{}", Uuid::new_v4()));
        let filling = root.join(&temp.name);
        let list = CoreList {
            key: key.clone(),
            files: Vec::new(),
            launch: launch.clone(),
            java_major,
            published: published.map(str::to_string),
        };
        let kept = fill(from, &filling, list).and_then(|list| self.name(&root, &filling, list));
        // It is gone already if it got its name.
        if remove(&filling).is_err() {
            tracing::warn!("what was left of a core stays for now");
        }
        kept
    }

    /// Copies the core into the folder `to`, where none of its files is yet, and
    /// checks each while it is read. `on` is told how many bytes of how many are
    /// done. `CoreDamaged` if the core is not there or not as it was stored: it is
    /// removed then, and what was copied stays in `to`. Takes its time.
    pub fn copy_into(
        &self,
        key: &CoreKey,
        to: &Path,
        on: &dyn Fn(u64, u64),
        cancel: &CancellationToken,
    ) -> Result<CoreList> {
        self.paths.kind_present(Kind::Cache)?;
        let Some((_held, root)) = self.root()? else {
            return Err(Error::CoreDamaged);
        };
        let name = folder_name(key);
        let folder = root.join(&name);
        let claim = self.claim(name.clone());
        let copied = match read(&folder).filter(|entry| entry.list.key == *key) {
            Some(entry) => {
                let files = folder.join(FILES_DIR);
                copy_files(&files, to, &entry.list.files, on, cancel).map(|()| entry)
            }
            None => Err(Fault::Store),
        };
        match copied {
            Ok(mut entry) => {
                entry.used = SystemTime::now();
                if write_json(&folder.join(LIST_FILE), &entry).is_err() {
                    tracing::warn!("cannot note that a core was used");
                }
                Ok(entry.list)
            }
            Err(Fault::Store) => {
                drop(claim);
                if self.discard_unused(&root, &name).is_err() {
                    tracing::warn!("a damaged core stays for now");
                }
                Err(Error::CoreDamaged)
            }
            Err(Fault::Other(error)) => Err(error),
        }
    }

    /// How many cores are kept, and how many bytes their files have.
    pub fn totals(&self) -> (usize, u64) {
        let Ok(Some((_held, root))) = self.root() else {
            return (0, 0);
        };
        names(&root)
            .unwrap_or_default()
            .iter()
            .filter(|name| !name.starts_with(TEMP_PREFIX))
            .filter_map(|name| read(&root.join(name)))
            .fold((0, 0), |(count, bytes), entry| {
                (
                    count + 1,
                    size_of_all(&entry.list.files).saturating_add(bytes),
                )
            })
    }

    /// Removes the cores that nothing has used for 30 days, and those that
    /// cannot be read.
    pub fn expire(&self, now: SystemTime) {
        let Ok(Some((_held, root))) = self.root() else {
            return;
        };
        for name in names(&root).unwrap_or_default() {
            if name.starts_with(TEMP_PREFIX) {
                continue;
            }
            // Held so that nobody takes it up between the look and the removal.
            let busy = self.lock();
            let unused = !busy.contains_key(&name)
                && read(&root.join(&name)).is_none_or(|entry| {
                    now.duration_since(entry.used)
                        .is_ok_and(|idle| idle > UNUSED_LIMIT)
                });
            if unused && self.discard(&root, &name).is_err() {
                tracing::warn!("a core that is used no more stays for now");
            }
        }
    }

    /// Removes every core that is not in use.
    pub fn empty(&self) -> Result<()> {
        let Some((_held, root)) = self.root()? else {
            return Ok(());
        };
        let mut result = Ok(());
        for name in names(&root)? {
            result = result.and(self.discard_unused(&root, &name));
        }
        result
    }

    /// The folder of the store, held so that it stays the folder it is, and where
    /// it really is. `None` while there is none.
    fn root(&self) -> Result<Option<(File, PathBuf)>> {
        let store = self.paths.cores();
        let held = match hold(&store) {
            Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                return Ok(None);
            }
            held => held?,
        };
        let real = std::fs::canonicalize(&store).map_err(|source| file_error(&store, source))?;
        Ok(Some((held, real)))
    }

    fn claim(&self, name: String) -> Claim<'_> {
        *self.lock().entry(name.clone()).or_default() += 1;
        Claim { cores: self, name }
    }

    /// Gives the filled folder the name of its key. A core that has the name
    /// already stays if it will do; otherwise it makes way.
    fn name(&self, root: &Path, filled: &Path, list: CoreList) -> Result<CoreList> {
        let name = folder_name(&list.key);
        let at = root.join(&name);
        let start = Instant::now();
        loop {
            {
                let busy = self.lock();
                if let Some(there) = read(&at)
                    && will_do(&there.list, &list.key, list.published.as_deref())
                {
                    return Ok(there.list);
                }
                // One that is being copied from cannot make way: the new one is
                // not kept then.
                if busy.contains_key(&name) {
                    return Ok(list);
                }
                self.discard(root, &name)?;
                match move_new(filled, &at) {
                    Ok(()) => return Ok(list),
                    Err(error) if start.elapsed() >= HELD_LIMIT => return Err(error),
                    Err(_) => {}
                }
            }
            std::thread::sleep(HELD_POLL);
        }
    }

    fn discard_unused(&self, root: &Path, name: &str) -> Result<()> {
        let busy = self.lock();
        if busy.contains_key(name) {
            return Ok(());
        }
        self.discard(root, name)
    }

    /// Removes the folder `name` of the store, if there is one. It loses its name
    /// first, so that no core is ever seen half removed; what cannot be removed
    /// then goes at the next start. Links are removed, never followed.
    fn discard(&self, root: &Path, name: &str) -> Result<()> {
        let at = root.join(name);
        if std::fs::symlink_metadata(&at).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
            return Ok(());
        }
        if !may_remove(&self.paths.state, &at, false) {
            return Err(Error::HoldsServer(at));
        }
        let aside = if name.starts_with(TEMP_PREFIX) {
            at
        } else {
            let aside = root.join(format!("{TEMP_PREFIX}{}", Uuid::new_v4()));
            if let Err(error) = move_new(&at, &aside) {
                // Without its list it is no core any more. Not through a link.
                if hold(&at).is_ok() {
                    let _ = std::fs::remove_file(at.join(LIST_FILE));
                }
                return Err(error);
            }
            aside
        };
        if remove(&aside).is_err() {
            tracing::warn!("what was left of a core stays for now");
        }
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        // Only counts are behind it, which a panic cannot leave half done.
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The name of a core's folder. Versions and builds are text from outside, so
/// they are never part of a path.
fn folder_name(key: &CoreKey) -> String {
    let written = serde_json::to_vec(key).expect("a key is plain data");
    Sha256::digest(written)
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The folders of the store that are its own. Whatever else is there stays.
fn names(root: &Path) -> Result<Vec<String>> {
    let unreadable = |source| file_error(root, source);
    let mut names = Vec::new();
    for entry in std::fs::read_dir(root).map_err(unreadable)? {
        let name = entry.map_err(unreadable)?.file_name();
        if let Ok(name) = name.into_string() {
            let core = name.len() == 32 && name.bytes().all(|byte| byte.is_ascii_hexdigit());
            if core || name.starts_with(TEMP_PREFIX) {
                names.push(name);
            }
        }
    }
    Ok(names)
}

/// The list of the core in `folder`. `None` if there is none that can be
/// believed.
fn read(folder: &Path) -> Option<Entry> {
    let file = open_plain(&folder.join(LIST_FILE)).ok()?;
    if is_link(&file.metadata().ok()?) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(LIST_LIMIT).read_to_end(&mut bytes).ok()?;
    let entry: Entry = serde_json::from_slice(&bytes).ok()?;
    sound(&entry.list).then_some(entry)
}

/// Whether all that a list names is a file of a core, inside the folder it is
/// copied to.
fn sound(list: &CoreList) -> bool {
    let started = launch_files(&list.launch);
    !list.files.is_empty()
        && started.iter().all(|file| is_plain(file) && !is_users(file))
        && list
            .files
            .iter()
            .all(|file| is_plain(&file.path) && belongs(list.key.kind, &file.path, started))
}

/// Whether a path with `/` in it stays in the folder it is below.
fn is_plain(path: &str) -> bool {
    path.split('/').all(is_file_name)
}

/// Whether a file is kept with a core: one of its places, or what the server is
/// started from.
fn belongs(kind: ServerKind, path: &str, started: &[String]) -> bool {
    let starts = || started.iter().any(|file| file.eq_ignore_ascii_case(path));
    is_core(kind, path) || (!is_users(path) && starts())
}

fn will_do(list: &CoreList, key: &CoreKey, published: Option<&str>) -> bool {
    let same = |now: &str| {
        let kept = list.published.as_deref();
        kept.is_some_and(|kept| kept.eq_ignore_ascii_case(now))
    };
    list.key == *key && published.is_none_or(same)
}

/// `dir` and the names of `path`, which has `/` in it: the long spelling of a
/// folder takes no `/`.
fn below(dir: &Path, path: &str) -> PathBuf {
    let mut full = dir.to_path_buf();
    full.extend(path.split('/'));
    full
}

fn size_of_all(files: &[CoreFile]) -> u64 {
    files
        .iter()
        .fold(0, |sum, file| file.size.saturating_add(sum))
}

/// Fills the folder `into` with the core in `from`, and its `list` with what was
/// taken in.
fn fill(from: &Path, into: &Path, mut list: CoreList) -> Result<CoreList> {
    let from = long_path(from).map_err(|source| file_error(from, source))?;
    let started = launch_files(&list.launch);
    if let Some(bad) = started
        .iter()
        .find(|file| !is_plain(file) || is_users(file))
    {
        return Err(Error::BadName(bad.clone()));
    }
    let paths = core_files(&from, list.key.kind, started)?;
    let found = |file: &String| paths.iter().any(|path| path.eq_ignore_ascii_case(file));
    if paths.is_empty() || !started.iter().all(found) {
        return Err(Error::NothingToStart);
    }
    for path in paths {
        let file = take_in(&from, &into.join(FILES_DIR), path)?;
        list.files.push(file);
    }
    let entry = Entry {
        list,
        used: SystemTime::now(),
    };
    write_json(&into.join(LIST_FILE), &entry)?;
    Ok(entry.list)
}

/// The files of `from` that a core is kept with, by their paths in it. Links are
/// not followed.
fn core_files(from: &Path, kind: ServerKind, started: &[String]) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let mut left = vec![(from.to_path_buf(), String::new())];
    while let Some((folder, above)) = left.pop() {
        let unreadable = |source| file_error(&folder, source);
        for entry in std::fs::read_dir(&folder).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            // The entry's own type: a link is neither a file nor a folder.
            let what = entry.file_type().map_err(unreadable)?;
            let name = entry.file_name();
            let path = format!("{above}{}", name.to_string_lossy());
            if what.is_dir() {
                left.push((entry.path(), format!("{path}/")));
            } else if what.is_file() && belongs(kind, &path, started) {
                // A core that lacks a file would not start.
                if name.to_str().is_none() || !is_plain(&path) {
                    return Err(Error::BadName(path));
                }
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Copies one file into the store, and reads the copy once more.
fn take_in(from: &Path, store: &Path, path: String) -> Result<CoreFile> {
    let (source, target) = (below(from, &path), below(store, &path));
    let unread = |error| file_error(&source, error);
    let unwritten = |error| file_error(&target, error);
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder).map_err(unwritten)?;
    }
    let mut reading = open_plain(&source).map_err(unread)?;
    let mut writing = File::create_new(&target).map_err(unwritten)?;
    let (size, sha256) = in_pieces(&mut reading, unread, |piece| {
        writing.write_all(piece).map_err(unwritten)
    })?;
    drop(writing);
    let mut copy = File::open(&target).map_err(unwritten)?;
    if in_pieces(&mut copy, unwritten, |_| Ok(()))? != (size, sha256) {
        return Err(Error::HashMismatch { file: path });
    }
    Ok(CoreFile { path, size, sha256 })
}

/// Copies the files of a core out of `store` into the folder `to`, through no
/// link and over nothing.
fn copy_files(
    store: &Path,
    to: &Path,
    files: &[CoreFile],
    on: &dyn Fn(u64, u64),
    cancel: &CancellationToken,
) -> Result<(), Fault> {
    let to = std::fs::canonicalize(to).map_err(|source| file_error(to, source))?;
    // The folders that are written in, each held so that it stays what it is.
    let mut held = HashMap::from([(to.clone(), hold(&to)?)]);
    let total = size_of_all(files);
    let mut done = 0;
    for file in files {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled.into());
        }
        let reading = stored(&below(store, &file.path), file.size).ok_or(Fault::Store)?;
        let target = below(&to, &file.path);
        let mut folder = to.clone();
        let above = file.path.rsplit_once('/').map(|(above, _)| above);
        for part in above.into_iter().flat_map(|above| above.split('/')) {
            folder.push(part);
            if !held.contains_key(&folder) {
                match std::fs::create_dir(&folder) {
                    Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                        return Err(file_error(&folder, error).into());
                    }
                    _ => {}
                }
                held.insert(folder.clone(), hold(&folder)?);
            }
        }
        let unwritten = |error: io::Error| match error.kind() {
            ErrorKind::AlreadyExists => Error::Exists {
                name: file.path.clone(),
            },
            _ => file_error(&target, error),
        };
        let mut writing = File::create_new(&target).map_err(unwritten)?;
        // One byte more than it has would tell that it has grown.
        let mut reading = reading.take(file.size.saturating_add(1));
        let read = in_pieces(
            &mut reading,
            |_| Fault::Store,
            |piece| {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled.into());
                }
                writing.write_all(piece).map_err(unwritten)?;
                done += piece.len() as u64;
                on(done, total);
                Ok(())
            },
        )?;
        if read != (file.size, file.sha256) {
            drop(writing);
            let _ = std::fs::remove_file(&target);
            return Err(Fault::Store);
        }
    }
    Ok(())
}

/// A file of the store, `None` unless it is a file of this size that is reached
/// through no link.
fn stored(path: &Path, size: u64) -> Option<File> {
    let file = open_plain(path).ok()?;
    let meta = file.metadata().ok()?;
    let plain = meta.is_file() && !is_link(&meta) && meta.len() == size;
    (plain && is_at(&file, path).ok()?).then_some(file)
}

/// Reads all of `from` in pieces, and gives how long it was and its checksum.
fn in_pieces<E>(
    from: &mut impl Read,
    unread: impl Fn(io::Error) -> E,
    mut piece: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<(u64, [u8; 32]), E> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut length = 0;
    loop {
        let read = from.read(&mut buffer).map_err(&unread)?;
        if read == 0 {
            return Ok((length, digest.finalize().into()));
        }
        digest.update(&buffer[..read]);
        length += read as u64;
        piece(&buffer[..read])?;
    }
}
