//! The automatic backups: each a list of files, which are made of pieces that all
//! the lists share. So any of them can be deleted, and the others stay whole.
//!
//! A list appears last, when all its pieces are on the disk. Whenever the program
//! ends, what is there is whole backups and perhaps pieces that no list uses.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

use super::keep::Weighed;
use super::moment::{Moment, reached};
use super::pieces::{self, PIECE, Packer, UNFINISHED, Writer, make_folder, unwritten};
use super::place::Home;
use super::world::{self, Walked, Worlds, is_below};
use super::{BackupInfo, Cause, Contents, Entry, EntryKind, Listing, PieceId, Progress};
use crate::config::world_path;
use crate::files::handles::{failed, is_link, open_plain, stamp_of};
use crate::http::{hex, write_error_to_error};
use crate::model::{Server, ServerKind};
use crate::paths::is_file_name;
use crate::store::{persist, stage, write_atomic};
use crate::{Error, Result};

const SCHEMA: u32 = 1;
/// After this long every file is read again, whatever its time says, and so is
/// what is stored of it.
const LOOK_AGAIN: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How often a file is read that changes meanwhile, and how often the folders are
/// looked through for files that come and go.
const TRIES: u32 = 3;
/// Between those, so that whatever is writing gets to its end.
const PAUSE: Duration = Duration::from_millis(500);
/// A file written to this short before it is read could be written to again
/// without its time showing it: FAT counts in steps of two seconds.
const RECENT: Duration = Duration::from_secs(4);
/// How many threads read, pack and store.
const THREADS: usize = 4;

/// From 1601, which Windows counts from, to 1970.
const EPOCH_SECONDS: u64 = 11_644_473_600;
/// The latest time that Windows has, in milliseconds since 1970.
pub(super) const MAX_MILLIS: u64 = i64::MAX as u64 / 10_000 - EPOCH_SECONDS * 1000;

/// What the file of a list is around the list itself: its hash comes first.
const START: &[u8] = br#"{"sha256":""#;
const MIDDLE: &[u8] = br#"","list":"#;
const END: &[u8] = b"}";

/// One backup, as it is on the disk.
#[derive(Serialize, Deserialize)]
struct List {
    schema: u32,
    /// In milliseconds since 1970.
    at: u64,
    cause: Cause,
    kind: ServerKind,
    game: String,
    level_name: String,
    worlds: Vec<String>,
    /// When every file was last read, whatever its time said, like `at`.
    all_read: u64,
    new_bytes: u64,
    /// Each before those in it.
    dirs: Vec<String>,
    files: Vec<Listed>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Listed {
    path: String,
    size: u64,
    /// As Windows counts: 100 ns since 1601.
    modified: u64,
    /// Whether it was written to so short before that its time does not tell
    /// whether it was written to again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    recent: bool,
    pieces: Vec<PieceId>,
}

impl List {
    /// What in it cannot be true, or would lead out of the worlds when it is put
    /// back. The hash tells only that nothing broke.
    fn unsound(&self) -> Option<&str> {
        let is_place = |path: &str| path.split('/').all(is_file_name);
        if world_path(&self.level_name).as_ref() != Some(&self.level_name) {
            return Some(&self.level_name);
        }
        if let Some(world) = self.worlds.iter().find(|world| !is_place(world)) {
            return Some(world);
        }
        let in_world =
            |path: &str| is_place(path) && self.worlds.iter().any(|world| is_below(path, world));
        if let Some(dir) = self.dirs.iter().find(|dir| !in_world(dir)) {
            return Some(dir);
        }
        let is_whole = |file: &Listed| {
            file.pieces.len() as u64 == file.size.div_ceil(PIECE as u64)
                && i64::try_from(file.modified).is_ok()
        };
        self.files
            .iter()
            .find(|file| !in_world(&file.path) || !is_whole(file))
            .map(|file| file.path.as_str())
    }

    fn whole_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }

    fn pieces(&self) -> impl Iterator<Item = PieceId> {
        self.files
            .iter()
            .flat_map(|file| file.pieces.iter().copied())
    }

