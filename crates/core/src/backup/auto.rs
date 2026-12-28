//! The automatic backups: each a list of files, which are made of pieces that all
//! the lists share. So any of them can be deleted, and the others stay whole.
//!
//! A list appears last, when all its pieces are on the disk. Whenever the program
//! ends, what is there is whole backups and perhaps pieces that no list uses.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{File, Metadata, OpenOptions};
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

use super::keep::{MayGo, Weighed, Weight, removable};
use super::moment::{Moment, reached};
use super::pieces::{
    self, PIECE, Packer, Writer, hold_folder, is_unfinished, make_folder, refuse_link, remove_held,
    unwritten,
};
use super::place::BadPlace;
use super::place::Home;
use super::world::{self, Seen, Walked, Worlds, is_below};
use super::{BackupInfo, Cause, Contents, Entry, EntryKind, Listing, PieceId, Progress};
use crate::config::world_path;
use crate::files::handles::{failed, is_link, open_plain, stamp_of};
use crate::http::{hex, write_error_to_error};
use crate::java::Places;
use crate::model::{Server, ServerKind};
use crate::paths::{is_file_name, is_stored_name};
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

/// The longest a list is written, and read: that of a world of more than 800 GB.
/// A larger file with the name of a list is not read into memory.
const MAX_LIST: u64 = 256 << 20;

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
    /// One more than the highest of the lists that were there when it was made:
    /// which was made last, whatever the clock said. Those from before it was
    /// written have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    number: Option<u64>,
    cause: Cause,
    kind: ServerKind,
    game: String,
    level_name: String,
    /// The server was off and had not ended in order, so the world may be half
    /// written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unclean: bool,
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

impl Listed {
    fn seen(&self) -> Seen {
        Seen {
            size: self.size,
            modified: self.modified,
        }
    }
}

impl List {
    /// What in it cannot be true, or would lead out of the worlds when it is put
    /// back. The hash tells only that nothing broke.
    fn unsound(&self) -> Option<&str> {
        let is_place = |path: &str| path.split('/').all(is_stored_name);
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

    /// One of the paths that cannot be together, as Windows takes them: two of one
    /// name, or one in a file. This takes long, so it is asked before a list is
    /// written and before its files are given out, not each time it is read.
    fn clashing(&self) -> Option<&str> {
        let dirs = self.dirs.iter().map(|dir| (Path::new(dir), false));
        let files = self.files.iter().map(|file| (Path::new(&file.path), true));
        Places::of(dirs.chain(files)).err()?.to_str()
    }

    fn whole_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }

    fn pieces(&self) -> impl Iterator<Item = PieceId> {
        self.files
            .iter()
            .flat_map(|file| file.pieces.iter().copied())
    }

    fn head(&self, id: String) -> Head {
        Head {
            id,
            at: self.at,
            number: self.number,
            unclean: self.unclean,
            cause: self.cause.clone(),
            kind: self.kind,
            game: self.game.clone(),
            all_read: self.all_read,
            new_bytes: self.new_bytes,
            whole_bytes: self.whole_bytes(),
        }
    }

