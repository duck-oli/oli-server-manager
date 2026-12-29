//! The cores that were downloaded, kept so that the next server of the same kind
//! and build needs no download. Only what an install has just made is taken in,
//! every file with its checksum, and each is checked again when it is used.
//!
//! In `<cache>/cores` there is a folder for each core, with `core.json` and
//! `files`. It is filled under a name of its own and gets its real one when it is
//! whole, and it loses that one before it is removed.

mod places;

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::files::handles::{failed, hold, is_at, is_link, move_new, open_plain};
use crate::http::long_path;
use crate::install::{file_error, launch_files, remove};
use crate::metrics::drive_free;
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
/// How long one use of the store waits for what holds its files or folders, such
/// as a virus scanner.
const HELD_LIMIT: Duration = Duration::from_secs(5);
const HELD_POLL: Duration = Duration::from_millis(100);

#[cfg(test)]
thread_local! {
    /// For each folder removed on this thread, whether `busy` was held then.
    static REMOVALS: std::cell::RefCell<Vec<bool>> = Default::default();
}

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

/// What limits taking a core in.
pub(crate) struct Bounds<'a> {
    /// The files of the core that are taken, where not all of them are.
    pub only: Option<&'a BTreeSet<String>>,
    /// Once this is cancelled nothing is kept.
    pub stop: &'a CancellationToken,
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
    /// How long one use of the store waits for what holds its files.
    limit: Duration,
    /// What is free on the drive of a folder, which a test can make little.
    free: fn(&Path) -> Option<u64>,
}

/// Keeps a folder of the store from being removed until dropped.
struct Claim<'a> {
    cores: &'a Cores,
    name: String,
}

impl Claim<'_> {
    /// Ends the claim while `busy` is held already, so that what is done with the
    /// folder next is done before anyone can take it up or fill its name.
    fn release(mut self, busy: &mut HashMap<String, usize>) {
        uncount(busy, &std::mem::take(&mut self.name));
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        // Without a name it was released.
        if !self.name.is_empty() {
            uncount(&mut self.cores.lock(), &self.name);
        }
    }
}

fn uncount(busy: &mut HashMap<String, usize>, name: &str) {
    if let Some(count) = busy.get_mut(name) {
        *count -= 1;
        if *count == 0 {
            busy.remove(name);
        }
    }
}

impl Cores {
    /// Removes what was broken off while it was kept or removed.
    pub fn open(paths: &Paths) -> Arc<Cores> {
        Cores::open_with_limit(paths, HELD_LIMIT)
    }