    fn info(&self, id: String, kept: bool) -> BackupInfo {
        BackupInfo {
            id,
            at: from_millis(self.at),
            cause: self.cause.clone(),
            note: String::new(),
            kind: self.kind,
            game: self.game.clone(),
            new_bytes: self.new_bytes,
            whole_bytes: self.whole_bytes(),
            left_out: 0,
            kept,
        }
    }

    fn to_bytes(&self, path: &Path) -> Result<Vec<u8>> {
        let body = serde_json::to_vec(self).map_err(|source| Error::Json {
            path: path.to_path_buf(),
            source,
        })?;
        let hash = hex(&Sha256::digest(&body));
        Ok([START, hash.as_bytes(), MIDDLE, &body, END].concat())
    }

    /// `None` unless it is just what `to_bytes` made, of this version of the app.
    fn from_bytes(bytes: &[u8]) -> Option<List> {
        let (hash, rest) = bytes.strip_prefix(START)?.split_at_checked(64)?;
        let body = rest.strip_prefix(MIDDLE)?.strip_suffix(END)?;
        if hex(&Sha256::digest(body)).as_bytes() != hash {
            return None;
        }
        let list: List = serde_json::from_slice(body).ok()?;
        let sound = list.schema == SCHEMA && list.at <= MAX_MILLIS && list.unsound().is_none();
        sound.then_some(list)
    }
}

/// What came of a backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub info: BackupInfo,
    /// The files that had to be read more than once, because something wrote to
    /// them. What is in the backup of them is from the last time.
    pub changed_while_read: Vec<String>,
}

/// The lists that are there.
struct Lists {
    readable: Vec<(String, List)>,
    unreadable: usize,
}

impl Home {
    /// Makes an automatic backup of `worlds`, as `world::find` gives them.
    ///
    /// The caller has stopped the server from saving, or keeps it from starting.
    /// The files are read by threads that let the game go first. If it fails, no
    /// list is left, nor what it had stored.
    pub fn back_up(
        &self,
        server: &Server,
        worlds: &Worlds,
        cause: Cause,
        at: SystemTime,
        p: &Progress,
    ) -> Result<Made> {
        let _changing = self.change();
        for folder in [self.auto(), self.lists_dir(), self.pieces_dir()] {
            make_folder(&folder)?;
        }
        let root = world::resolved(&server.dir)?;
        let at = to_millis(at);
        let lists = self.lists()?.readable;
        let previous = lists
            .iter()
            // One from later than now, by a clock that was wrong, would stay the
            // previous one for good.
            .filter(|(_, list)| list.at <= at)
            .max_by_key(|(id, list)| (list.at, order(id)))
            .map(|(_, list)| list)
            .filter(|list| {
                let passed = at.checked_sub(list.all_read).map(Duration::from_millis);
                passed.is_some_and(|passed| passed < LOOK_AGAIN)
            });
        let used = lists.iter().flat_map(|(_, list)| list.pieces()).collect();
        let writer = Writer::new(self.pieces_dir(), used, previous.is_none())?;
        let reader = Reader {
            root: &root,
            known: previous
                .iter()
                .flat_map(|list| &list.files)
                .map(|file| (file.path.as_str(), file))
                .collect(),
            writer: &writer,
            cancel: p.cancel,
            meter: Meter::new(p.on),
            failure: Mutex::default(),
            stop: AtomicBool::new(false),
            changed: Mutex::default(),
        };
        let id = self.free_id(at);
        let path = self.list_path(&id);
        let staged = reader
            .read_worlds(&worlds.folders)
            .and_then(|(dirs, files)| {
                let mut list = List {
                    schema: SCHEMA,
                    at,
                    cause,
                    kind: server.config.kind,
                    game: server.config.game.clone(),
                    level_name: worlds.level_name.clone(),
                    worlds: worlds.folders.clone(),
                    all_read: previous.map_or(at, |list| list.all_read),
                    new_bytes: 0,
                    dirs,
                    files,
                };
                // Such a list would be refused when it is read, the whole backup with it.
                if let Some(name) = list.unsound() {
                    return Err(Error::BadName(name.to_string()));
                }
                list.new_bytes = writer.new_bytes(&list.pieces().collect());
                reached(Moment::ListUnwritten);
                let staged = stage(&path, &list.to_bytes(&path)?).map_err(|error| match error {
                    Error::Io { path, source } => unwritten(&path, source),
                    error => error,
                })?;
                reached(Moment::ListUnnamed);
                Ok((list, staged))
            });
        let changed = std::mem::take(&mut *locked(&reader.changed));
        let (list, staged) = match staged {
            Ok(staged) => staged,
            Err(error) => {
                writer.take_back();
                return Err(error);
            }
        };
        // Nothing is taken back from here on: the list may be there even if this
        // fails, such as on a share that went away.
        persist(staged, &path).map_err(|error| unwritten(&path, error))?;
        settle(&path);
        Ok(Made {
            info: list.info(id, false),
            changed_while_read: changed.into_iter().collect(),
        })
    }