    fn to_bytes(&self, path: &Path) -> Result<Vec<u8>> {
        let body = serde_json::to_vec(self).map_err(|source| Error::Json {
            path: path.to_path_buf(),
            source,
        })?;
        let hash = hex(&Sha256::digest(&body));
        let bytes = [START, hash.as_bytes(), MIDDLE, &body, END].concat();
        // Such a list would not be read again, the whole backup with it.
        if bytes.len() as u64 > MAX_LIST {
            return Err(failed(path, ErrorKind::FileTooLarge.into()));
        }
        Ok(bytes)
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

/// What is kept of a list that was read: all but its files, which can be very
/// many.
struct Head {
    id: String,
    at: u64,
    number: Option<u64>,
    unclean: bool,
    cause: Cause,
    kind: ServerKind,
    game: String,
    all_read: u64,
    new_bytes: u64,
    whole_bytes: u64,
}

impl Head {
    fn info(&self, kept: bool) -> BackupInfo {
        BackupInfo {
            id: self.id.clone(),
            at: from_millis(self.at),
            cause: self.cause.clone(),
            note: String::new(),
            kind: self.kind,
            game: self.game.clone(),
            new_bytes: self.new_bytes,
            whole_bytes: self.whole_bytes,
            left_out: 0,
            kept,
        }
    }

    fn weighed(&self, kept: bool) -> Weighed {
        Weighed {
            id: self.id.clone(),
            at: from_millis(self.at),
            number: self.number,
            kept,
            clean: !self.unclean,
            pieces: Vec::new(),
        }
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

/// What is in the folder of the lists.
#[derive(Default)]
struct Lists {
    readable: Vec<Head>,
    /// Lists that cannot be read, and all that is not known here: it may be a list
    /// that something renamed, whose pieces are still wanted.
    unreadable: usize,
    /// Files that never got their name, with their sizes.
    unfinished: Vec<(PathBuf, u64)>,
    /// The ids that are taken, also by a mark that is left alone.
    ids: Vec<String>,
    /// What all of it takes.
    bytes: u64,
}

/// How far above the highest number that can be read a list is numbered for
/// each list that cannot be read: more than the backups a server gets between
/// two moments at which all of them can be read. For each, as one of them may
/// itself have been numbered by such a leap while another could not be read.
const NUMBER_LEAP: u64 = 1_000_000;

/// What a file among the lists is, by its name.
enum Named {
    List(String),
    /// Says that the backup of this id is to be kept.
    Mark(String),
    Unfinished,
    Unknown,
}

impl Named {
    /// In any case, as Windows finds a file by its name.
    fn of(name: &OsStr) -> Named {
        let Some(name) = name.to_str() else {
            return Named::Unknown;
        };
        if is_unfinished(name) {
            return Named::Unfinished;
        }
        match name.rsplit_once('.') {
            Some((id, _)) if !is_file_name(id) => Named::Unknown,
            Some((id, end)) if end.eq_ignore_ascii_case("json") => Named::List(id.to_string()),
            Some((id, end)) if end.eq_ignore_ascii_case("keep") => Named::Mark(id.to_string()),
            _ => Named::Unknown,
        }
    }
}

/// A list, or the mark of one that is kept, to take along to another folder.
pub(super) struct ToMove {
    pub(super) source: PathBuf,
    /// The name it has there, as the app writes it.
    pub(super) name: String,
    pub(super) bytes: u64,
    pub(super) is_mark: bool,
}

impl Home {
    /// The lists and the marks to take along to another folder: all that reading
    /// finds here, in whatever letters its ending is. Fails rather than leave a
    /// backup behind: if a list cannot be read, or two files would be one there.
    pub(super) fn lists_to_move(&self) -> Result<Vec<ToMove>> {
        let readable = self.scan(|_, _| {})?.readable;
        let mut found = Vec::new();
        let mut names = HashSet::new();
        for (source, bytes) in pieces::entries(&self.lists_dir())? {
            let file_name = source.file_name().unwrap_or_default();
            let damaged = || Error::BackupDamaged(file_name.to_string_lossy().into_owned());
            let (name, is_mark) = match Named::of(file_name) {
                Named::List(id) if readable.iter().any(|head| head.id == id) => {
                    (format!("{id}.json"), false)
                }
                Named::List(_) => return Err(damaged()),
                // It says all it has to say by being there, and is made anew.
                Named::Mark(_) if bytes != 0 || !is_mark(&source) => return Err(damaged()),
                Named::Mark(id) => (format!("{id}.keep"), true),
                Named::Unfinished | Named::Unknown => continue,
            };
            if !names.insert(name.to_lowercase()) {
                return Err(damaged());
            }
            found.push(ToMove {
                source,
                name,
                bytes,
                is_mark,
            });
        }
        Ok(found)
    }

    /// Makes an automatic backup of `worlds`, as `world::find` gives them.
    ///
    /// The caller has stopped the server from saving, or keeps it from starting.
    /// The files are read by threads that let the game go first. If it fails, no
    /// list is left, nor what it had stored. But after [`Error::BackupUnsettled`] it
    /// is there and may not outlast a power cut: no older one is to go for it.
    ///
    /// The world that the settings name has to be in it, or it is
    /// [`Error::NoWorld`]: as the newest one it would outlive the whole ones.
    pub fn back_up(
        &self,
        server: &Server,
        worlds: &Worlds,
        cause: Cause,
        at: SystemTime,
        p: &Progress,
    ) -> Result<Made> {
        self.back_up_with(server, worlds, (cause, true), at, p, File::sync_all)
    }

    /// `clean`: the server runs or has ended in order.
    ///
    /// `settle` puts the list on the disk once it has its name, so that a test can
    /// have that fail.
    pub(super) fn back_up_with(
        &self,
        server: &Server,
        worlds: &Worlds,
        (cause, clean): (Cause, bool),
        at: SystemTime,
        p: &Progress,
        settle: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<Made> {
        let _changing = self.change();
        for folder in [self.auto(), self.lists_dir(), self.pieces_dir()] {
            make_folder(&folder)?;
        }
        let _held = self
            .hold_auto()?
            .ok_or(Error::BackupPlace(BadPlace::Missing))?;
        let root = world::resolved(&server.dir)?;
        let main = world::folder_at(&root, &worlds.level_name)?.ok_or(Error::NoWorld)?;
        if world::Programs::of(server).loads(&main) {
            return Err(Error::WorldLoadsPrograms(main));
        }
        let at = to_millis(at);
        let mut used = HashSet::new();
        let Lists {
            readable: heads,
            ids,
            unreadable,
            ..
        } = self.scan(|_, list| used.extend(list.pieces()))?;
        let id = free_id(at, &ids)?;
        let path = self.list_path(&id);
        let previous = heads
            .iter()
            // One from later than now, by a clock that was wrong, would stay the
            // previous one for good.
            .filter(|head| head.at <= at)
            .max_by_key(|head| (head.at, order(&head.id)))
            .filter(|head| {
                let passed = at.checked_sub(head.all_read).map(Duration::from_millis);
                passed.is_some_and(|passed| passed < LOOK_AGAIN)
            })
            // What is there goes for a backup that is put back, so this one is the
            // only copy of it: all is read anew, and what is stored of it too.
            .filter(|_| cause != Cause::BeforeRestore)
            // Only this one is held with its files. If it cannot be read a second
            // time, all is read anew.
            .and_then(|head| self.read(&head.id).ok());
        let previous = previous.as_ref();
        let numbers = heads.iter().filter_map(|head| head.number);
        // A list that cannot be read now may have a number that none of the
        // others has. This one is made after it all the same, and has to be
        // above it once it can be read again.
        let step = NUMBER_LEAP.saturating_mul(unreadable as u64).max(1);
        let number = numbers.max().unwrap_or(0).saturating_add(step);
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
        let staged = reader
            .read_worlds(&worlds.folders)
            .and_then(|(dirs, files)| {
                // A lock alone is no world: the game makes it before all else.
                let is_lock = |path: &str| {
                    let name = path.rsplit('/').next().unwrap_or(path);
                    name.eq_ignore_ascii_case(world::LOCK_FILE)
                };
                let of_world = |file: &Listed| is_below(&file.path, &main) && !is_lock(&file.path);
                if !files.iter().any(of_world) {
                    return Err(Error::NoWorld);
                }
                let mut list = List {
                    schema: SCHEMA,
                    at,
                    number: Some(number),
                    cause,
                    kind: server.config.kind,
                    game: server.config.game.clone(),
                    level_name: worlds.level_name.clone(),
                    unclean: !clean,
                    worlds: worlds.folders.clone(),
                    all_read: previous.map_or(at, |list| list.all_read),
                    new_bytes: 0,
                    dirs,
                    files,
                };
                // Such a list would be refused when it is read, the whole backup with it.
                if let Some(name) = list.unsound() {
                    return Err(Error::NameUnkept(name.to_string()));
                }
                if let Some(name) = list.clashing() {
                    return Err(Error::NamesAlike(name.to_string()));
                }
                list.new_bytes = writer.new_bytes(&list.pieces().collect());
                reached(Moment::ListUnwritten);
                let staged = stage(&path, &list.to_bytes(&path)?).map_err(|error| match error {
                    Error::Io { path, source } => unwritten(&path, source),
                    error => error,
                })?;
                let written = staged.as_file().try_clone();
                let written = written.map_err(|error| unwritten(&path, error))?;
                reached(Moment::ListUnnamed);
                reader.check()?;
                Ok((list, staged, written))
            });
        let changed = std::mem::take(&mut *locked(&reader.changed));
        let (list, staged, written) = match staged {
            Ok(staged) => staged,
            Err(error) => {
                writer.take_back();
                return Err(error);
            }
        };
        // Nothing is taken back from here on: the list may be there even if this
        // fails, such as on a share that went away.
        persist(staged, &path).map_err(|error| unwritten(&path, error))?;
        // Old backups may be deleted once this one is there, so its name has to be on
        // the disk too.
        settle(&written).map_err(Error::BackupUnsettled)?;
        Ok(Made {
            info: list.head(id).info(false),
            changed_while_read: changed.into_iter().collect(),
        })
    }

    /// The automatic backups, and what they take with what is left of unfinished
    /// ones.
    pub fn auto_listing(&self) -> Result<Listing> {
        let lists = self.scan(|_, _| {})?;
        let mut backups: Vec<BackupInfo> = lists
            .readable
            .iter()
            .map(|head| head.info(self.is_kept(&head.id)))
            .collect();
        backups.sort_by(|a, b| (b.at, order(&b.id)).cmp(&(a.at, order(&a.id))));
        let found = pieces::look(&self.pieces_dir())?;
        let pieces = found.pieces.iter().map(|piece| piece.bytes);
        let unfinished = found.unfinished.iter().map(|(_, bytes)| bytes);
        Ok(Listing {
            backups,
            bytes: pieces.chain(unfinished.copied()).chain([lists.bytes]).sum(),
            unreadable: lists.unreadable,
        })
    }

    /// Every backup with all its pieces, which is much of a large world: for
    /// those who look at few. `None` while a list cannot be read.
    pub fn weigh(&self) -> Result<Option<Vec<Weighed>>> {
        let bytes: HashMap<PieceId, u64> = pieces::look(&self.pieces_dir())?
            .pieces
            .into_iter()
            .map(|piece| (piece.id, piece.bytes))
            .collect();
        let mut all = Vec::new();
        let lists = self.scan(|head, list| {
            let pieces: HashSet<PieceId> = list.pieces().collect();
            all.push(Weighed {
                pieces: pieces
                    .into_iter()
                    .map(|piece| (piece, bytes.get(&piece).copied().unwrap_or(0)))
                    .collect(),
                ..head.weighed(self.is_kept(&head.id))
            });
        })?;
        Ok((lists.unreadable == 0).then_some(all))
    }

    /// Those whose list can be read, without their pieces: for what is decided by
    /// their age alone. The last of those that were made before a backup was put
    /// back counts as kept, as in `weight`: it stays however old it is.
    pub fn weigh_readable(&self) -> Result<Vec<Weighed>> {
        let heads = self.scan(|_, _| {})?.readable;
        let weighed = heads
            .iter()
            .map(|head| head.weighed(self.is_kept(&head.id)));
        let mut all: Vec<Weighed> = weighed.collect();
        let is_before = |at: &usize| heads[*at].cause == Cause::BeforeRestore;
        let before_restore: Vec<usize> = (0..all.len()).filter(is_before).collect();
        for at in last_before_restore(&all, &before_restore) {
            all[at].kept = true;
        }
        Ok(all)
    }

    /// What a limit of the room decides by. `None` while a list cannot be read:
    /// deleting would free nothing then, as `sweep` says, so backups would be lost
    /// for nothing.
    ///
    /// The last of those that were made before a backup was put back counts as
    /// kept: the one with the highest number and the one with the latest time, as
    /// either may be it. Those `without` count as gone. With `next`, one more is
    /// counted that is made then and has nothing new.
    ///
    /// The lists are read one at a time, and of each piece only who uses it last
    /// is kept: a large world has very many in each of its lists.
    pub fn weight(
        &self,
        without: &HashSet<String>,
        next: Option<SystemTime>,
    ) -> Result<Option<Weight>> {
        let found = pieces::look(&self.pieces_dir())?.pieces.into_iter();
        let mut uses: HashMap<PieceId, Use> = found
            .map(|piece| (piece.id, Use::of(piece.bytes)))
            .collect();
        let mut all: Vec<Weighed> = Vec::new();
        let (mut marked, mut before_restore) = (Vec::new(), Vec::new());
        let lists = self.scan(|head, list| {
            if without.contains(&head.id) {
                return;
            }
            let (kept, at) = (self.is_kept(&head.id), all.len());
            all.push(head.weighed(kept));
            marked.push(kept);
            if head.cause == Cause::BeforeRestore {
                before_restore.push(at);
            }
            for piece in list.pieces() {
                let piece = uses.entry(piece).or_insert(Use::of(0));
                piece.stays |= kept;
                let is_later = |last: usize| later(&all[at]) > later(&all[last]);
                if piece.last.is_none_or(is_later) {
                    piece.last = Some(at);
                }
            }
        })?;
        if lists.unreadable > 0 {
            return Ok(None);
        }
        for at in last_before_restore(&all, &before_restore) {
            all[at].kept = true;
        }
        // The pieces of those that stay for another reason than their mark are
        // not known to stay yet: these few are read once more. The one that is
        // made next has the pieces of the last.
        let last_made = (0..all.len()).max_by_key(|at| super::keep::made(&all[*at]));
        let lists = all.len();
        if let (Some(now), Some(last)) = (next, last_made) {
            all.push(Weighed {
                id: String::new(),
                at: now,
                number: Some(
                    all[last]
                        .number
                        .map_or(1, |number| number.saturating_add(1)),
                ),
                kept: false,
                clean: all[last].clean,
                pieces: Vec::new(),
            });
        }
        let may_go = removable(&all);
        let place_of = |id: &str| may_go.iter().position(|backup| backup.id == id);
        let places: Vec<Option<usize>> = all.iter().map(|backup| place_of(&backup.id)).collect();
        for at in 0..lists {
            let is_copied = next.is_some() && last_made == Some(at);
            if (places[at].is_some() || marked[at]) && !is_copied {
                continue;
            }
            for piece in self.read(&all[at].id)?.pieces() {
                if let Some(piece) = uses.get_mut(&piece) {
                    piece.stays = true;
                }
            }
        }
        let mut frees = vec![0; may_go.len()];
        let mut bytes = 0;
        for piece in uses.values() {
            let Some(last) = piece.last else {
                continue;
            };
            bytes += piece.bytes;
            if let (false, Some(place)) = (piece.stays, places[last]) {
                frees[place] += piece.bytes;
            }
        }
        Ok(Some(Weight {
            bytes,
            latest: all[..lists].iter().map(|backup| backup.at).max(),
            may_go: may_go
                .into_iter()
                .zip(frees)
                .map(|(backup, frees)| MayGo {
                    id: backup.id.clone(),
                    at: backup.at,
                    frees,
                })
                .collect(),
        }))
    }

    /// What is in an automatic backup. This `Home` is to be kept while it is used,
    /// and nothing is to be deleted meanwhile.
    pub fn auto_contents(&self, id: &str) -> Result<Box<dyn Contents>> {
        let list = read_list(&self.existing(id)?, id)?;
        if let Some(name) = list.clashing() {
            return Err(Error::BackupDamaged(name.to_string()));
        }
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
            kind: list.kind,
            entries,
            pieces,
        }))
    }

    /// Deletes one automatic backup, unless it is to be kept. What only it used
    /// stays until `sweep`, which is worth calling once after all that are to go.
    pub fn delete_auto(&self, id: &str) -> Result<()> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        let path = self.existing(id)?;
        if self.is_kept(id) {
            return Err(Error::BackupKept);
        }
        std::fs::remove_file(&path).map_err(|error| failed(&path, error))
    }

    pub fn keep_auto(&self, id: &str, kept: bool) -> Result<()> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        self.existing(id)?;
        let mark = self.mark_path(id);
        match std::fs::symlink_metadata(&mark) {
            Ok(meta) if !keep_marker(&meta) => return Err(Error::BackupDamaged(name_of(&mark))),
            Ok(_) if kept => return Ok(()),
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(failed(&mark, error)),
            _ => {}
        }
        if kept {
            return write_atomic(&mark, b"");
        }
        match std::fs::remove_file(&mark) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(&mark, error)),
            _ => Ok(()),
        }
    }

    /// Removes the pieces that no list uses and what unfinished backups left.
    /// Returns how many bytes that freed. While a list cannot be read, something
    /// unknown is among them, or all are gone with their folder, nobody knows what is
    /// used, and of the automatic backups nothing is removed.
    pub fn sweep(&self) -> Result<u64> {
        let _changing = self.change();
        // The pieces are tidied whatever is wrong with the folder of the whole ones.
        let mut freed = self.remove_unfinished_whole().unwrap_or_else(|_| {
            tracing::warn!("cannot tidy the folder of the whole backups");
            0
        });
        let _held = self.hold_auto()?;
        let mut used: HashSet<PieceId> = HashSet::new();
        let lists = self.scan(|_, list| used.extend(list.pieces()))?;
        if lists.unreadable > 0 || !self.lists_dir().is_dir() {
            return Ok(freed);
        }
        let found = pieces::look(&self.pieces_dir())?;
        let unused = found
            .pieces
            .into_iter()
            .filter(|piece| !used.contains(&piece.id));
        let to_go: Vec<(PathBuf, u64)> = unused
            .map(|piece| (piece.path, piece.bytes))
            .chain(found.unfinished)
            .chain(lists.unfinished)
            .collect();
        let sizes: HashMap<&Path, u64> = to_go
            .iter()
            .map(|(path, bytes)| (path.as_path(), *bytes))
            .collect();
        // Each in its folder, which is held while they go.
        remove_held(to_go.iter().map(|(path, _)| path.clone()), |path, gone| {
            match gone {
                true => freed += sizes.get(path).copied().unwrap_or(0),
                // It goes the next time. The rest need not wait for it.
                false => {
                    let name = name_of(path);
                    tracing::warn!(file = %name, "cannot remove an unused piece");
                }
            }
            reached(Moment::PieceDeleted);
        });
        Ok(freed)
    }

    pub(super) fn change(&self) -> MutexGuard<'_, ()> {
        locked(&self.changing)
    }

    /// Holds `auto` and the folders of the lists and of the pieces, as far as
    /// they are there, so that they stay the plain folders they are while
    /// something is written or deleted in them. `None` without `auto`.
    pub(super) fn hold_auto(&self) -> Result<Option<Vec<File>>> {
        let Some(auto) = hold_folder(&self.auto())? else {
            return Ok(None);
        };
        let mut held = vec![auto];
        for folder in [self.lists_dir(), self.pieces_dir()] {
            held.extend(hold_folder(&folder)?);
        }
        Ok(Some(held))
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
        match std::fs::symlink_metadata(self.mark_path(id)) {
            Ok(meta) => keep_marker(&meta),
            Err(error) => error.kind() != ErrorKind::NotFound,
        }
    }

    /// The path of the list with this id, which comes from outside.
    fn existing(&self, id: &str) -> Result<PathBuf> {
        let unknown = || Error::UnknownBackup(id.to_string());
        if !is_file_name(id) {
            return Err(unknown());
        }
        self.refuse_links()?;
        let mut matching = pieces::entries(&self.lists_dir())?
            .into_iter()
            .map(|(path, _)| path)
            .filter(|path| {
                matches!(Named::of(path.file_name().unwrap_or_default()), Named::List(name) if name == id)
            });
        let path = matching.next().ok_or_else(unknown)?;
        if matching.next().is_some() {
            return Err(Error::BackupDamaged(id.to_string()));
        }
        Ok(path)
    }

    /// Fails if a folder of the store is a link.
    fn refuse_links(&self) -> Result<()> {
        let folders = [self.auto(), self.lists_dir(), self.pieces_dir()];
        folders.iter().try_for_each(|folder| refuse_link(folder))
    }

    /// The list with this id, which is one of those that are there.
    fn read(&self, id: &str) -> Result<List> {
        read_list(&self.existing(id)?, id)
    }

    /// Looks at all lists, one at a time: `each` is given every one that can be
    /// read, and only its head stays.
    fn scan(&self, mut each: impl FnMut(&Head, &List)) -> Result<Lists> {
        self.refuse_links()?;
        let mut lists = Lists::default();
        let mut paths = HashMap::<String, Vec<PathBuf>>::new();
        for (path, bytes) in pieces::entries(&self.lists_dir())? {
            lists.bytes += bytes;
            match Named::of(path.file_name().unwrap_or_default()) {
                Named::List(id) => {
                    lists.ids.push(id.clone());
                    paths.entry(id).or_default().push(path);
                }
                Named::Mark(id) => {
                    lists.ids.push(id);
                    if bytes != 0
                        || !std::fs::symlink_metadata(&path).is_ok_and(|meta| keep_marker(&meta))
                    {
                        lists.unreadable += 1;
                    }
                }
                Named::Unfinished => lists.unfinished.push((path, bytes)),
                Named::Unknown => lists.unreadable += 1,
            }
        }
        for (id, paths) in paths {
            // A row is addressed by its ID, which cannot distinguish these paths.
            let [path] = paths.as_slice() else {
                lists.unreadable += paths.len();
                continue;
            };
            match read_list(path, &id) {
                Ok(list) => {
                    let head = list.head(id);
                    each(&head, &list);
                    lists.readable.push(head);
                }
                Err(_) => lists.unreadable += 1,
            }
        }
        Ok(lists)
    }
}