    /// `open` with another limit on waiting than the usual one, for tests.
    pub fn open_with_limit(paths: &Paths, limit: Duration) -> Arc<Cores> {
        let cores = Arc::new(Cores {
            paths: paths.clone(),
            busy: Mutex::default(),
            limit,
            free: drive_free,
        });
        if let Ok(Some((_held, root))) = cores.root() {
            for name in names(&root).unwrap_or_default() {
                if name.starts_with(TEMP_PREFIX)
                    && cores.discard_if(&root, &name, |_| true).is_err()
                {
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
        let Ok(Some((_held, root))) = self.root() else {
            return false;
        };
        read(&root.join(folder_name(key)), &Patience::none())
            .is_ok_and(|entry| will_do(&entry.list, key, published))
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
        let bounds = Bounds {
            only: None,
            stop: &CancellationToken::new(),
        };
        let (_, kept) = self.take_from(from, key, launch, java_major, published, &bounds)?;
        kept
    }

    /// `keep` for an install, which is told what was taken in also where
    /// another core stays in the store. Once `bounds.stop` is cancelled nothing is
    /// kept: the folder may be on its way out, and a core that was read from it
    /// then may lack files. Takes its time.
    pub(crate) fn keep_unless(
        &self,
        from: &Path,
        key: &CoreKey,
        launch: &LaunchSpec,
        java_major: u32,
        published: Option<&str>,
        bounds: &Bounds,
    ) -> Result<CoreList> {
        let (taken, kept) = self.take_from(from, key, launch, java_major, published, bounds)?;
        if kept.is_err() {
            tracing::warn!("a core that was downloaded is not kept");
        }
        Ok(taken)
    }

    /// Fills a folder of the store with the core in `from` and names it. Gives
    /// what was taken in, and what the store has of this core now.
    fn take_from(
        &self,
        from: &Path,
        key: &CoreKey,
        launch: &LaunchSpec,
        java_major: u32,
        published: Option<&str>,
        bounds: &Bounds,
    ) -> Result<(CoreList, Result<CoreList>)> {
        self.paths.kind_present(Kind::Cache)?;
        let store = self.paths.cores();
        std::fs::create_dir_all(&store).map_err(|source| file_error(&store, source))?;
        let (_held, root) = self
            .root()?
            .ok_or_else(|| file_error(&store, ErrorKind::NotFound.into()))?;
        let temp = self.claim(format!("{TEMP_PREFIX}{}", Uuid::new_v4()));
        let filling = root.join(&temp.name);
        let list = unfilled(key, launch, java_major, published);
        let free = (self.free)(&root);
        let kept = fill(from, &filling, list, bounds, free).and_then(|list| {
            // Looked at once all of it was read: whoever removes `from` cancels
            // first.
            if bounds.stop.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let kept = self.name(&root, &filling, list.clone());
            Ok((list, kept))
        });
        // It is gone already if it got its name.
        if remove(&filling).is_err() {
            tracing::warn!("what was left of a core stays for now");
        }
        kept
    }

    /// Copies the core into the folder `to`, where none of its files is yet, and
    /// checks each while it is read. `on` is told how many bytes of how many are
    /// done. `CoreDamaged` if the core is not there or not as it was stored: it is
    /// removed then, and what was copied stays in `to`. A file of it that only
    /// cannot be opened or read is an error of its own. Takes its time.
    pub fn copy_into(
        &self,
        key: &CoreKey,
        to: &Path,
        on: &dyn Fn(u64, u64),
        cancel: &CancellationToken,
    ) -> Result<CoreList> {
        self.copy_into_with((key, None), to, on, cancel, || {})
    }

    /// [`Self::copy_into`] for whoever knows what the publisher has by now:
    /// only a core of that publication is copied. Another one may have been
    /// kept since [`Self::has`] was asked, and stays: [`Error::CoreDamaged`]
    /// then too, with nothing copied.
    pub fn copy_as(
        &self,
        key: &CoreKey,
        published: Option<&str>,
        to: &Path,
        on: &dyn Fn(u64, u64),
        cancel: &CancellationToken,
    ) -> Result<CoreList> {
        self.copy_into_with((key, published), to, on, cancel, || {})
    }

    /// `after` runs once the claim on a damaged core has ended, so that a test
    /// can do what another thread may do then.
    fn copy_into_with(
        &self,
        (key, published): (&CoreKey, Option<&str>),
        to: &Path,
        on: &dyn Fn(u64, u64),
        cancel: &CancellationToken,
        after: impl FnOnce(),
    ) -> Result<CoreList> {
        let Some((_held, root)) = self.root()? else {
            return Err(Error::CoreDamaged);
        };
        let name = folder_name(key);
        let folder = root.join(&name);
        let claim = self.claim(name.clone());
        let patience = Patience::new(self.limit, Some(cancel));
        let copied = read(&folder, &patience).and_then(|entry| {
            if entry.list.key != *key {
                return Err(Fault::Store);
            }
            // Asked under the claim: until here another install could put
            // its own in the place of the one that was looked at.
            if !will_do(&entry.list, key, published) {
                return Err(Fault::Other(Error::CoreDamaged));
            }
            let files = folder.join(FILES_DIR);
            copy_files(&files, to, &entry.list.files, on, cancel, &patience)?;
            Ok(entry)
        });
        match copied {
            Ok(mut entry) => {
                entry.used = SystemTime::now();
                if write_json(&folder.join(LIST_FILE), &entry).is_err() {
                    tracing::warn!("cannot note that a core was used");
                }
                Ok(entry.list)
            }
            Err(Fault::Store) => {
                // The drive may have gone meanwhile, which says nothing of the core.
                self.paths.kind_present(Kind::Cache)?;
                let aside = {
                    let mut busy = self.lock();
                    claim.release(&mut busy);
                    if busy.contains_key(&name) {
                        Ok(None)
                    } else {
                        self.set_aside(&mut busy, &root, &name, true)
                    }
                };
                after();
                match aside {
                    Ok(Some(aside)) => self.remove_aside(&root, aside),
                    Ok(None) => {}
                    Err(_) => tracing::warn!("a damaged core stays for now"),
                }
                Err(Error::CoreDamaged)
            }
            // A wait that a cancel ended leaves what it waited for held.
            Err(Fault::Other(_)) if cancel.is_cancelled() => Err(Error::Cancelled),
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
            .filter_map(|name| read(&root.join(name), &Patience::none()).ok())
            .fold((0, 0), |(count, bytes), entry| {
                (
                    count + 1,
                    size_of_all(&entry.list.files).saturating_add(bytes),
                )
            })
    }

    /// Removes the cores that nothing has used for 30 days, those that are
    /// damaged, and what is left over of cores that are not being filled now.
    pub fn expire(&self, now: SystemTime) {
        let Ok(Some((_held, root))) = self.root() else {
            return;
        };
        let unused = |folder: &Path| match read(folder, &Patience::none()) {
            Ok(entry) => now
                .duration_since(entry.used)
                .is_ok_and(|idle| idle > UNUSED_LIMIT),
            // One that only cannot be opened now stays.
            Err(fault) => matches!(fault, Fault::Store),
        };
        for name in names(&root).unwrap_or_default() {
            let left_over = name.starts_with(TEMP_PREFIX);
            let gone = self.discard_if(&root, &name, |folder| left_over || unused(folder));
            if gone.is_err() {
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
            result = result.and(self.discard_if(&root, &name, |_| true));
        }
        result
    }

    /// The folder of the store, held so that it stays the folder it is, and where
    /// it really is. `None` while there is none.
    fn root(&self) -> Result<Option<(File, PathBuf)>> {
        // In a folder that is not ours any more nothing is counted, used or
        // removed.
        self.paths.kind_present(Kind::Cache)?;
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
            let mut aside = None;
            let named = {
                let mut busy = self.lock();
                match read(&at, &Patience::none()) {
                    Ok(there) if will_do(&there.list, &list.key, list.published.as_deref()) => {
                        Ok(there.list)
                    }
                    // It cannot be told what is there, so it stays.
                    Err(Fault::Other(error)) => Err(error),
                    // One that is being copied from cannot make way: the new one
                    // is not kept then.
                    _ if busy.contains_key(&name) => Ok(list.clone()),
                    _ => self
                        .set_aside(&mut busy, root, &name, false)
                        .and_then(|old| {
                            aside = old;
                            move_new(filled, &at).inspect_err(|_| {
                                // The one that was there comes back: without the
                                // new one it is what there is.
                                if let Some(old) = &aside
                                    && move_new(&root.join(&old.name), &at).is_err()
                                {
                                    tracing::warn!("a core that was kept is lost");
                                }
                            })
                        })
                        .map(|()| list.clone()),
                }
            };
            // Only with the new one in its place: otherwise it is back, or stays
            // where it is until what is left over goes.
            if let Some(aside) = aside.filter(|_| named.is_ok()) {
                self.remove_aside(root, aside);
            }
            // Something, such as a virus scanner, may hold a file for a moment.
            match named {
                Err(_) if start.elapsed() < self.limit => std::thread::sleep(HELD_POLL),
                named => return named,
            }
        }
    }

    /// Removes the folder `name` of the store if no one has a claim on it and
    /// `gone` says so of it.
    fn discard_if(&self, root: &Path, name: &str, gone: impl FnOnce(&Path) -> bool) -> Result<()> {
        let aside = {
            let mut busy = self.lock();
            if busy.contains_key(name) || !gone(&root.join(name)) {
                return Ok(());
            }
            self.set_aside(&mut busy, root, name, true)
        };
        if let Some(aside) = aside? {
            self.remove_aside(root, aside);
        }
        Ok(())
    }

    /// Takes its name from the folder `name` of the store, if there is one, so
    /// that no core is ever seen half removed. Gives what is then to be removed,
    /// claimed so that no one else removes it, to `remove_aside` once `busy` is let
    /// go. With `unlist`, one whose name cannot be taken loses its list, and is
    /// a core no more.
    fn set_aside(
        &self,
        busy: &mut HashMap<String, usize>,
        root: &Path,
        name: &str,
        unlist: bool,
    ) -> Result<Option<Claim<'_>>> {
        let at = root.join(name);
        if std::fs::symlink_metadata(&at).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
            return Ok(None);
        }
        if !may_remove(&self.paths.state, &at) {
            return Err(Error::HoldsServer(at));
        }
        let aside = if name.starts_with(TEMP_PREFIX) {
            name.to_string()
        } else {
            let aside = format!("{TEMP_PREFIX}{}", Uuid::new_v4());
            if let Err(error) = move_new(&at, &root.join(&aside)) {
                // Not through a link.
                if unlist && hold(&at).is_ok() {
                    let _ = std::fs::remove_file(at.join(LIST_FILE));
                }
                return Err(error);
            }
            aside
        };
        *busy.entry(aside.clone()).or_default() += 1;
        Ok(Some(Claim {
            cores: self,
            name: aside,
        }))
    }

    /// Removes what `set_aside` gave. What cannot be removed now goes later.
    /// Links are removed, never followed. A tree takes a while, so `busy` is not
    /// held.
    fn remove_aside(&self, root: &Path, aside: Claim<'_>) {
        #[cfg(test)]
        REMOVALS.with_borrow_mut(|held| held.push(self.busy.try_lock().is_err()));
        if remove(&root.join(&aside.name)).is_err() {
            tracing::warn!("what was left of a core stays for now");
        }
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

/// The waiting one use of the store has for what holds its files, all its waits
/// together.
struct Patience<'a> {
    left: Cell<Duration>,
    cancel: Option<&'a CancellationToken>,
}

impl<'a> Patience<'a> {
    fn new(limit: Duration, cancel: Option<&'a CancellationToken>) -> Patience<'a> {
        Patience {
            left: Cell::new(limit),
            cancel,
        }
    }

    /// For a use that waits for nothing.
    fn none() -> Patience<'static> {
        Patience::new(Duration::ZERO, None)
    }

    /// Does `work` again while it fails for what says nothing of what is there:
    /// something holds it, or it may not be opened just now. Until the limit is
    /// used up or the use is cancelled. What is not there is not waited for.
    fn wait_for<T>(&self, mut work: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        let mut since = None;
        let done = loop {
            match work() {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    let waited = since.get_or_insert_with(Instant::now).elapsed();
                    let cancelled = self.cancel.is_some_and(CancellationToken::is_cancelled);
                    if cancelled || waited >= self.left.get() {
                        break Err(error);
                    }
                    std::thread::sleep(HELD_POLL);
                }
                done => break done,
            }
        };
        if let Some(since) = since {
            self.left
                .set(self.left.get().saturating_sub(since.elapsed()));
        }
        done
    }
}

/// What failing to open or read something of the store says of the core: only
/// what is missing is surely damaged.
fn fault_of(path: &Path, error: io::Error) -> Fault {
    match error.kind() {
        ErrorKind::NotFound => Fault::Store,
        _ => Fault::Other(failed(path, error)),
    }
}

/// The list of the core in `folder`.
fn read(folder: &Path, patience: &Patience) -> Result<Entry, Fault> {
    let path = folder.join(LIST_FILE);
    let unread = |error| fault_of(&path, error);
    let there = patience
        .wait_for(|| std::fs::symlink_metadata(folder))
        .map_err(unread)?;
    // What a link leads to is no core of ours.
    if is_link(&there) || !there.is_dir() {
        return Err(Fault::Store);
    }
    let bytes = patience
        .wait_for(|| {
            let file = open_plain(&path)?;
            let meta = file.metadata()?;
            if is_link(&meta) || !meta.is_file() {
                return Ok(None);
            }
            let mut bytes = Vec::new();
            file.take(LIST_LIMIT).read_to_end(&mut bytes)?;
            Ok(Some(bytes))
        })
        .map_err(unread)?;
    bytes
        .and_then(|bytes| serde_json::from_slice::<Entry>(&bytes).ok())
        .filter(|entry| sound(&entry.list))
        .ok_or(Fault::Store)
}

/// Whether a list names what can be copied into a folder and started there: every
/// path one of a core inside that folder, and every file it is started from.
pub(crate) fn sound(list: &CoreList) -> bool {
    let started = launch_files(&list.launch);
    let names: HashSet<String> = list
        .files
        .iter()
        .map(|file| file.path.to_lowercase())
        .collect();
    let listed = |file: &String| names.contains(&file.to_lowercase());
    // No two are one on a disk of Windows, and none lies in another.
    let apart = |name: &String| {
        let mut above = name.match_indices('/').map(|(at, _)| &name[..at]);
        !above.any(|above| names.contains(above))
    };
    !started.is_empty()
        && started
            .iter()
            .all(|file| is_plain(file) && !is_users(file) && listed(file))
        && names.len() == list.files.len()
        && names.iter().all(apart)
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

fn unfilled(
    key: &CoreKey,
    launch: &LaunchSpec,
    java_major: u32,
    published: Option<&str>,
) -> CoreList {
    CoreList {
        key: key.clone(),
        files: Vec::new(),
        launch: launch.clone(),
        java_major,
        published: published.map(str::to_string),
    }
}

/// What `keep` would take of the folder `from`, only read: for a core that is not
/// kept. Takes its time.
pub(crate) fn list_of(
    from: &Path,
    key: &CoreKey,
    launch: &LaunchSpec,
    java_major: u32,
    published: Option<&str>,
) -> Result<CoreList> {
    let mut list = unfilled(key, launch, java_major, published);
    let from = long_path(from).map_err(|source| file_error(from, source))?;
    for path in files_of(&from, &list)? {
        let source = below(&from, &path);
        let unread = |error| file_error(&source, error);
        let mut reading = open_core_file(&source, &path)?;
        let (size, sha256) = in_pieces(&mut reading, &Patience::none(), unread, |_| Ok(()))?;
        list.files.push(CoreFile { path, size, sha256 });
    }
    Ok(list)
}

/// The paths of the files of `from` that make up the core of `list`, with all
/// that it is started from.
fn files_of(from: &Path, list: &CoreList) -> Result<Vec<String>> {
    let started = launch_files(&list.launch);
    if let Some(bad) = started
        .iter()
        .find(|file| !is_plain(file) || is_users(file))
    {
        return Err(Error::BadName(bad.clone()));
    }
    let paths = core_files(from, list.key.kind, started)?;
    let found = |file: &String| paths.iter().any(|path| path.eq_ignore_ascii_case(file));
    if started.is_empty() || !started.iter().all(found) {
        return Err(Error::NothingToStart);
    }
    Ok(paths)
}

/// Fills the folder `into` with the core in `from`, and its `list` with what was
/// taken in.
fn fill(
    from: &Path,
    into: &Path,
    mut list: CoreList,
    bounds: &Bounds,
    free: Option<u64>,
) -> Result<CoreList> {
    let from = long_path(from).map_err(|source| file_error(from, source))?;
    let mut paths = files_of(&from, &list)?;
    paths.retain(|path| bounds.only.is_none_or(|only| only.contains(path)));
    // Kept on a drive with less than twice its room, it would take what the
    // install and the running servers need.
    let size = paths
        .iter()
        .filter_map(|path| std::fs::metadata(below(&from, path)).ok())
        .fold(0, |sum: u64, found| sum.saturating_add(found.len()));
    if free.is_some_and(|free| free < size.saturating_mul(2)) {
        return Err(Error::DiskFull { need: None });
    }
    for path in paths {
        if bounds.stop.is_cancelled() {
            return Err(Error::Cancelled);
        }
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

/// Opens a file of a folder that a core is taken from: it was a plain file when
/// it was listed, and has to be one still.
fn open_core_file(source: &Path, path: &str) -> Result<File> {
    let unread = |error| file_error(source, error);
    let file = open_plain(source).map_err(unread)?;
    let meta = file.metadata().map_err(unread)?;
    if !meta.is_file() || is_link(&meta) {
        return Err(Error::Link {
            name: path.to_string(),
        });
    }
    Ok(file)
}

/// Copies one file into the store, and reads the copy once more.
fn take_in(from: &Path, store: &Path, path: String) -> Result<CoreFile> {
    let (source, target) = (below(from, &path), below(store, &path));
    let unread = |error| file_error(&source, error);
    let unwritten = |error| file_error(&target, error);
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder).map_err(unwritten)?;
    }
    let mut reading = open_core_file(&source, &path)?;
    let mut writing = File::create_new(&target).map_err(unwritten)?;
    // Nothing is waited for here: a core that is not kept holds up no install.
    let (size, sha256) = in_pieces(&mut reading, &Patience::none(), unread, |piece| {
        writing.write_all(piece).map_err(unwritten)
    })?;
    drop(writing);
    let mut copy = File::open(&target).map_err(unwritten)?;
    if in_pieces(&mut copy, &Patience::none(), unwritten, |_| Ok(()))? != (size, sha256) {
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
    patience: &Patience,
) -> Result<(), Fault> {
    // Held before it is resolved: a link here would lead elsewhere.
    let _given = hold(to)?;
    let to = std::fs::canonicalize(to).map_err(|source| file_error(to, source))?;
    // The folders that are written in, each held so that it stays what it is.
    let mut held = HashMap::from([(to.clone(), hold(&to)?)]);
    let total = size_of_all(files);
    let mut done = 0;
    for file in files {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled.into());
        }
        let source = below(store, &file.path);
        let reading = stored(&source, file.size, patience)?;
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
            patience,
            |error| fault_of(&source, error),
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

/// A file of the store: one of this size that is reached through no link.
fn stored(path: &Path, size: u64, patience: &Patience) -> Result<File, Fault> {
    let (file, meta, there) = patience
        .wait_for(|| {
            let file = open_plain(path)?;
            let meta = file.metadata()?;
            let there = is_at(&file, path)?;
            Ok((file, meta, there))
        })
        .map_err(|error| fault_of(path, error))?;
    if there && meta.is_file() && !is_link(&meta) && meta.len() == size {
        Ok(file)
    } else {
        Err(Fault::Store)
    }
}

/// Reads all of `from` in pieces, and gives how long it was and its checksum.
fn in_pieces<E>(
    from: &mut impl Read,
    patience: &Patience,
    unread: impl Fn(io::Error) -> E,
    mut piece: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<(u64, [u8; 32]), E> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut length = 0;
    loop {
        let read = patience
            .wait_for(|| from.read(&mut buffer))
            .map_err(&unread)?;
        if read == 0 {
            return Ok((length, digest.finalize().into()));
        }
        digest.update(&buffer[..read]);
        length += read as u64;
        piece(&buffer[..read])?;
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    struct Home {
        root: TempDir,
        paths: Paths,
        cores: Arc<Cores>,
    }

    fn home() -> Home {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
        let cores = Cores::open(&paths);
        std::fs::create_dir(root.path().join("from")).unwrap();
        std::fs::write(root.path().join("from/server.jar"), "the server").unwrap();
        Home { root, paths, cores }
    }

    fn key(game: &str) -> CoreKey {
        CoreKey {
            kind: ServerKind::Paper,
            loader: None,
            game: game.to_string(),
            build: "7".to_string(),
        }
    }

    impl Home {
        fn keep(&self, game: &str, published: &str) {
            let launch = LaunchSpec::Jar {
                file: "server.jar".to_string(),
            };
            let from = self.root.path().join("from");
            self.cores
                .keep(&from, &key(game), &launch, 25, Some(published))
                .unwrap();
        }

        fn damage(&self, game: &str) {
            let folder = self.paths.cores().join(folder_name(&key(game)));
            std::fs::write(folder.join("files/server.jar"), "THE SERVER").unwrap();
        }

        /// Copies a core out, with `after` for `copy_into_with`.
        fn copy(&self, game: &str, after: impl FnOnce()) -> Result<CoreList> {
            let to = tempfile::tempdir_in(self.root.path()).unwrap();
            let cancel = CancellationToken::new();
            self.cores
                .copy_into_with((&key(game), None), to.path(), &|_, _| {}, &cancel, after)
        }
    }

    #[test]
    fn a_core_kept_while_a_damaged_one_is_dropped_stays() {
        let home = home();
        home.keep("26.4.1", "aa");
        home.damage("26.4.1");

        let copied = home.copy("26.4.1", || home.keep("26.4.1", "bb"));

        assert!(matches!(copied, Err(Error::CoreDamaged)), "{copied:?}");
        assert!(home.cores.has(&key("26.4.1"), Some("bb")));
    }

    #[test]
    fn the_core_that_was_there_comes_back_if_the_new_one_cannot_take_its_place() {
        let mut home = home();
        home.keep("26.4.1", "aa");
        Arc::get_mut(&mut home.cores).unwrap().limit = Duration::ZERO;
        let (_held, root) = home.cores.root().unwrap().unwrap();
        let filled = root.join(format!("{TEMP_PREFIX}filled"));
        std::fs::create_dir(&filled).unwrap();
        std::fs::write(filled.join("new"), "").unwrap();
        // As a virus scanner holds a new file: its folder cannot be renamed.
        let held = std::os::windows::fs::OpenOptionsExt::share_mode(
            std::fs::OpenOptions::new().read(true),
            1,
        )
        .open(filled.join("new"))
        .unwrap();
        let list = unfilled(&key("26.4.1"), &launch(), 25, Some("bb"));

        let named = home.cores.name(&root, &filled, list);

        assert!(named.is_err(), "{named:?}");
        assert!(home.cores.has(&key("26.4.1"), Some("aa")));
        let copied = home.copy("26.4.1", || {});
        assert!(copied.is_ok(), "{copied:?}");
        drop(held);
    }

    #[test]
    fn no_folder_is_removed_while_the_lock_is_held() {
        let home = home();
        let removed = |what: &str, work: &dyn Fn()| {
            REMOVALS.take();
            work();
            let held = REMOVALS.take();
            assert!(!held.is_empty(), "{what} removed nothing");
            assert!(held.iter().all(|held| !held), "{what}: {held:?}");
        };

        home.keep("26.4.1", "aa");
        removed("expire", &|| {
            let later = SystemTime::now() + 2 * UNUSED_LIMIT;
            home.cores.expire(later);
        });
        home.keep("26.4.1", "aa");
        removed("empty", &|| home.cores.empty().unwrap());
        home.keep("26.4.1", "aa");
        removed("making way", &|| home.keep("26.4.1", "bb"));
        home.damage("26.4.1");
        removed("damage", &|| assert!(home.copy("26.4.1", || {}).is_err()));
    }

    #[test]
    fn only_a_folder_that_is_being_filled_is_no_leftover() {
        let home = home();
        home.keep("26.4.1", "aa");
        let name = format!("{TEMP_PREFIX}filling");
        let filling = home.paths.cores().join(&name);
        std::fs::create_dir(&filling).unwrap();
        let claim = home.cores.claim(name);

        home.cores.expire(SystemTime::now());
        assert!(filling.exists());

        drop(claim);
        home.cores.expire(SystemTime::now());
        assert!(!filling.exists());
    }

    /// All of a core, unless it is given up.
    fn all(stop: &CancellationToken) -> Bounds<'_> {
        Bounds { only: None, stop }
    }

    fn launch() -> LaunchSpec {
        LaunchSpec::Jar {
            file: "server.jar".to_string(),
        }
    }

    #[test]
    fn a_core_that_would_fill_the_drive_is_not_kept() {
        let mut home = home();
        let from = home.root.path().join("from");
        let cores = Arc::get_mut(&mut home.cores).unwrap();
        // A byte short of twice the core.
        cores.free = |_| Some(19);

        let kept = home
            .cores
            .keep(&from, &key("26.4.1"), &launch(), 25, Some("aa"));

        assert!(matches!(kept, Err(Error::DiskFull { .. })), "{kept:?}");
        assert_eq!(home.cores.totals(), (0, 0));
        Arc::get_mut(&mut home.cores).unwrap().free = |_| Some(20);
        home.keep("26.4.1", "aa");
        assert_eq!(home.cores.totals(), (1, 10));
    }

    #[test]
    fn a_core_is_not_kept_once_its_install_is_given_up() {
        let home = home();
        let from = home.root.path().join("from");
        let stop = CancellationToken::new();
        stop.cancel();

        let kept = home.cores.keep_unless(
            &from,
            &key("26.4.1"),
            &launch(),
            25,
            Some("aa"),
            &all(&stop),
        );

        assert!(matches!(kept, Err(Error::Cancelled)), "{kept:?}");
        assert_eq!(home.cores.totals(), (0, 0));
        assert_eq!(std::fs::read_dir(home.paths.cores()).unwrap().count(), 0);
    }

    #[test]
    fn an_install_is_told_of_its_own_files_also_when_another_core_stays() {
        let home = home();
        home.keep("26.4.1", "aa");
        let from = home.root.path().join("from");
        std::fs::write(from.join("server.jar"), "another server").unwrap();
        let stop = CancellationToken::new();
        let key = key("26.4.1");

        let made = home
            .cores
            .keep_unless(&from, &key, &launch(), 25, Some("aa"), &all(&stop))
            .unwrap();

        assert_eq!(made.files[0].size, "another server".len() as u64);
        // As it is told where nothing can be kept.
        let listed = list_of(&from, &key, &launch(), 25, Some("aa")).unwrap();
        assert_eq!(listed, made);
        // The one that was there is still there.
        assert_eq!(home.cores.totals(), (1, "the server".len() as u64));
    }

    #[test]
    fn what_is_taken_in_is_no_link() {
        let home = home();
        let from = home.root.path().join("from");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&from.join("link.jar"), &home.root.path().join("home")])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");

        let taken = take_in(
            &from,
            &home.root.path().join("into"),
            "link.jar".to_string(),
        );

        assert!(matches!(taken, Err(Error::Link { .. })), "{taken:?}");
    }
}