    /// The automatic backups, and what they take with what is left of unfinished
    /// ones.
    pub fn auto_listing(&self) -> Result<Listing> {
        let lists = self.lists()?;
        let mut backups: Vec<BackupInfo> = lists
            .readable
            .into_iter()
            .map(|(id, list)| {
                let kept = self.is_kept(&id);
                list.info(id, kept)
            })
            .collect();
        backups.sort_by(|a, b| (b.at, order(&b.id)).cmp(&(a.at, order(&a.id))));
        let found = pieces::look(&self.pieces_dir())?;
        let pieces = found.pieces.iter().map(|piece| piece.bytes);
        let unfinished = found.unfinished.iter().map(|(_, bytes)| bytes);
        let lists_bytes = pieces::entries(&self.lists_dir())?;
        Ok(Listing {
            backups,
            bytes: pieces
                .chain(unfinished.copied())
                .chain(lists_bytes.iter().map(|(_, bytes)| *bytes))
                .sum(),
            unreadable: lists.unreadable,
        })
    }

    /// What `keep` decides by. `None` while a list cannot be read: deleting would
    /// free nothing then, as `sweep` says, so backups would be lost for nothing.
    pub fn weigh(&self) -> Result<Option<Vec<Weighed>>> {
        let lists = self.lists()?;
        if lists.unreadable > 0 {
            return Ok(None);
        }
        let bytes: HashMap<PieceId, u64> = pieces::look(&self.pieces_dir())?
            .pieces
            .into_iter()
            .map(|piece| (piece.id, piece.bytes))
            .collect();
        let weighed = lists.readable.into_iter().map(|(id, list)| {
            let pieces: HashSet<PieceId> = list.pieces().collect();
            Weighed {
                at: from_millis(list.at),
                kept: self.is_kept(&id),
                id,
                pieces: pieces
                    .into_iter()
                    .map(|piece| (piece, bytes.get(&piece).copied().unwrap_or(0)))
                    .collect(),
            }
        });
        Ok(Some(weighed.collect()))
    }

    /// What is in an automatic backup. This `Home` is to be kept while it is used,
    /// and nothing is to be deleted meanwhile.
    pub fn auto_contents(&self, id: &str) -> Result<Box<dyn Contents>> {
        let list = read_list(&self.existing(id)?, id)?;
        let dirs = list.dirs.into_iter().map(|path| Entry {
            path,
            kind: EntryKind::Dir,
        });
        let mut entries: Vec<Entry> = dirs.collect();
        let mut pieces = vec![Vec::new(); entries.len()];
        for file in list.files {
            entries.push(Entry {
                path: file.path,
                kind: EntryKind::File {
                    size: file.size,
                    modified: from_ticks(file.modified),
                },
            });
            pieces.push(file.pieces);
        }
        Ok(Box::new(AutoContents {
            dir: self.pieces_dir(),
            worlds: list.worlds,
            level_name: list.level_name,
            entries,
            pieces,
        }))
    }