/// Which of `all` is the last of those at `before_restore`, which were made
/// before a backup was put back: the one with the highest number and the one
/// with the latest time, as either may be it.
fn last_before_restore(all: &[Weighed], before_restore: &[usize]) -> Vec<usize> {
    let by_number = |at: &&usize| (all[**at].number, later(&all[**at]));
    let spared = [
        before_restore.iter().max_by_key(by_number),
        before_restore.iter().max_by_key(|at| later(&all[**at])),
    ];
    spared.into_iter().flatten().copied().collect()
}

/// Who uses a piece.
struct Use {
    /// What it takes on the disk.
    bytes: u64,
    /// The latest of the backups that use it, by its place among those that
    /// were looked at.
    last: Option<usize>,
    /// Whether a backup uses it that stays.
    stays: bool,
}

impl Use {
    fn of(bytes: u64) -> Use {
        Use {
            bytes,
            last: None,
            stays: false,
        }
    }
}

/// What backups are sorted by, the oldest first, as `keep` does.
fn later(backup: &Weighed) -> (SystemTime, (usize, &str)) {
    (backup.at, order(&backup.id))
}

/// An id for a backup of this moment, with a number above those of the others, so
/// that it is the newest of them. A mark counts too: it would keep this one.
fn free_id(at: u64, ids: &[String]) -> Result<String> {
    let moment = format!("{at:013}-");
    let numbers = ids
        .iter()
        .filter_map(|id| id.strip_prefix(&moment)?.parse().ok());
    let last: u64 = numbers.max().unwrap_or(0);
    let number = last.checked_add(1).ok_or_else(|| Error::Exists {
        name: format!("{moment}{last}"),
    })?;
    Ok(format!("{moment}{number}"))
}