    /// Deletes one automatic backup, unless it is to be kept. What only it used
    /// stays until `sweep`, which is worth calling once after all that are to go.
    pub fn delete_auto(&self, id: &str) -> Result<()> {
        let _changing = self.change();
        let path = self.existing(id)?;
        if self.is_kept(id) {
            return Err(Error::BackupKept);
        }
        std::fs::remove_file(&path).map_err(|error| failed(&path, error))
    }

    pub fn keep_auto(&self, id: &str, kept: bool) -> Result<()> {
        let _changing = self.change();
        self.existing(id)?;
        let mark = self.mark_path(id);
        if kept {
            return write_atomic(&mark, b"");
        }
        match std::fs::remove_file(&mark) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(&mark, error)),
            _ => Ok(()),
        }
    }

    /// Removes the pieces that no list uses and what unfinished backups left.
    /// Returns how many bytes that freed. While a list cannot be read, or all are
    /// gone with their folder, nobody knows what is used, and of the automatic
    /// backups nothing is removed.
    pub fn sweep(&self) -> Result<u64> {
        let _changing = self.change();
        // The pieces are tidied whatever is wrong with the folder of the whole ones.
        let mut freed = self.remove_unfinished_whole().unwrap_or_else(|_| {
            tracing::warn!("cannot tidy the folder of the whole backups");
            0
        });
        let lists = self.lists()?;
        if lists.unreadable > 0 || !self.lists_dir().is_dir() {
            return Ok(freed);
        }
        let used: HashSet<PieceId> = lists
            .readable
            .iter()
            .flat_map(|(_, list)| list.pieces())
            .collect();
        let found = pieces::look(&self.pieces_dir())?;
        let unused = found
            .pieces
            .into_iter()
            .filter(|piece| !used.contains(&piece.id));
        let lists_unfinished = pieces::entries(&self.lists_dir())?
            .into_iter()
            .filter(|(path, _)| name_of(path).starts_with(UNFINISHED));
        for (path, bytes) in unused
            .map(|piece| (piece.path, piece.bytes))
            .chain(found.unfinished)
            .chain(lists_unfinished)
        {
            match std::fs::remove_file(&path) {
                Ok(()) => freed += bytes,
                // It goes the next time. The rest need not wait for it.
                Err(error) => {
                    let name = name_of(&path);
                    tracing::warn!(file = %name, kind = ?error.kind(), "cannot remove an unused piece");
                }
            }
            reached(Moment::PieceDeleted);
        }
        Ok(freed)
    }

    pub(super) fn change(&self) -> MutexGuard<'_, ()> {
        locked(&self.changing)
    }

    fn auto(&self) -> PathBuf {
        self.dir().join("auto")
    }

    fn lists_dir(&self) -> PathBuf {
        self.auto().join("lists")
    }

    fn pieces_dir(&self) -> PathBuf {
        self.auto().join("pieces")
    }

    fn list_path(&self, id: &str) -> PathBuf {
        self.lists_dir().join(format!("{id}.json"))
    }

    /// The file that is there while the backup is to be kept.
    fn mark_path(&self, id: &str) -> PathBuf {
        self.lists_dir().join(format!("{id}.keep"))
    }

    fn is_kept(&self, id: &str) -> bool {
        // If that cannot be told, it is.
        !is_free(&self.mark_path(id))
    }

    /// The path of the list with this id, which comes from outside.
    fn existing(&self, id: &str) -> Result<PathBuf> {
        let unknown = || Error::UnknownBackup(id.to_string());
        if !is_file_name(id) {
            return Err(unknown());
        }
        let path = self.list_path(id);
        if is_free(&path) {
            return Err(unknown());
        }
        Ok(path)
    }

    /// An id for a backup of this moment.
    fn free_id(&self, at: u64) -> String {
        let mut number = 1u32;
        loop {
            let id = format!("{at:013}-{number}");
            // A mark that was left would keep it for good.
            if is_free(&self.list_path(&id)) && is_free(&self.mark_path(&id)) {
                return id;
            }
            number += 1;
        }
    }

    fn lists(&self) -> Result<Lists> {
        let mut lists = Lists {
            readable: Vec::new(),
            unreadable: 0,
        };
        for (path, _) in pieces::entries(&self.lists_dir())? {
            let name = name_of(&path);
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            match read_list(&path, id) {
                Ok(list) => lists.readable.push((id.to_string(), list)),
                Err(_) => lists.unreadable += 1,
            }
        }
        Ok(lists)
    }
}

fn read_list(path: &Path, id: &str) -> Result<List> {
    let bytes = std::fs::read(path).map_err(|error| failed(path, error))?;
    List::from_bytes(&bytes).ok_or_else(|| Error::BackupDamaged(format!("{id}.json")))
}

/// What ids are sorted by among backups of one moment: the later has the higher
/// number.
pub(super) fn order(id: &str) -> (usize, &str) {
    (id.len(), id)
}

/// Puts the name a file has just got on the disk too. Where that fails it is there
/// soon all the same.
pub(super) fn settle(path: &Path) {
    let _ = OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.sync_all());
}

/// Lets the game go first.
pub(super) fn give_way() {
    // SAFETY: the handle always stands for the thread that uses it.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

fn is_free(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

pub(super) fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn to_millis(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).map_or(MAX_MILLIS, |millis| millis.min(MAX_MILLIS))
}

/// `millis` is no more than `MAX_MILLIS`.
pub(super) fn from_millis(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis)
}

/// The time that Windows writes as `ticks`, no more than fit an `i64`.
pub(super) fn from_ticks(ticks: u64) -> SystemTime {
    const SECOND: u64 = 10_000_000;
    let since = Duration::new(ticks / SECOND, (ticks % SECOND) as u32 * 100);
    UNIX_EPOCH - Duration::from_secs(EPOCH_SECONDS) + since
}

/// Reads worlds and stores what is in them.
struct Reader<'a> {
    root: &'a Path,
    /// The files of the previous backup, for which their size and time are enough.
    /// Empty when all are to be read.
    known: HashMap<&'a str, &'a Listed>,
    writer: &'a Writer,
    cancel: &'a CancellationToken,
    meter: Meter<'a>,
    /// Why the first thread that failed did.
    failure: Mutex<Option<Error>>,
    /// Set when one failed, for the others.
    stop: AtomicBool,
    changed: Mutex<BTreeSet<String>>,
}

/// Why a file could not be taken this time.
pub(super) enum Untaken {
    /// It could not be read, which may pass.
    Unread(io::Error),
    Failed(Error),
}

impl From<Error> for Untaken {
    fn from(error: Error) -> Untaken {
        Untaken::Failed(error)
    }
}