/// Whether an empty file that is no link is at `path`, as a mark is.
pub(super) fn is_mark(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| keep_marker(&meta))
}

/// All of the list at `path` as it is on the disk, to be written somewhere else:
/// no more than a list is, and only what is one. `name` is its file's.
pub(super) fn list_to_move(path: &Path, name: &str) -> Result<Vec<u8>> {
    list_within(path, name, MAX_LIST)
}

fn list_within(path: &Path, name: &str, limit: u64) -> Result<Vec<u8>> {
    let damaged = || Error::BackupDamaged(name.to_string());
    let bytes = match pieces::read_within(path, limit) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::FileTooLarge => return Err(damaged()),
        Err(error) => return Err(failed(path, error)),
    };
    List::from_bytes(&bytes).map(|_| bytes).ok_or_else(damaged)
}

fn read_list(path: &Path, id: &str) -> Result<List> {
    read_list_within(path, id, MAX_LIST)
}

/// A file of more than `limit` bytes is no list of ours and is not read into
/// memory: it counts as one that cannot be read.
fn read_list_within(path: &Path, id: &str, limit: u64) -> Result<List> {
    let damaged = || Error::BackupDamaged(format!("{id}.json"));
    let bytes = match pieces::read_within(path, limit) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::FileTooLarge => return Err(damaged()),
        Err(error) => return Err(failed(path, error)),
    };
    List::from_bytes(&bytes).ok_or_else(damaged)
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