impl Reader<'_> {
    /// The folders and the files of the worlds.
    fn read_worlds(&self, folders: &[String]) -> Result<(Vec<String>, Vec<Listed>)> {
        let mut dirs = BTreeSet::new();
        let mut files: BTreeMap<String, Listed> = BTreeMap::new();
        let still_gone = gather(self.root, folders, |mut walked| {
            dirs.extend(walked.dirs);
            walked.files.retain(|(path, _)| !files.contains_key(path));
            if walked.files.is_empty() {
                return Ok((false, Vec::new()));
            }
            self.meter
                .expect(walked.files.iter().map(|(_, size)| size).sum());
            let (read, gone) = self.read_files(&walked.files)?;
            files.extend(read.into_iter().map(|file| (file.path.clone(), file)));
            Ok((true, gone.into_iter().collect()))
        })?;
        if let Some(name) = still_gone.into_iter().next() {
            return Err(Error::WorldChanging(name));
        }
        self.check()?;
        if files.is_empty() {
            return Err(Error::NoWorld);
        }
        self.meter.finish();
        Ok((dirs.into_iter().collect(), files.into_values().collect()))
    }

    /// Reads `files` with several threads. Also returns one that was gone, if any
    /// was.
    fn read_files(&self, files: &[(String, u64)]) -> Result<(Vec<Listed>, Option<String>)> {
        let next = AtomicUsize::new(0);
        let work = || {
            give_way();
            let mut packer = Packer::new();
            let mut buffer = vec![0; PIECE];
            let (mut read, mut gone) = (Vec::new(), None);
            while let Some((path, _)) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                match self.read_file(path, &mut packer, &mut buffer) {
                    Ok(Some(file)) => read.push(file),
                    Ok(None) => gone = Some(path.clone()),
                    Err(error) => {
                        locked(&self.failure).get_or_insert(error);
                        self.stop.store(true, Ordering::Release);
                        break;
                    }
                }
            }
            (read, gone)
        };
        let done: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..THREADS.min(files.len()))
                .map(|_| scope.spawn(work))
                .collect();
            threads
                .into_iter()
                .map(|thread| {
                    let joined = thread.join();
                    joined.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        });
        if let Some(error) = locked(&self.failure).take() {
            return Err(error);
        }
        let mut read = Vec::with_capacity(files.len());
        let mut gone = None;
        for (some, missing) in done {
            read.extend(some);
            gone = gone.or(missing);
        }
        Ok((read, gone))
    }

    /// Takes one file, more than once if need be. `None` if it is gone.
    fn read_file(
        &self,
        path: &str,
        packer: &mut Packer,
        buffer: &mut [u8],
    ) -> Result<Option<Listed>> {
        let at = world::path_of(self.root, path);
        let changed = || {
            locked(&self.changed).insert(path.to_string());
        };
        take(path, &at, changed, || {
            self.read_once(path, &at, packer, buffer)
        })
    }

    /// Takes one file. `None` if it changed meanwhile.
    fn read_once(
        &self,
        path: &str,
        at: &Path,
        packer: &mut Packer,
        buffer: &mut [u8],
    ) -> Result<Option<Listed>, Untaken> {
        self.check()?;
        let mut file = open(at).map_err(Untaken::Unread)?;
        let now = SystemTime::now();
        // Asked of the file itself: its folder has an old size and time of one that
        // is open, as those of a running server are.
        let before = stamp_of(&file).map_err(Untaken::Unread)?;
        let Some((size, modified)) = before.file else {
            // A folder has taken its place.
            return Err(Untaken::Unread(ErrorKind::NotFound.into()));
        };
        if let Some(known) = self.known.get(path)
            && (known.size, known.modified, known.recent) == (size, modified, false)
            && self.writer.has(&known.pieces)
        {
            self.meter.add(size);
            return Ok(Some((*known).clone()));
        }
        let mut pieces = Vec::new();
        let mut read = 0;
        loop {
            self.check()?;
            let length = fill(&mut file, buffer).map_err(Untaken::Unread)?;
            read += length as u64;
            // One that grows all the time has no end.
            if read > size {
                return Ok(None);
            }
            if length > 0 {
                pieces.push(self.writer.put(&buffer[..length], packer)?);
                self.meter.add(length as u64);
            }
            if length < buffer.len() {
                break;
            }
        }
        if read != size || stamp_of(&file).map_err(Untaken::Unread)? != before {
            return Ok(None);
        }
        Ok(Some(Listed {
            path: path.to_string(),
            size,
            modified,
            recent: from_ticks(modified) + RECENT > now,
            pieces,
        }))
    }

    /// Fails when the user has stopped it, or another thread has failed.
    fn check(&self) -> Result<()> {
        if self.stop.load(Ordering::Acquire) || self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
}

/// Looks through `folders` of the resolved server folder `root` and has `found`
/// take what is new, again until nothing in them is: the game writes a file under
/// another name and then renames it, so one that is gone is there as another.
/// `found` tells whether anything was new, and names the files that were gone.
///
/// Returns what was still going away when it looked the last time, which is for
/// the caller to fail for or to go without.
pub(super) fn gather(
    root: &Path,
    folders: &[String],
    mut found: impl FnMut(Walked) -> Result<(bool, Vec<String>)>,
) -> Result<Vec<String>> {
    for tried in 1.. {
        let mut walked = world::walk(root, folders)?;
        let folders_gone = std::mem::take(&mut walked.gone);
        let (new, mut gone) = found(walked)?;
        if !new && folders_gone.is_empty() {
            break;
        }
        gone.extend(folders_gone);
        if tried == TRIES {
            // Otherwise new ones come faster than they are read. What was there
            // when this began is taken.
            return Ok(gone);
        }
        if !gone.is_empty() {
            std::thread::sleep(PAUSE);
        }
    }
    Ok(Vec::new())
}

/// Has `once` take the file `path`, which is at `at`, until it does not change
/// meanwhile, and tells `changed` of each time it did. `None` if it is gone.
pub(super) fn take<T>(
    path: &str,
    at: &Path,
    mut changed: impl FnMut(),
    mut once: impl FnMut() -> Result<Option<T>, Untaken>,
) -> Result<Option<T>> {
    let mut tried = 1;
    loop {
        let last = tried == TRIES;
        match once() {
            Ok(Some(taken)) => return Ok(Some(taken)),
            Ok(None) => {
                changed();
                if last {
                    return Err(Error::WorldChanging(path.to_string()));
                }
            }
            Err(Untaken::Unread(error)) if error.kind() == ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(Untaken::Unread(error)) if last => return Err(failed(at, error)),
            Err(Untaken::Unread(_)) => {}
            Err(Untaken::Failed(error)) => return Err(error),
        }
        std::thread::sleep(PAUSE);
        tried += 1;
    }
}

/// Opens a file of a server. Whoever writes to it, renames or deletes it is not
/// kept from that.
pub(super) fn open(path: &Path) -> io::Result<File> {
    let file = open_plain(path)?;
    let meta = file.metadata()?;
    if meta.file_type().is_symlink() {
        // It was none when the folder was looked through.
        return Err(ErrorKind::NotFound.into());
    }
    if is_link(&meta) {
        // What OneDrive has to fetch first is only read when it is not opened as
        // the reparse point it is.
        return File::open(path);
    }
    Ok(file)
}

/// Reads until `buffer` is full or the file ends.
pub(super) fn fill(file: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut length = 0;
    while length < buffer.len() {
        match file.read(&mut buffer[length..]) {
            Ok(0) => break,
            Ok(read) => length += read,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(length)
}

/// Tells how far it is, from all threads in turn, so that it never goes back.
pub(super) struct Meter<'a> {
    on: &'a (dyn Fn(u64, u64) + Sync),
    /// What is done and what there is.
    bytes: Mutex<(u64, u64)>,
}

impl<'a> Meter<'a> {
    pub(super) fn new(on: &'a (dyn Fn(u64, u64) + Sync)) -> Meter<'a> {
        Meter {
            on,
            bytes: Mutex::default(),
        }
    }

    pub(super) fn expect(&self, more: u64) {
        locked(&self.bytes).1 += more;
    }

    pub(super) fn add(&self, more: u64) {
        let mut bytes = locked(&self.bytes);
        // What is read twice, or has grown, is not told.
        bytes.0 = (bytes.0 + more).min(bytes.1);
        (self.on)(bytes.0, bytes.1);
    }

    pub(super) fn finish(&self) {
        let mut bytes = locked(&self.bytes);
        bytes.0 = bytes.1;
        (self.on)(bytes.0, bytes.1);
    }
}

struct AutoContents {
    dir: PathBuf,
    worlds: Vec<String>,
    level_name: String,
    entries: Vec<Entry>,
    /// The pieces of each entry.
    pieces: Vec<Vec<PieceId>>,
}

impl Contents for AutoContents {
    fn worlds(&self) -> &[String] {
        &self.worlds
    }

    fn level_name(&self) -> &str {
        &self.level_name
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn left_out(&self) -> &[String] {
        &[]
    }

    fn copy(&mut self, entry: usize, to: &mut dyn Write) -> Result<()> {
        let EntryKind::File { size, .. } = self.entries[entry].kind else {
            return Ok(());
        };
        let damaged = || Error::BackupDamaged(self.entries[entry].path.clone());
        let mut left = size;
        for id in &self.pieces[entry] {
            let content = pieces::read(&self.dir, *id)?.ok_or_else(damaged)?;
            // Every piece but the last is a whole one.
            if content.len() as u64 != left.min(PIECE as u64) {
                return Err(damaged());
            }
            to.write_all(&content)
                .map_err(|error| write_error_to_error(error.kind()))?;
            left -= content.len() as u64;
        }
        Ok(())
    }
}