fn keep_marker(meta: &Metadata) -> bool {
    meta.is_file() && meta.len() == 0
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
pub(crate) fn from_ticks(ticks: u64) -> SystemTime {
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
pub(crate) enum Untaken {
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
        let mut dirs = Vec::new();
        let mut files: BTreeMap<String, Listed> = BTreeMap::new();
        let still_gone = gather(self.root, folders, |mut walked| {
            // Only what is there now stays, and what was read of it if that is still
            // what it is.
            dirs = std::mem::take(&mut walked.dirs);
            let mut before = std::mem::take(&mut files);
            walked.files.retain(|(path, now)| {
                let at = world::path_of(self.root, path);
                match before.remove(path) {
                    Some(file) if is_as_read(&at, *now, file.seen()) => {
                        files.insert(path.clone(), file);
                        false
                    }
                    _ => true,
                }
            });
            if walked.files.is_empty() {
                return Ok((false, Vec::new()));
            }
            self.meter
                .expect(walked.files.iter().map(|(_, seen)| seen.size).sum());
            let (read, gone) = self.read_files(&walked.files)?;
            files.extend(read.into_iter().map(|file| (file.path.clone(), file)));
            Ok((true, gone))
        })?;
        if let Some(name) = still_gone.into_iter().next() {
            return Err(Error::WorldChanging(name));
        }
        self.meter.finish();
        self.check()?;
        dirs.sort_unstable();
        Ok((dirs, files.into_values().collect()))
    }

    /// Reads `files` with several threads. Also returns those that were gone.
    fn read_files(&self, files: &[(String, Seen)]) -> Result<(Vec<Listed>, Vec<String>)> {
        let next = AtomicUsize::new(0);
        let work = || {
            give_way();
            let mut packer = Packer::new();
            let mut buffer = vec![0; PIECE];
            let (mut read, mut gone) = (Vec::new(), Vec::new());
            while let Some((path, _)) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                match self.read_file(path, &mut packer, &mut buffer) {
                    Ok(Some(file)) => read.push(file),
                    Ok(None) => gone.push(path.clone()),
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
        let mut gone = Vec::new();
        for (some, missing) in done {
            read.extend(some);
            gone.extend(missing);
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
///
/// `found` is given all that is there each time. It forgets what it took before and
/// is not there any more, tells whether anything was new, and names the files that
/// were gone. So what it has in the end can all be there together.
///
/// Returns what was still going away when it looked the last time, which is for
/// the caller to fail for or to go without.
pub(crate) fn gather(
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
            // Otherwise new ones come faster than they are read. What was there at
            // the last look is taken.
            return Ok(gone);
        }
        if !gone.is_empty() {
            std::thread::sleep(PAUSE);
        }
    }
    Ok(Vec::new())
}

/// Whether the file at `path`, which its folder has as `now`, is still the one that
/// was `read`. The folder may have it as it was before, so if they differ the file
/// itself is asked.
pub(crate) fn is_as_read(path: &Path, now: Seen, read: Seen) -> bool {
    now == read
        || open(path)
            .and_then(|file| stamp_of(&file))
            .is_ok_and(|stamp| stamp.file == Some((read.size, read.modified)))
}

/// Has `once` take the file `path`, which is at `at`, until it does not change
/// meanwhile, and tells `changed` of each time it did. `None` if it is gone.
pub(crate) fn take<T>(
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
pub(crate) fn open(path: &Path) -> io::Result<File> {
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
pub(crate) fn fill(file: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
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
pub(crate) struct Meter<'a> {
    on: &'a (dyn Fn(u64, u64) + Sync),
    /// What is done and what there is.
    bytes: Mutex<(u64, u64)>,
}

impl<'a> Meter<'a> {
    pub(crate) fn new(on: &'a (dyn Fn(u64, u64) + Sync)) -> Meter<'a> {
        Meter {
            on,
            bytes: Mutex::default(),
        }
    }

    pub(crate) fn expect(&self, more: u64) {
        locked(&self.bytes).1 += more;
    }

    pub(crate) fn add(&self, more: u64) {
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
    kind: ServerKind,
    entries: Vec<Entry>,
    /// The pieces of each entry.
    pieces: Vec<Vec<PieceId>>,
}

impl Contents for AutoContents {
    fn worlds(&self) -> &[String] {
        &self.worlds
    }

    fn kind(&self) -> Option<ServerKind> {
        Some(self.kind)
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

#[cfg(test)]
impl Home {
    /// Writes the list of a backup that was never made, of files of this many
    /// whole pieces each, and returns its id. For measuring only.
    pub(super) fn make_up(
        &self,
        at: SystemTime,
        number: u64,
        files: Vec<(String, Vec<PieceId>)>,
    ) -> String {
        for folder in [self.auto(), self.lists_dir(), self.pieces_dir()] {
            make_folder(&folder).unwrap();
        }
        let at = to_millis(at);
        let id = format!("{at:013}-1");
        let list = List {
            schema: SCHEMA,
            at,
            number: Some(number),
            cause: Cause::Every { minutes: 180 },
            kind: ServerKind::Paper,
            game: "26.4.1".to_string(),
            level_name: "world".to_string(),
            unclean: false,
            worlds: vec!["world".to_string()],
            all_read: at,
            new_bytes: 0,
            dirs: vec!["world".to_string(), "world/region".to_string()],
            files: files
                .into_iter()
                .map(|(path, pieces)| Listed {
                    path,
                    size: (pieces.len() * PIECE) as u64,
                    modified: 1,
                    recent: false,
                    pieces,
                })
                .collect(),
        };
        let path = self.list_path(&id);
        std::fs::write(&path, list.to_bytes(&path).unwrap()).unwrap();
        id
    }

    /// Puts a file of two bytes where the piece `id` would be.
    pub(super) fn make_up_piece(&self, id: PieceId) {
        let name = id.to_string();
        let folder = self.pieces_dir().join(&name[..2]);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(name), [0, 0]).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{JavaChoice, LaunchSpec, ServerConfig};

    #[test]
    fn a_list_that_may_not_be_on_the_disk_is_no_success_and_stays() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server {
            dir: dir.path().join("server"),
            config: ServerConfig {
                schema: 1,
                id: "a".to_string(),
                name: "oak".to_string(),
                kind: ServerKind::Paper,
                loader: None,
                game: "26.4.1".to_string(),
                build: String::new(),
                java: JavaChoice::Auto,
                java_major: 25,
                memory_mb: 1024,
                jvm_args: String::new(),
                launch: LaunchSpec::Jar {
                    file: "server.jar".to_string(),
                },
                color: 0,
                settings_ready: true,
            },
        };
        let world = server.dir.join("world");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), "level").unwrap();
        let home = Home::create(&dir.path().join("backups"), &server).unwrap();
        let worlds = world::find(&server.dir, "world").unwrap();
        let progress = Progress {
            on: &|_, _| {},
            cancel: &CancellationToken::new(),
        };
        let at = SystemTime::now();
        let unsettled = |_: &File| Err(ErrorKind::Other.into());
        let made = home.back_up_with(
            &server,
            &worlds,
            (Cause::Manual, true),
            at,
            &progress,
            unsettled,
        );
        assert!(matches!(made, Err(Error::BackupUnsettled(_))));

        // It is most likely whole, so nothing that it uses is taken back.
        assert_eq!(home.sweep().unwrap(), 0);
        let listed = home.auto_listing().unwrap().backups;
        assert_eq!(listed.len(), 1);
        // One that is longer than a list may be is not read, as one that is damaged.
        let id = &listed[0].id;
        let path = home.list_path(id);
        let length = std::fs::metadata(&path).unwrap().len();
        assert!(read_list_within(&path, id, length).is_ok());
        assert!(list_within(&path, "a.json", length).is_ok());
        let unmoved = list_within(&path, "a.json", length - 1);
        assert!(matches!(unmoved, Err(Error::BackupDamaged(_))));
        let refused = read_list_within(&path, id, length - 1).map(drop);
        assert!(
            matches!(&refused, Err(Error::BackupDamaged(name)) if *name == format!("{id}.json")),
            "{refused:?}"
        );
        let mut contents = home.auto_contents(&listed[0].id).unwrap();
        let mut bytes = Vec::new();
        contents.copy(1, &mut bytes).unwrap();
        assert_eq!(bytes, b"level");
    }
}
