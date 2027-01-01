//! The automatic backups: each a list of files, which are made of pieces that all
//! the lists share. So any of them can be deleted, and the others stay whole.
//!
//! A list appears last, when all its pieces are on the disk. Whenever the program
//! ends, what is there is whole backups and perhaps pieces that no list uses.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::keep::{Age, MayGo, Weighed, Weight, proof_of, removable};
use super::look::Notes;
use super::moment::{Moment, reached};
use super::pieces::{
    self, PIECE, Packer, PieceFile, Tells, Trust, Uses, Writer, hold_folder, is_unfinished,
    make_folder, refuse_link, remove_held, unwritten,
};
use super::place::BadPlace;
use super::place::Home;
use super::room::Room;
use super::world::{self, Seen, Walked, Worlds, is_below};
use super::{BackupInfo, Cause, Contents, Entry, EntryKind, Listing, PieceId, Progress};
use crate::config::world_path;
use crate::files::handles::{
    self, Marks, failed, identity, is_link, marks_at, marks_of, open_plain, open_to_delete,
    stamp_of,
};
use crate::http::{hex, write_error_to_error};
use crate::java::Places;
use crate::model::{Server, ServerKind};
use crate::paths::{is_file_name, is_stored_name};
use crate::store::{persist, stage, write_atomic};
use crate::together::{each, give_way};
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
pub(super) const THREADS: usize = 4;

/// A file that may be written through a map, which none of its marks tell, is read
/// again each time up to this size.
const MAPPED: u64 = 64 << 20;
/// Whoever writes a file through a map lays it out in pages of this size.
const PAGE: u64 = 4096;

/// From 1601, which Windows counts from, to 1970.
const EPOCH_SECONDS: u64 = 11_644_473_600;
/// The latest time that Windows has, in milliseconds since 1970.
pub(super) const MAX_MILLIS: u64 = i64::MAX as u64 / 10_000 - EPOCH_SECONDS * 1000;

/// The longest a list is written, and read: that of a world of more than 800 GB.
/// A larger file with the name of a list is not read into memory.
pub(super) const MAX_LIST: u64 = 256 << 20;

/// What the file of a list is around the list itself: its hash comes first.
const START: &[u8] = br#"{"sha256":""#;
const MIDDLE: &[u8] = br#"","list":"#;
const END: &[u8] = b"}";

/// One backup, as it is on the disk.
#[derive(Serialize, Deserialize)]
pub(super) struct List {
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
    /// The drive that the numbers of the files are of. Without it they tell nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    drive: Option<u32>,
    /// The hash its file began with when it was read, which tells it from any
    /// other list. Empty of one that was not read.
    #[serde(skip)]
    pub(super) hash: String,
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
    /// As [`Marks`] has them. 0 in the lists of versions that did not write them down,
    /// and those pass over them.
    #[serde(default, skip_serializing_if = "is_none")]
    number: u64,
    #[serde(default, skip_serializing_if = "is_none")]
    changed: u64,
    /// The hash of its [`ends`], for one of which its marks do not tell enough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ends: Option<PieceId>,
    pieces: Vec<PieceId>,
}

fn is_none(mark: &u64) -> bool {
    *mark == 0
}

impl Listed {
    fn marks(&self) -> Marks {
        Marks {
            size: self.size,
            modified: self.modified,
            number: self.number,
            changed: self.changed,
        }
    }
}

/// Whether both are known and the same: only then the numbers of the files can be
/// compared.
fn is_same_drive(listed: Option<u32>, now: Option<u32>) -> bool {
    now.is_some() && listed == now
}

/// Whether what is written to a file after `now` shows in its marks, which are
/// `marks` now. Not if it was changed just before, as the time goes in steps, nor by a
/// time that is yet to come: the clock was put back, and may have been before the last
/// writes too. Nor on a drive that does not have them all.
fn do_tell(marks: &Marks, now: SystemTime) -> bool {
    let long_ago = to_ticks(now).saturating_sub(RECENT.as_nanos() as u64 / 100);
    marks.number != 0
        && marks.changed != 0
        && marks.changed <= long_ago
        && marks.modified <= long_ago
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

    pub(super) fn pieces(&self) -> impl Iterator<Item = PieceId> {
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
            new_bytes: self.new_bytes,
            whole_bytes: self.whole_bytes(),
            hash: self.hash.clone(),
        }
    }

    pub(super) fn age(&self) -> Age {
        (self.number, from_millis(self.at))
    }

    /// What its file is to hold, whose hash this then has.
    fn sealed(&mut self, path: &Path) -> Result<Vec<u8>> {
        let body = serde_json::to_vec(self).map_err(|source| Error::Json {
            path: path.to_path_buf(),
            source,
        })?;
        let hash = hex(&Sha256::digest(&body));
        let bytes = [START, hash.as_bytes(), MIDDLE, &body, END].concat();
        self.hash = hash;
        // Such a list would not be read again, the whole backup with it.
        if bytes.len() as u64 > MAX_LIST {
            return Err(failed(path, ErrorKind::FileTooLarge.into()));
        }
        Ok(bytes)
    }

    /// `None` unless it is just what `to_bytes` made, of this version of the app.
    pub(super) fn from_bytes(bytes: &[u8]) -> Option<List> {
        match List::read(bytes) {
            Readable::Whole(list) => Some(*list),
            Readable::Damaged | Readable::Unknown => None,
        }
    }

    /// Tells one that is damaged from one of another version of the app.
    pub(super) fn read(bytes: &[u8]) -> Readable {
        let split = |bytes: &'_ [u8]| -> Option<(String, std::ops::Range<usize>)> {
            let (hash, rest) = bytes.strip_prefix(START)?.split_at_checked(64)?;
            let body = rest.strip_prefix(MIDDLE)?.strip_suffix(END)?;
            let hash = String::from_utf8_lossy(hash).into_owned();
            let from = START.len() + 64 + MIDDLE.len();
            (hex(&Sha256::digest(body)) == hash).then_some((hash, from..from + body.len()))
        };
        let Some((hash, body)) = split(bytes) else {
            return Readable::Damaged;
        };
        match List::parsed(&bytes[body], hash) {
            Some(list) => Readable::Whole(Box::new(list)),
            None => Readable::Unknown,
        }
    }

    fn parsed(body: &[u8], hash: String) -> Option<List> {
        let mut list: List = serde_json::from_slice(body).ok()?;
        list.hash = hash;
        let sound = list.schema == SCHEMA && list.at <= MAX_MILLIS && list.unsound().is_none();
        sound.then_some(list)
    }
}

/// What the file of a list holds.
pub(super) enum Readable {
    Whole(Box<List>),
    /// Not what was written into it.
    Damaged,
    /// Just what was written, but not by a version that this one understands.
    Unknown,
}

/// What is kept of a list that was read: all but its files, which can be very
/// many.
pub(super) struct Head {
    pub(super) id: String,
    pub(super) at: u64,
    pub(super) number: Option<u64>,
    pub(super) unclean: bool,
    pub(super) cause: Cause,
    kind: ServerKind,
    game: String,
    new_bytes: u64,
    whole_bytes: u64,
    /// As `List::hash`.
    pub(super) hash: String,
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
            stamp: self.hash.clone(),
        }
    }

    fn weighed(&self, kept: bool, notes: &Notes) -> Weighed {
        let looked = notes.has(self);
        Weighed {
            id: self.id.clone(),
            at: from_millis(self.at),
            number: self.number,
            kept,
            clean: !self.unclean,
            looked,
            damaged: !looked && notes.is_told(self),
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
    /// The hash of its list.
    pub(super) hash: String,
}

/// What is in the folder of the lists.
#[derive(Default)]
pub(super) struct Lists {
    readable: Vec<Head>,
    /// Lists that cannot be read, and all that is not known here: it may be a list
    /// that something renamed, whose pieces are still wanted.
    unreadable: usize,
    /// The ids of those among them that are named as lists.
    pub(super) unread: Vec<Unread>,
    /// Files that never got their name, with their sizes.
    unfinished: Vec<(PathBuf, u64)>,
    /// The ids that are taken, also by a mark that is left alone.
    ids: Vec<String>,
    /// What all of it takes.
    bytes: u64,
}

/// A list that cannot be read.
pub(super) struct Unread {
    pub(super) id: String,
    /// Something held it, or the drive did not give it: that may pass.
    is_held: bool,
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
    /// Nothing can be read from this list. It is taken along as it is.
    pub(super) is_damaged: bool,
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
            let mut is_damaged = false;
            let (name, is_mark) = match Named::of(file_name) {
                Named::List(id) => {
                    if !readable.iter().any(|head| head.id == id) {
                        let bytes = pieces::read_within(&source, MAX_LIST);
                        let read = bytes.map(|bytes| List::read(&bytes));
                        is_damaged = matches!(read, Ok(Readable::Damaged));
                        if !is_damaged {
                            return Err(damaged());
                        }
                    }
                    (format!("{id}.json"), false)
                }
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
                is_damaged,
            });
        }
        Ok(found)
    }

    /// Makes an automatic backup of `worlds`, as `world::find` gives them.
    ///
    /// The caller has stopped the server from saving, or keeps it from starting.
    /// The files are read by threads that let the game go first. If it fails, no list is
    /// left, and what it had stored goes with all that no list uses. But after
    /// [`Error::BackupUnsettled`] it is there and may not outlast a power cut: no older
    /// one is to go for it.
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
        self.back_up_with(
            server,
            worlds,
            (cause, true),
            &Room::default(),
            at,
            p,
            File::sync_all,
        )
    }

    /// `clean`: the server runs or has ended in order.
    ///
    /// What `room` does not have is not written. While one of the backups is in doubt,
    /// nothing of any is taken over that was not read from the drive before.
    ///
    /// `settle` puts the list on the disk once it has its name, so that a test can
    /// have that fail.
    #[expect(clippy::too_many_arguments, reason = "all of it is one backup")]
    pub(super) fn back_up_with(
        &self,
        server: &Server,
        worlds: &Worlds,
        cause: (Cause, bool),
        room: &Room,
        at: SystemTime,
        p: &Progress,
        settle: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<Made> {
        let made = self.back_up_once(server, worlds, cause, room, at, p, settle);
        if made.is_err() && self.sweep().is_err() {
            tracing::warn!("cannot tidy what a backup left that came to nothing");
        }
        made
    }

    #[expect(clippy::too_many_arguments, reason = "all of it is one backup")]
    fn back_up_once(
        &self,
        server: &Server,
        worlds: &Worlds,
        (cause, clean): (Cause, bool),
        room: &Room,
        at: SystemTime,
        p: &Progress,
        settle: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<Made> {
        let _changing = self.change();
        let (begun, in_doubt) = {
            let mut notes = self.noted();
            (notes.next(), notes.is_in_doubt())
        };
        for folder in [self.auto(), self.lists_dir(), self.pieces_dir()] {
            make_folder(&folder)?;
        }
        let _held = self
            .hold_auto()?
            .ok_or(Error::BackupPlace(BadPlace::Missing))?;
        let root = world::resolved(&server.dir)?;
        // What cannot be told now has every file read.
        let drive = identity(&root).ok().map(|(drive, ..)| drive);
        let main = world::folder_at(&root, &worlds.level_name)?.ok_or(Error::NoWorld)?;
        if world::loads_programs(&main) {
            return Err(Error::WorldLoadsPrograms(main));
        }
        let at = to_millis(at);
        let mut used = HashSet::new();
        // The latest of the lists, with its files: only this one is held with them,
        // out of the one reading of all, in which each that is later takes the
        // place of the one before.
        let mut latest: Option<(String, List)> = None;
        // What is there goes for a backup that is put back, so this one is the
        // only copy of it: all is read anew, and what is stored of it too.
        let keeps_one = cause != Cause::BeforeRestore;
        let Lists {
            readable: heads,
            ids,
            unreadable,
            unread,
            ..
        } = self.scan(|head, list| {
            used.extend(list.pieces());
            let is_later =
                |(id, other): &(String, List)| (list.at, order(&head.id)) > (other.at, order(id));
            // One from later than now, by a clock that was wrong, would stay the
            // previous one for good.
            if keeps_one && list.at <= at && latest.as_ref().is_none_or(is_later) {
                latest = Some((head.id.clone(), list));
            }
        })?;
        let id = free_id(at, &ids)?;
        let path = self.list_path(&id);
        let previous = latest.map(|(_, list)| list).filter(|list| {
            let passed = at.checked_sub(list.all_read).map(Duration::from_millis);
            !in_doubt && passed.is_some_and(|passed| passed < LOOK_AGAIN)
        });
        let previous = previous.as_ref();
        let numbers = heads.iter().filter_map(|head| head.number);
        // A list that cannot be read now may have a number that none of the
        // others has. This one is made after it all the same, and has to be
        // above it once it can be read again.
        let step = NUMBER_LEAP.saturating_mul(unreadable as u64).max(1);
        let number = numbers.max().unwrap_or(0).saturating_add(step);
        let uses = Uses {
            pieces: used,
            misses_some: unread.iter().any(|one| one.is_held),
        };
        let trust = match previous {
            _ if in_doubt => Trust::Drive,
            None => Trust::Read,
            Some(_) => Trust::Used,
        };
        let tells = Tells {
            raise: &|| self.raise(),
            read: &|id| self.noted().was_read(&id.to_string()),
        };
        let writer = Writer::new(self.pieces_dir(), uses, trust, room, tells)?;
        let reader = Reader {
            root: &root,
            worlds: &worlds.folders,
            known: previous
                .iter()
                .filter(|list| is_same_drive(list.drive, drive))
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
                    drive,
                    hash: String::new(),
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
                let bytes = list.sealed(&path)?;
                let _taken = room.take(bytes.len() as u64);
                let _taken = _taken.map_err(|error| unwritten(&path, error))?;
                // As it is read from now on.
                let hash = bytes.get(START.len()..START.len() + 64);
                list.hash = String::from_utf8_lossy(hash.unwrap_or_default()).into_owned();
                let staged = stage(&path, &bytes).map_err(|error| match error {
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
                return Err(error);
            }
        };
        // Nothing is taken back from here on: the list may be there even if this
        // fails, such as on a share that went away.
        persist(staged, &path).map_err(|error| unwritten(&path, error))?;
        self.noted().made(&id, &list.hash, begun);
        // Old backups may be deleted once this one is there, so its name has to be on
        // the disk too.
        settle(&written).map_err(Error::BackupUnsettled)?;
        Ok(Made {
            hash: list.hash.clone(),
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
                ..head.weighed(self.is_kept(&head.id), &self.noted())
            });
        })?;
        Ok((lists.unreadable == 0 && !self.is_in_doubt()).then_some(all))
    }

    /// Those whose list can be read, without their pieces: for what is decided by
    /// their age alone. The last of those that were made before a backup was put
    /// back counts as kept, as in `weight`: it stays however old it is.
    pub fn weigh_readable(&self) -> Result<Vec<Weighed>> {
        let heads = self.scan(|_, _| {})?.readable;
        Ok(self.weigh_heads(&heads.iter().collect::<Vec<_>>()))
    }

    fn weigh_heads(&self, heads: &[&Head]) -> Vec<Weighed> {
        let weighed = heads
            .iter()
            .map(|head| head.weighed(self.is_kept(&head.id), &self.noted()));
        let mut all: Vec<Weighed> = weighed.collect();
        let is_before = |at: &usize| heads[*at].cause == Cause::BeforeRestore && !all[*at].damaged;
        let before_restore: Vec<usize> = (0..all.len()).filter(is_before).collect();
        for at in last_before_restore(&all, &before_restore) {
            all[at].kept = true;
        }
        all
    }

    /// What a limit of the room decides by. `None` while a list cannot be read:
    /// deleting would free nothing then, as `sweep` says, so backups would be lost
    /// for nothing.
    ///
    /// The last of those that were made before a backup was put back counts as
    /// kept: the one with the highest number and the one with the latest time, as
    /// either may be it. Those `without` count as gone. With `next`, one more is
    /// counted that is made then and has nothing new. Those of before the last one that
    /// was found whole in this run of the app count, with that next one all.
    ///
    /// The lists are read one at a time, and of each piece only who uses it last
    /// is kept: a large world has very many in each of its lists.
    pub fn weight(
        &self,
        without: &HashSet<String>,
        next: Option<SystemTime>,
    ) -> Result<Option<Weight>> {
        self.weight_as(without, next, next.is_some())
    }

    /// [`Home::weight`], `as_if` the one made last were found whole.
    pub(super) fn weight_as(
        &self,
        without: &HashSet<String>,
        next: Option<SystemTime>,
        as_if: bool,
    ) -> Result<Option<Weight>> {
        let proof = match as_if {
            true => Some((Some(u64::MAX), SystemTime::now())),
            false => self.proof(),
        };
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
            let weighed = head.weighed(kept, &self.noted());
            let (damaged, is_known) = (weighed.damaged, weighed.is_from_before(proof));
            all.push(weighed);
            marked.push(kept);
            if head.cause == Cause::BeforeRestore && !damaged {
                before_restore.push(at);
            }
            for piece in list.pieces() {
                let piece = uses.entry(piece).or_insert(Use::of(0));
                piece.stays |= kept || !is_known;
                // What only one takes that is not known to be whole yet is no reason
                // that another goes.
                if !is_known {
                    continue;
                }
                let is_later = |last: usize| later(&all[at]) > later(&all[last]);
                if piece.last.is_none_or(is_later) {
                    piece.last = Some(at);
                }
            }
        })?;
        if lists.unreadable > 0 || self.is_in_doubt() {
            return Ok(None);
        }
        for at in last_before_restore(&all, &before_restore) {
            all[at].kept = true;
        }
        // The pieces of those that stay for another reason than their mark are
        // not known to stay yet: these few are read once more. The one that is
        // made next has the pieces of the last.
        let sound = (0..all.len()).filter(|at| !all[*at].damaged);
        let last_made = sound.max_by_key(|at| super::keep::made(&all[*at]));
        if let (true, Some(last)) = (as_if, last_made) {
            all[last].looked = true;
        }
        let lists = all.len();
        let coming = next.and_then(|at| super::keep::next_after(&all, at));
        all.extend(coming);
        let may_go = removable(&all);
        let place_of = |id: &str| may_go.iter().position(|backup| backup.id == id);
        let places: Vec<Option<usize>> = all.iter().map(|backup| place_of(&backup.id)).collect();
        for at in 0..lists {
            let is_copied = next.is_some() && last_made == Some(at);
            if (places[at].is_some() || marked[at] || !all[at].is_from_before(proof)) && !is_copied
            {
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
        let mut noted = vec![(0, 0); entries.len()];
        for file in list.files {
            noted.push((file.number, file.changed));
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
            hash: list.hash,
            noted,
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
        std::fs::remove_file(&path).map_err(|error| failed(&path, error))?;
        self.noted().forget(id);
        Ok(())
    }

    /// Deletes the backup that was `made` just now and is not to be. Another one that came
    /// in its place stays.
    pub(super) fn discard_auto(&self, made: &BackupInfo) -> Result<()> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        let path = match self.existing(&made.id) {
            Err(Error::UnknownBackup(_)) => return Ok(()),
            path => path?,
        };
        // Read and deleted through this one handle: while it is open nobody else can write
        // to the file, rename it or put another in its place.
        let held = open_to_delete(&path)?;
        let read = held.try_clone().and_then(|file| {
            let is_link = is_link(&file.metadata()?);
            (!is_link)
                .then(|| pieces::read_open(file, MAX_LIST))
                .transpose()
        });
        let list = match read {
            Err(error) if error.kind() == ErrorKind::FileTooLarge => None,
            read => read.map_err(|error| failed(&path, error))?,
        };
        let list = list.and_then(|bytes| List::from_bytes(&bytes));
        if list.is_none_or(|list| list.hash != made.stamp) {
            return Ok(());
        }
        #[cfg(test)]
        drop(super::past::tests::fails(&path));
        if self.is_kept(&made.id) {
            return Err(Error::BackupKept);
        }
        handles::remove(held, &path)?;
        self.noted().forget(&made.id);
        Ok(())
    }

    /// Reads the lists for whoever deletes more than one by them.
    pub(super) fn know(&self) -> Result<Known> {
        let mut known = Known::default();
        self.make_sure(&mut known)?;
        Ok(known)
    }

    /// [`Home::delete_auto`] of one that someone decided to delete by what `known` has
    /// read. It goes only if the lists are still the very ones that were read, all of
    /// them could be, nothing is in doubt, and one that was made after it was found
    /// whole. If they are not, that is [`Error::UnknownBackup`], and nothing is known any
    /// more.
    pub fn delete_auto_known(&self, known: &mut Known, id: &str) -> Result<()> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        let (now, _) = self.stamps()?;
        let read = known.read.take();
        let read = read.filter(|read| is_as_stamped(&read.stamps, &now));
        let read = read.ok_or_else(|| Error::UnknownBackup(id.to_string()))?;
        let read = &*known.read.insert(read);
        let age = |head: &Head| (head.number, from_millis(head.at));
        let going = read.there().find(|(_, head)| head.id == id);
        let going = going.map(|(_, head)| age(head));
        let going = going.ok_or_else(|| Error::UnknownBackup(id.to_string()))?;
        let may_go = {
            let notes = self.noted();
            let is_later = |(_, head): (usize, &Head)| age(head) > going && notes.has(head);
            read.lists.unreadable == 0 && !notes.is_in_doubt() && read.there().any(is_later)
        };
        if !may_go || self.is_kept(id) {
            return Err(Error::BackupKept);
        }
        let path = self.existing(id)?;
        std::fs::remove_file(&path).map_err(|error| failed(&path, error))?;
        self.noted().forget(id);
        known.deleted(id);
        Ok(())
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
        self.sweep_for(false)
    }

    /// [`Self::sweep`], for the user or not: see [`Self::delete_for_user`].
    fn sweep_for(&self, user: bool) -> Result<u64> {
        let _changing = self.change();
        // The pieces are tidied whatever is wrong with the folder of the whole ones.
        let mut freed = self.remove_unfinished_whole().unwrap_or_else(|_| {
            tracing::warn!("cannot tidy the folder of the whole backups");
            0
        });
        let _held = self.hold_auto()?;
        if !self.settle_doubts()? || user {
            self.sweep_unnamed(user, &mut freed)?;
        }
        Ok(freed)
    }

    /// Removes the pieces that no list uses, if all lists can be read, and adds what
    /// that freed to `freed`. For the `user` one that is damaged as it is now is passed
    /// over. The caller keeps the backups as they are.
    fn sweep_unnamed(&self, user: bool, freed: &mut u64) -> Result<()> {
        let mut used: HashSet<PieceId> = HashSet::new();
        let lists = self.scan(|_, list| used.extend(list.pieces()))?;
        let unread = &lists.unread;
        let are_damaged = || {
            user && lists.unreadable == unread.len()
                && unread.iter().all(|one| self.is_known_damaged(&one.id))
        };
        if lists.unreadable > 0 && !are_damaged() || !self.lists_dir().is_dir() {
            return Ok(());
        }
        self.remove_unused(&used, lists, freed)
    }

    /// Whether a list is there still, whatever is in it.
    pub(super) fn has_lists(&self) -> Result<bool> {
        Ok(!self.listed()?.1.is_empty())
    }

    /// Deletes a backup that the user does not want any more, and all pieces that no list
    /// uses, also while there are damaged lists. Of those nothing can be put back anyway,
    /// and on a full drive there is no other way to a new backup, for which they wait.
    pub fn delete_for_user(&self, id: &str) -> Result<()> {
        self.delete_auto(id)?;
        if self.sweep_for(true).is_err() {
            tracing::warn!("cannot tidy the pieces of a backup that was deleted");
        }
        Ok(())
    }

    /// Removes the pieces that are there now and are not `used` by the lists that were
    /// `read`, and what unfinished backups left, among the pieces and among the lists.
    /// Adds what that freed to `freed`.
    fn remove_unused(
        &self,
        used: &HashSet<PieceId>,
        mut read: Lists,
        freed: &mut u64,
    ) -> Result<()> {
        let found = pieces::look(&self.pieces_dir())?;
        let unused = found.pieces.into_iter();
        let unused = unused.filter(|piece| !used.contains(&piece.id)).collect();
        let unfinished = found.unfinished.into_iter();
        let unfinished = unfinished.chain(std::mem::take(&mut read.unfinished));
        self.remove(unused, &read.readable, unfinished.collect(), freed);
        Ok(())
    }

    /// Removes the pieces `unused` by the lists that were `read` right before, and files
    /// that never got their names, and adds what that freed to `freed`. All pieces go by
    /// this, and what speaks for a backup whose list was not read goes before them.
    fn remove(
        &self,
        unused: Vec<PieceFile>,
        read: &[Head],
        unfinished: Vec<(PathBuf, u64)>,
        freed: &mut u64,
    ) {
        if !unused.is_empty() {
            let read = read.iter();
            let read = read.map(|head| (head.id.as_str(), head.hash.as_str()));
            let read = read.collect();
            self.noted().forget_others(&read);
        }
        let unused = unused.into_iter().map(|piece| (piece.path, piece.bytes));
        let to_go: Vec<(PathBuf, u64)> = unused.chain(unfinished).collect();
        let sizes: HashMap<&Path, u64> = to_go
            .iter()
            .map(|(path, bytes)| (path.as_path(), *bytes))
            .collect();
        // Each in its folder, which is held while they go.
        remove_held(to_go.iter().map(|(path, _)| path.clone()), |path, gone| {
            match gone {
                true => *freed += sizes.get(path).copied().unwrap_or(0),
                // It goes the next time. The rest need not wait for it.
                false => {
                    let name = name_of(path);
                    tracing::warn!(file = %name, "cannot remove an unused piece");
                }
            }
            reached(Moment::PieceDeleted);
        });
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

    pub(super) fn auto(&self) -> PathBuf {
        self.dir().join("auto")
    }

    pub(super) fn lists_dir(&self) -> PathBuf {
        self.auto().join("lists")
    }

    pub(super) fn pieces_dir(&self) -> PathBuf {
        self.auto().join("pieces")
    }

    fn list_path(&self, id: &str) -> PathBuf {
        self.lists_dir().join(format!("{id}.json"))
    }

    /// The file that is there while the backup is to be kept.
    pub(super) fn mark_path(&self, id: &str) -> PathBuf {
        self.lists_dir().join(format!("{id}.keep"))
    }

    pub(super) fn is_kept(&self, id: &str) -> bool {
        // If that cannot be told, it is.
        match std::fs::symlink_metadata(self.mark_path(id)) {
            Ok(meta) => keep_marker(&meta),
            Err(error) => error.kind() != ErrorKind::NotFound,
        }
    }

    /// Whether the list with this id is there and has this hash.
    pub(super) fn is_the_list(&self, id: &str, hash: &str) -> bool {
        self.read(id).is_ok_and(|list| list.hash == hash)
    }

    /// The path of the list with this id, which comes from outside.
    pub(super) fn existing(&self, id: &str) -> Result<PathBuf> {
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
    /// read, and only its head stays unless `each` keeps the list.
    pub(super) fn scan(&self, mut each: impl FnMut(&Head, List)) -> Result<Lists> {
        let (lists, paths) = self.listed()?;
        Ok(read_listed(lists, paths, |_, head, list| each(head, list)))
    }

    /// What is in the folder of the lists by the names of its files, of which
    /// none is read yet, and the paths of those that are named as lists, by
    /// their ids.
    fn listed(&self) -> Result<(Lists, HashMap<String, Vec<PathBuf>>)> {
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
        Ok((lists, paths))
    }

    /// The newest automatic backup whose list can be read, as
    /// [`Home::auto_listing`] has it first, with what its list says of each file.
    ///
    /// For that not all lists are read. The app names each by its moment, so
    /// they are tried from the latest name on, and the first that can be read
    /// and holds the moment of its name is the newest. One that cannot be
    /// read, or of whose id there are two, is passed over as in every reading.
    /// If a name is none that the app gives, or the list holds another moment
    /// than its name says, the names tell nothing and all are read as before.
    /// Only a list further down that was given the name of an earlier moment
    /// than it holds is not found out: then one that is not the newest is taken
    /// for it, which has a backup made that could be spared, or more room asked
    /// for than is needed, and never the other way round.
    pub(super) fn newest(&self) -> Result<Option<Newest>> {
        let (_, paths) = self.listed()?;
        let mut named = Vec::new();
        for (id, paths) in &paths {
            let [path] = paths.as_slice() else {
                continue;
            };
            let Some(at) = moment_of(id) else {
                return self.newest_of_all();
            };
            named.push((at, id, path));
        }
        named.sort_by(|a, b| (b.0, order(b.1)).cmp(&(a.0, order(a.1))));
        for (at, id, path) in named {
            let Ok(list) = read_list(path, id) else {
                continue;
            };
            if list.at != at {
                return self.newest_of_all();
            }
            return Ok(Some(Newest { list }));
        }
        Ok(None)
    }

    /// [`Home::newest`] by reading every list.
    fn newest_of_all(&self) -> Result<Option<Newest>> {
        let mut newest: Option<(String, List)> = None;
        self.scan(|head, list| {
            let is_later =
                |(id, other): &(String, List)| (list.at, order(&head.id)) > (other.at, order(id));
            if newest.as_ref().is_none_or(is_later) {
                newest = Some((head.id.clone(), list));
            }
        })?;
        Ok(newest.map(|(_, list)| Newest { list }))
    }

    /// The files among the lists as they are now, by their names, and the
    /// unfinished ones apart, with their sizes.
    fn stamps(&self) -> Result<(Stamps, Vec<(PathBuf, u64)>)> {
        self.refuse_links()?;
        let (mut stamps, mut unfinished) = (Stamps::new(), Vec::new());
        for (path, bytes) in pieces::entries(&self.lists_dir())? {
            let name = path.file_name().unwrap_or_default();
            if matches!(Named::of(name), Named::Unfinished) {
                unfinished.push((path, bytes));
                continue;
            }
            // Asked of the file itself: its folder can have old marks of it.
            let stamp = std::fs::symlink_metadata(&path).map(|meta| {
                let marks = marks_at(&path).ok().flatten();
                let marks = marks.map_or((0, 0), |marks| (marks.number, marks.changed));
                let times = (meta.last_write_time(), meta.creation_time());
                (meta.file_size(), times, marks)
            });
            stamps.insert(name.to_os_string(), stamp.ok());
        }
        Ok((stamps, unfinished))
    }

    /// Reads all lists once, for [`Known`].
    fn read_all(&self) -> Result<AllRead> {
        // Before the first is read: what changes from here on is found out.
        let (stamps, _) = self.stamps()?;
        let (lists, paths) = self.listed()?;
        let words = paths.len().div_ceil(64).max(1);
        let mut places: HashMap<PieceId, usize> = HashMap::new();
        let mut users: Vec<u64> = Vec::new();
        let lists = read_listed(lists, paths, |at, _, list| {
            for piece in list.pieces() {
                let next = users.len() / words;
                let place = *places.entry(piece).or_insert(next);
                if place == next {
                    users.resize(users.len() + words, 0);
                }
                users[place * words + at / 64] |= 1 << (at % 64);
            }
        });
        Ok(AllRead {
            gone: vec![false; lists.readable.len()],
            lists,
            stamps,
            places,
            users,
            words,
        })
    }

    /// Sees to it that `known` is of the lists as they are now: if the folder
    /// of the lists is not as it was when they were read, all are read again.
    /// Also gives the unfinished files that are among them now.
    fn make_sure<'a>(&self, known: &'a mut Known) -> Result<(&'a AllRead, Vec<(PathBuf, u64)>)> {
        let (now, unfinished) = self.stamps()?;
        let read = match known.read.take() {
            Some(read) if is_as_stamped(&read.stamps, &now) => read,
            _ => self.read_all()?,
        };
        Ok((known.read.insert(read), unfinished))
    }

    /// [`Home::weigh_readable`] by what `known` has read of the lists.
    pub fn weigh_readable_known(&self, known: &mut Known) -> Result<Vec<Weighed>> {
        let (read, _) = self.make_sure(known)?;
        Ok(self.weigh_heads(&read.there().map(|(_, head)| head).collect::<Vec<_>>()))
    }

    /// [`Home::sweep`] for whoever has `known`. What that has read of the lists
    /// only tells whether there is a piece to remove: one that none of the
    /// lists that were read and are still there uses. If there is none, no list
    /// is read. If there is, all lists are read afresh right before, with the
    /// folders held, as `sweep` reads them, and only what that reading finds
    /// unused too goes; if one cannot be read then, nothing goes. So a piece
    /// never goes by what was read earlier alone, whatever was done to the
    /// lists since. The rules are those of `sweep`, and what is among the
    /// pieces is looked at now.
    pub fn sweep_known(&self, known: &mut Known) -> Result<u64> {
        let _changing = self.change();
        // The pieces are tidied whatever is wrong with the folder of the whole ones.
        let mut freed = self.remove_unfinished_whole().unwrap_or_else(|_| {
            tracing::warn!("cannot tidy the folder of the whole backups");
            0
        });
        let _held = self.hold_auto()?;
        if self.settle_doubts()? {
            return Ok(freed);
        }
        // With the folders held, and last before anything goes.
        let (read, unfinished) = self.make_sure(known)?;
        if read.lists.unreadable > 0 || !self.lists_dir().is_dir() {
            return Ok(freed);
        }
        let there = read.there_words();
        let is_used = |piece: &PieceId| {
            let users = read.users_of(piece).unwrap_or_default();
            users
                .iter()
                .zip(&there)
                .any(|(users, there)| users & there != 0)
        };
        let found = pieces::look(&self.pieces_dir())?;
        let unused = found.pieces.into_iter();
        let mut unused: Vec<PieceFile> = unused.filter(|piece| !is_used(&piece.id)).collect();
        let mut read_last = Vec::new();
        if !unused.is_empty() {
            // Only of those that may go is it noted who uses them now.
            let asked: HashSet<PieceId> = unused.iter().map(|piece| piece.id).collect();
            let mut used = HashSet::new();
            let lists = self.scan(|_, list| {
                used.extend(list.pieces().filter(|piece| asked.contains(piece)));
            })?;
            if lists.unreadable > 0 || !used.is_empty() {
                // The lists are not what was read of them.
                known.read = None;
            }
            // As `sweep`, by what is there at this reading.
            if lists.unreadable > 0 || !self.lists_dir().is_dir() {
                return Ok(freed);
            }
            unused.retain(|piece| !used.contains(&piece.id));
            read_last = lists.readable;
        }
        let unfinished = found.unfinished.into_iter().chain(unfinished).collect();
        self.remove(unused, &read_last, unfinished, &mut freed);
        Ok(freed)
    }

    /// [`Home::weight`] of all there are and without one that is made next, by
    /// what `known` has read of the lists: none is read for it again. What the
    /// pieces take is looked at now.
    pub fn weight_known(&self, known: &mut Known) -> Result<Option<Weight>> {
        let found = pieces::look(&self.pieces_dir())?.pieces;
        let (read, _) = self.make_sure(known)?;
        if read.lists.unreadable > 0 {
            return Ok(None);
        }
        let mut all: Vec<Weighed> = Vec::new();
        let (mut marked, mut before_restore) = (Vec::new(), Vec::new());
        // Where the list at each place of those that were read is in `all`.
        let mut at_of: Vec<Option<usize>> = vec![None; read.lists.readable.len()];
        if self.is_in_doubt() {
            return Ok(None);
        }
        for (place, head) in read.there() {
            let kept = self.is_kept(&head.id);
            at_of[place] = Some(all.len());
            let weighed = head.weighed(kept, &self.noted());
            if head.cause == Cause::BeforeRestore && !weighed.damaged {
                before_restore.push(all.len());
            }
            all.push(weighed);
            marked.push(kept);
        }
        for at in last_before_restore(&all, &before_restore) {
            all[at].kept = true;
        }
        let proof = proof_of(&all);
        let may_go = removable(&all);
        let place_of = |id: &str| may_go.iter().position(|backup| backup.id == id);
        let places: Vec<Option<usize>> = all.iter().map(|backup| place_of(&backup.id)).collect();
        // The pieces of one that stays, by its mark or for another reason, stay.
        let stays = |at: usize| marked[at] || places[at].is_none();
        let mut frees = vec![0; may_go.len()];
        let mut bytes = 0;
        for piece in &found {
            let users = read.users_of(&piece.id).unwrap_or_default();
            let (mut last, mut piece_stays) = (None::<usize>, false);
            for at in bits(users).filter_map(|place| at_of[place]) {
                piece_stays |= stays(at);
                if !all[at].is_from_before(proof) {
                    continue;
                }
                if last.is_none_or(|last| later(&all[at]) > later(&all[last])) {
                    last = Some(at);
                }
            }
            let Some(last) = last else {
                continue;
            };
            bytes += piece.bytes;
            if let (false, Some(place)) = (piece_stays, places[last]) {
                frees[place] += piece.bytes;
            }
        }
        Ok(Some(Weight {
            bytes,
            latest: all.iter().map(|backup| backup.at).max(),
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
}

/// Reads the lists at `paths`, one at a time, into `lists`: `each` is given every
/// one that can be read, with the place its head gets among the readable ones,
/// and only its head stays unless `each` keeps the list.
fn read_listed(
    mut lists: Lists,
    paths: HashMap<String, Vec<PathBuf>>,
    mut each: impl FnMut(usize, &Head, List),
) -> Lists {
    for (id, paths) in paths {
        // A row is addressed by its ID, which cannot distinguish these paths.
        let [path] = paths.as_slice() else {
            lists.unreadable += paths.len();
            continue;
        };
        match read_list(path, &id) {
            Ok(list) => {
                let head = list.head(id);
                each(lists.readable.len(), &head, list);
                lists.readable.push(head);
            }
            Err(error) => {
                lists.unreadable += 1;
                let is_held = !matches!(error, Error::BackupDamaged(_));
                lists.unread.push(Unread { id, is_held });
            }
        }
    }
    lists
}

/// The newest automatic backup, with its list.
pub(super) struct Newest {
    list: List,
}

impl Newest {
    pub(super) fn at(&self) -> SystemTime {
        from_millis(self.list.at)
    }

    /// Why it was made, and whether the server had ended in order or was running.
    pub(super) fn made_for(&self) -> (Cause, bool) {
        (self.list.cause.clone(), !self.list.unclean)
    }

    /// How much of the worlds in `root` as they are now a backup would write, as far as
    /// can be known: what is new, and what the marks or missing pieces show as changed.
    /// What is read again only because nothing tells of it is most likely the same.
    /// `there` are the pieces that are there.
    pub(super) fn changed(
        newest: Option<&Newest>,
        root: &Path,
        files: &[(String, Seen)],
        there: &HashSet<PieceId>,
    ) -> u64 {
        let list = newest.map(|newest| &newest.list);
        let list = list.filter(|list| list.clashing().is_none());
        let known: HashMap<&str, &Listed> = list
            .iter()
            .flat_map(|list| &list.files)
            .map(|file| (file.path.as_str(), file))
            .collect();
        let drive = identity(root).ok().map(|(drive, ..)| drive);
        let is_same_drive = list.is_some_and(|list| is_same_drive(list.drive, drive));
        let changed = files.iter().map(|(path, seen)| {
            // Asked of the file itself: its folder can have an old size and time of it.
            let at = world::path_of(root, path);
            let now = marks_at(&at).ok().flatten().or_else(|| {
                let file = open(&at).ok()?;
                marks_of(&file).ok()?
            });
            let Some(now) = now else {
                return seen.size;
            };
            let is_same = known.get(path.as_str()).is_some_and(|known| {
                let of =
                    |mark: u64, now: u64| !is_same_drive || mark == 0 || now == 0 || mark == now;
                (known.size, known.modified) == (now.size, now.modified)
                    && of(known.number, now.number)
                    && of(known.changed, now.changed)
                    && known.pieces.iter().all(|piece| there.contains(piece))
            });
            match is_same {
                true => 0,
                false => now.size,
            }
        });
        changed.sum()
    }
}

/// The moment the id of a backup names, if it is written as `free_id` writes it.
pub(super) fn moment_of(id: &str) -> Option<u64> {
    let (moment, number) = id.split_once('-')?;
    let at: u64 = moment.parse().ok()?;
    let number: u64 = number.parse().ok()?;
    (format!("{at:013}-{number}") == id).then_some(at)
}

/// What the files among the lists were when they were looked at, by their names:
/// their marks, and when each was made. `None` of one
/// that could not be asked, which is like nothing, also not like itself.
type Stamps = BTreeMap<OsString, Option<Stamped>>;
/// The size of a file, when it was written and made, and its number and when Windows last
/// saw anything of it change, or 0.
type Stamped = (u64, (u64, u64), (u64, u64));

fn is_as_stamped(then: &Stamps, now: &Stamps) -> bool {
    let mut both = then.iter().zip(now);
    then.len() == now.len()
        && both
            .all(|((name, stamp), (other, now))| name == other && stamp.is_some() && stamp == now)
}

/// The places of the bits that are set in `words`.
fn bits(words: &[u64]) -> impl Iterator<Item = usize> + '_ {
    words.iter().enumerate().flat_map(|(at, word)| {
        let mut left = *word;
        std::iter::from_fn(move || {
            let bit = (left != 0).then(|| left.trailing_zeros() as usize)?;
            left &= left - 1;
            Some(at * 64 + bit)
        })
    })
}

/// What all the lists of a server said when they were read once, for a tidying
/// that decides by it more than once: which are too old, which pieces nobody
/// uses, which go for the room. Empty until the first of these asks.
///
/// Each of these first looks through the folder of the lists again, by the names, the
/// sizes and the times of its files, with the folders held where something is
/// deleted. If that is not as it was just before the lists were read, but for the
/// backups that whoever has this deleted and said so ([`Known::deleted`]), a list has
/// come, gone or been written to, and all are read again: then it is as if each of
/// these had read them itself, as they did before. A list goes only while all are the
/// ones that were read ([`Home::delete_auto_known`]), and a piece only if a reading
/// of all lists right before finds it unused too ([`Home::sweep_known`]).
#[derive(Default)]
pub struct Known {
    read: Option<AllRead>,
}

impl Known {
    /// Whether it is known in this run of the app what is in the backup made last.
    pub(super) fn is_newest_read(&self, home: &Home) -> bool {
        let heads = self.read.iter().flat_map(|read| read.there());
        let last = heads.max_by_key(|(_, head)| (head.number, head.at));
        let notes = home.noted();
        last.is_none_or(|(_, head)| notes.has(head) || notes.is_told(head))
    }

    /// Whether not all of the lists could be read.
    pub(super) fn misses_some(&self) -> bool {
        let read = self.read.as_ref();
        read.is_none_or(|read| read.lists.unreadable > 0)
    }

    /// The automatic backup `id` was deleted by whoever has this, and is not
    /// among them any more.
    fn deleted(&mut self, id: &str) {
        let place = self.read.as_ref().and_then(|read| {
            let mut heads = read.lists.readable.iter();
            heads.position(|head| head.id == id)
        });
        let Some(place) = place else {
            // Not one that was read: nothing is known of what is there now.
            self.read = None;
            return;
        };
        if let Some(read) = &mut self.read {
            read.gone[place] = true;
            read.stamps
                .retain(|name, _| !matches!(Named::of(name), Named::List(of) if of == id));
        }
    }
}

struct AllRead {
    lists: Lists,
    /// The files among the lists as they were before the first was read, but the
    /// unfinished ones, and without those of the backups that are gone.
    stamps: Stamps,
    /// Whether the backup at this place of `lists.readable` was deleted since.
    gone: Vec<bool>,
    /// Where in `users` it is noted who uses each piece.
    places: HashMap<PieceId, usize>,
    /// For each piece `words` words: the bit at the place a list has in
    /// `lists.readable` is set if it uses the piece. A large world has very many
    /// pieces, and most are used by nearly all lists.
    users: Vec<u64>,
    words: usize,
}

impl AllRead {
    /// The lists that were read and are still there, with their places.
    fn there(&self) -> impl Iterator<Item = (usize, &Head)> {
        let heads = self.lists.readable.iter().enumerate();
        heads.filter(|(place, _)| !self.gone[*place])
    }

    /// As the users of a piece are noted: the bits of the lists that are still
    /// there.
    fn there_words(&self) -> Vec<u64> {
        let mut words = vec![0; self.words];
        for (place, _) in self.there() {
            words[place / 64] |= 1 << (place % 64);
        }
        words
    }

    /// Which of the lists that were read use a piece. `None` if none did.
    fn users_of(&self, piece: &PieceId) -> Option<&[u64]> {
        let at = self.places.get(piece)? * self.words;
        self.users.get(at..at + self.words)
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

#[cfg(test)]
thread_local! {
    /// How many lists this thread has read, or tried to, for tests that count it.
    pub(super) static LISTS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn read_list(path: &Path, id: &str) -> Result<List> {
    read_list_within(path, id, MAX_LIST)
}

/// A file of more than `limit` bytes is no list of ours and is not read into
/// memory: it counts as one that cannot be read.
fn read_list_within(path: &Path, id: &str, limit: u64) -> Result<List> {
    #[cfg(test)]
    LISTS_READ.with(|read| read.set(read.get() + 1));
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

/// The time as Windows counts it: 100 ns since 1601.
pub(super) fn to_ticks(time: SystemTime) -> u64 {
    let since = time.duration_since(from_ticks(0)).unwrap_or_default();
    u64::try_from(since.as_nanos() / 100).unwrap_or(i64::MAX as u64)
}

/// Reads worlds and stores what is in them.
struct Reader<'a> {
    root: &'a Path,
    worlds: &'a [String],
    /// The files of the previous backup, for which their marks are enough.
    /// Empty when all are to be read.
    known: HashMap<&'a str, &'a Listed>,
    writer: &'a Writer<'a>,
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
            let read: Vec<&Listed> = before.values().collect();
            let is_same = each(&read, THREADS, |file| {
                // A single one is looked at by this thread itself.
                if read.len() > 1 {
                    give_way();
                }
                self.check()?;
                Ok(self.is_still(file))
            })?;
            let same = read.iter().zip(is_same).filter(|(_, is_same)| *is_same);
            let same: HashSet<String> = same.map(|(file, _)| file.path.clone()).collect();
            walked.files.retain(|(path, _)| match before.remove(path) {
                Some(file) if same.contains(path) => {
                    files.insert(path.clone(), file);
                    false
                }
                _ => true,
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
        let Some(before) = marks_of(&file).map_err(Untaken::Unread)? else {
            // A folder has taken its place.
            return Err(Untaken::Unread(ErrorKind::NotFound.into()));
        };
        let size = before.size;
        let told = Told::by(self.kind_of(path), size);
        let marked = ends(&mut file, told, size).map_err(Untaken::Unread)?;
        if told != Told::Nothing
            && let Some(file) = self.unchanged(path, &before, marked, now)
        {
            return Ok(Some(file));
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
        if read != size
            || marks_of(&file).map_err(Untaken::Unread)? != Some(before)
            || ends(&mut file, told, size).map_err(Untaken::Unread)? != marked
        {
            return Ok(None);
        }
        Ok(Some(Listed {
            path: path.to_string(),
            size,
            modified: before.modified,
            recent: !do_tell(&before, now),
            number: before.number,
            changed: before.changed,
            ends: marked,
            pieces,
        }))
    }

    /// Whether a file is still what was read of it.
    fn is_still(&self, file: &Listed) -> bool {
        let at = world::path_of(self.root, &file.path);
        let Some(known) = file.ends else {
            return is_as_marked(&at, file.marks());
        };
        let told = Told::by(self.kind_of(&file.path), file.size);
        let now = || -> io::Result<bool> {
            let mut open = open(&at)?;
            Ok(marks_of(&open)? == Some(file.marks())
                && ends(&mut open, told, file.size)? == Some(known))
        };
        now().unwrap_or(false)
    }

    fn kind_of(&self, path: &str) -> world::Of {
        let within = self.worlds.iter().filter_map(|world| {
            let within = path.strip_prefix(world.as_str());
            within.and_then(|rest| rest.strip_prefix('/'))
        });
        let mut kinds = within.map(world::kind_of);
        let known = kinds.find(|kind| *kind != world::Of::Other);
        known.unwrap_or(world::Of::Other)
    }

    /// What the previous backup has of the file, if its marks, which are `marks` at
    /// `now`, and its `ends` tell that it is still the same.
    fn unchanged(
        &self,
        path: &str,
        marks: &Marks,
        ends: Option<PieceId>,
        now: SystemTime,
    ) -> Option<Listed> {
        let known = self.known.get(path)?;
        let is_same = !known.recent
            && known.marks() == *marks
            && known.ends == ends
            && do_tell(marks, now)
            && self.writer.has(&known.pieces);
        is_same.then(|| {
            self.meter.add(marks.size);
            (*known).clone()
        })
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

/// What is asked of a file to know whether it is still the same. Its marks always are,
/// but Windows notes no write there that was done through a map of the file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Told {
    /// Nothing tells it, so all of it is read.
    Nothing,
    Marks,
    /// And its first 8 KB: there a region has where its chunks are, and since when.
    Head,
    /// And its first and its last 64 KB.
    Ends,
}

impl Told {
    fn by(kind: world::Of, size: u64) -> Told {
        match kind {
            world::Of::Game => Told::Marks,
            world::Of::Region => Told::Head,
            world::Of::Other if may_be_mapped(size) => Told::Nothing,
            world::Of::Other => Told::Ends,
        }
    }
}

/// The hash of what is read of a file, of this size, to tell whether it is still the
/// same. The file is at its start then.
fn ends(file: &mut File, told: Told, size: u64) -> io::Result<Option<PieceId>> {
    const HEAD: u64 = 8 << 10;
    const END: u64 = 64 << 10;
    let (first, last) = match told {
        Told::Marks => return Ok(None),
        Told::Head => (HEAD.min(size), 0),
        Told::Nothing | Told::Ends => (END.min(size), END.min(size.saturating_sub(END))),
    };
    let mut bytes = vec![0; (first + last) as usize];
    let (head, end) = bytes.split_at_mut(first as usize);
    file.seek(SeekFrom::Start(0))?;
    let mut read = fill(file, head)?;
    if last > 0 {
        file.seek(SeekFrom::Start(size - last))?;
        read += fill(file, end)?;
    }
    file.seek(SeekFrom::Start(0))?;
    // One that got shorter is found out by its size.
    bytes.truncate(read);
    Ok(Some(PieceId::of(&bytes)))
}

/// Whether a file of this size, which the game has no name for, may be one that a mod
/// writes through a map: Windows notes no such write, so its marks tell nothing.
fn may_be_mapped(size: u64) -> bool {
    size > 0 && size <= MAPPED && size.is_multiple_of(PAGE)
}

/// Whether the file at `path` is still the one that was `read`. The file itself is
/// asked, as its folder may have it as it was before.
fn is_as_marked(path: &Path, read: Marks) -> bool {
    // What is no plain file is one of OneDrive, or is not what was read.
    let now = match marks_at(path) {
        Ok(None) | Err(_) => open(path).and_then(|file| marks_of(&file)),
        now => now,
    };
    now.is_ok_and(|now| now == Some(read))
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
    /// As `List::hash`.
    hash: String,
    noted: Vec<(u64, u64)>,
}

impl Contents for AutoContents {
    fn noted(&self, entry: usize) -> (u64, u64) {
        self.noted[entry]
    }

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

    fn stamp(&self) -> &str {
        &self.hash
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
        let mut list = List {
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
            drive: None,
            hash: String::new(),
            dirs: vec!["world".to_string(), "world/region".to_string()],
            files: files
                .into_iter()
                .map(|(path, pieces)| Listed {
                    path,
                    size: (pieces.len() * PIECE) as u64,
                    modified: 1,
                    recent: false,
                    number: 0,
                    changed: 0,
                    ends: None,
                    pieces,
                })
                .collect(),
        };
        let path = self.list_path(&id);
        let bytes = list.sealed(&path).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        // Its pieces hold nothing, so it cannot be looked at.
        self.note_whole(&id, &list.hash, list.age());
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

/// A server with a world of one small file, in `root`.
#[cfg(test)]
pub(super) fn a_server(root: &Path) -> Server {
    let server = Server {
        dir: root.join("server"),
        config: crate::model::ServerConfig {
            schema: 1,
            id: "a".to_string(),
            name: "oak".to_string(),
            kind: ServerKind::Paper,
            loader: None,
            game: "26.4.1".to_string(),
            build: String::new(),
            java: crate::model::JavaChoice::Auto,
            java_major: 25,
            memory_mb: 1024,
            jvm_args: String::new(),
            launch: crate::model::LaunchSpec::Jar {
                file: "server.jar".to_string(),
            },
            color: 0,
            settings_ready: true,
        },
    };
    let world = server.dir.join("world");
    std::fs::create_dir_all(&world).unwrap();
    std::fs::write(world.join("level.dat"), "level").unwrap();
    server
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    use super::super::keep::too_old;
    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);
    const DAY: Duration = Duration::from_secs(24 * 3600);

    /// How many lists `work` reads, or tries to.
    fn reads(work: impl FnOnce()) -> usize {
        let before = LISTS_READ.get();
        work();
        LISTS_READ.get() - before
    }

    fn piece(number: u8) -> PieceId {
        PieceId::of(&[number])
    }

    /// Six backups that were never made, in `root`: three of long ago, of which
    /// the second is kept, and three of the last days. Each shares a piece with
    /// the one before it and the one after it. All their pieces are there, and
    /// one more that nobody uses.
    fn made_up(root: &Path, now: SystemTime) -> (Home, Vec<String>) {
        let home = Home::create(&root.join("backups"), &a_server(root)).unwrap();
        let ages = [20 * DAY, 19 * DAY, 18 * DAY, 2 * DAY, DAY, HOUR];
        let ids: Vec<String> = (1..=6u8)
            .map(|number| {
                let files = vec![(
                    format!("world/region/r.{number}.0.mca"),
                    vec![piece(number), piece(number + 1)],
                )];
                let at = now - ages[usize::from(number) - 1];
                home.make_up(at, u64::from(number), files)
            })
            .collect();
        (0..=7).for_each(|number| home.make_up_piece(piece(number)));
        home.keep_auto(&ids[1], true).unwrap();
        (home, ids)
    }

    /// The names of the lists and of the pieces that are there.
    fn there(home: &Home) -> (Vec<String>, Vec<String>) {
        let lists = pieces::entries(&home.lists_dir()).unwrap();
        let mut lists: Vec<String> = lists.iter().map(|(path, _)| name_of(path)).collect();
        lists.sort();
        let found = pieces::look(&home.pieces_dir()).unwrap().pieces;
        let mut found: Vec<String> = found.iter().map(|piece| piece.id.to_string()).collect();
        found.sort();
        (lists, found)
    }

    fn pieces_of(numbers: &[u8]) -> Vec<String> {
        let names = numbers.iter().map(|number| piece(*number).to_string());
        let mut pieces: Vec<String> = names.collect();
        pieces.sort();
        pieces
    }

    #[test]
    fn the_newest_is_found_by_reading_one_list() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let (home, ids) = made_up(dir.path(), now);
        let newest = |expected: usize| {
            let mut newest = None;
            let read = reads(|| newest = home.newest().unwrap());
            assert_eq!(read, expected);
            let listed = home.auto_listing().unwrap().backups;
            assert_eq!(
                newest.map(|newest| newest.at()),
                listed.first().map(|one| one.at)
            );
            listed.first().map(|one| one.id.clone())
        };
        assert_eq!(newest(1).as_ref(), Some(&ids[5]));
        // One that cannot be read is passed over, as in every reading.
        std::fs::write(home.list_path(&ids[5]), "{}").unwrap();
        assert_eq!(newest(2).as_ref(), Some(&ids[4]));
        // A name that the app does not give says nothing of the moment: all are read.
        std::fs::rename(home.list_path(&ids[4]), home.list_path("copy")).unwrap();
        assert_eq!(newest(6).as_deref(), Some("copy"));
        // Nor does one that holds another moment than its name says, which is
        // found out when it is read first.
        let later = format!("{:013}-1", to_millis(now + HOUR));
        std::fs::rename(home.list_path("copy"), home.list_path(&later)).unwrap();
        assert_eq!(newest(1 + 6), Some(later));

        let empty = tempfile::tempdir().unwrap();
        let home = Home::create(&empty.path().join("backups"), &a_server(empty.path())).unwrap();
        assert!(home.newest().unwrap().is_none());
    }

    #[test]
    fn a_backup_reads_each_list_once() {
        let dir = tempfile::tempdir().unwrap();
        let server = a_server(dir.path());
        let home = Home::create(&dir.path().join("backups"), &server).unwrap();
        let worlds = world::find(&server.dir, "world").unwrap();
        let progress = Progress {
            on: &|_, _| {},
            cancel: &CancellationToken::new(),
        };
        let now = SystemTime::now();
        let back_up = |before: u64| {
            let (at, cause) = (now - Duration::from_secs(before), (Cause::Manual, true));
            let made = home.back_up_with(
                &server,
                &worlds,
                cause,
                &Room::default(),
                at,
                &progress,
                File::sync_all,
            );
            made.unwrap().info
        };
        for before in [3, 2, 1] {
            back_up(before);
        }
        let mut last = None;
        // Also the one before it, of which the files are needed.
        assert_eq!(reads(|| last = Some(back_up(0))), 3);
        assert_eq!(last.unwrap().new_bytes, 0);
        assert_eq!(home.auto_listing().unwrap().backups.len(), 4);
    }

    /// As tidying did it before: each step reads the lists for itself.
    fn tidy_each_reading(home: &Home, now: SystemTime, limit: u64) -> (u64, Option<Weight>) {
        for id in too_old(&home.weigh_readable().unwrap(), now, 14) {
            home.delete_auto(&id).unwrap();
        }
        let mut freed = home.sweep().unwrap();
        let weight = home.weight(&HashSet::new(), None).unwrap();
        if let Some(weight) = &weight {
            for id in weight.over(0, limit) {
                home.delete_auto(&id).unwrap();
            }
            freed += home.sweep().unwrap();
        }
        (freed, weight)
    }

    /// As it does now: by one reading that is handed on.
    fn tidy_known(home: &Home, now: SystemTime, limit: u64) -> (u64, Option<Weight>) {
        let mut known = Known::default();
        for id in too_old(&home.weigh_readable_known(&mut known).unwrap(), now, 14) {
            home.delete_auto_known(&mut known, &id).unwrap();
        }
        let mut freed = home.sweep_known(&mut known).unwrap();
        let weight = home.weight_known(&mut known).unwrap();
        if let Some(weight) = &weight {
            for id in weight.over(0, limit) {
                home.delete_auto_known(&mut known, &id).unwrap();
            }
            freed += home.sweep_known(&mut known).unwrap();
        }
        (freed, weight)
    }

    #[test]
    fn tidying_by_one_reading_leaves_what_tidying_by_many_left() {
        let now = SystemTime::now();
        // What a piece that is made up takes.
        let bytes = 2;
        // No limit that anything is over, one that the oldest goes for, and one
        // for which all go that may.
        for limit in [u64::MAX, 5 * bytes, 0] {
            let (before, after) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (old, ids) = made_up(before.path(), now);
            let (new, same) = made_up(after.path(), now);
            assert_eq!(same, ids);
            let mut expected = None;
            let many = reads(|| expected = Some(tidy_each_reading(&old, now, limit)));
            let mut tidied = None;
            let once = reads(|| tidied = Some(tidy_known(&new, now, limit)));
            assert_eq!(tidied, expected, "{limit}");
            assert_eq!(there(&new), there(&old), "{limit}");
            // Each of the six once to decide by. Then those that are left before pieces
            // go: after the two that are too old, and after those that go for the room.
            let expected = match limit {
                u64::MAX => 6 + 4,
                0 => 6 + 4 + 2,
                _ => 6 + 4 + 3,
            };
            assert_eq!(once, expected, "{limit}");
            assert!(many >= 6 + 4 + 4, "{many}");

            // The first and the third were too old, and the one that is kept stays.
            let (lists, pieces) = there(&new);
            let stays = |id: &String| lists.contains(&format!("{id}.json"));
            assert!(!stays(&ids[0]) && stays(&ids[1]) && !stays(&ids[2]) && stays(&ids[5]));
            match limit {
                u64::MAX => assert_eq!(pieces, pieces_of(&[2, 3, 4, 5, 6, 7])),
                0 => assert_eq!(pieces, pieces_of(&[2, 3, 6, 7])),
                _ => assert_eq!(pieces, pieces_of(&[2, 3, 5, 6, 7])),
            }
        }
    }

    /// As a copy from outside can do it, between the reading and the removing.
    #[test]
    fn a_list_exchanged_under_the_same_name_size_and_times_keeps_its_pieces() {
        use std::fs::FileTimes;
        use std::os::windows::fs::FileTimesExt as _;

        let (dir, beside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let now = SystemTime::now();
        let (home, ids) = made_up(dir.path(), now);
        let has = |number: u8| there(&home).1.contains(&piece(number).to_string());
        let mut known = Known::default();
        let all = home.weigh_readable_known(&mut known).unwrap();

        // The fourth, which stays, now uses the piece that only the first used,
        // which is too old.
        let other = Home::create(&beside.path().join("backups"), &a_server(beside.path()));
        let other = other.unwrap();
        let files = vec![(
            "world/region/r.4.0.mca".to_string(),
            vec![piece(1), piece(5)],
        )];
        let same = other.make_up(now - 2 * DAY, 4, files);
        assert_eq!(same, ids[3]);
        let path = home.list_path(&ids[3]);
        let before = std::fs::metadata(&path).unwrap();
        let exchanged = std::fs::read(other.list_path(&same)).unwrap();
        assert_eq!(exchanged.len() as u64, before.len());
        std::fs::write(&path, exchanged).unwrap();
        let times = FileTimes::new()
            .set_created(before.created().unwrap())
            .set_modified(before.modified().unwrap());
        let file = File::options().write(true).open(&path).unwrap();
        file.set_times(times).unwrap();
        drop(file);

        // Nothing goes by the lists as they were.
        for id in too_old(&all, now, 14) {
            let refused = home.delete_auto_known(&mut known, &id);
            assert!(matches!(refused, Err(Error::UnknownBackup(_))));
        }
        let all = home.weigh_readable_known(&mut known).unwrap();
        for id in too_old(&all, now, 14) {
            home.delete_auto_known(&mut known, &id).unwrap();
        }
        let freed = home.sweep_known(&mut known).unwrap();
        assert!(has(1), "a piece that a backup needs is gone");
        // What no list uses goes, also what the exchanged one used before.
        assert!(freed == 4 && !has(0) && !has(4));

        // Nor does a list go that is another one than was decided about.
        let mut known = Known::default();
        assert!(home.weigh_readable_known(&mut known).is_ok());
        let path = home.list_path(&ids[4]);
        let before = std::fs::read(&path).unwrap();
        let files = vec![(
            "world/region/r.5.0.mca".to_string(),
            vec![piece(5), piece(7)],
        )];
        let same = other.make_up(now - DAY, 5, files);
        std::fs::write(&path, std::fs::read(other.list_path(&same)).unwrap()).unwrap();
        let refused = home.delete_auto_known(&mut known, &ids[4]);
        assert!(
            matches!(refused, Err(Error::UnknownBackup(_))),
            "{refused:?}"
        );
        assert!(path.exists());
        // The one that was read does.
        std::fs::write(&path, before).unwrap();
        assert!(home.weigh_readable_known(&mut known).is_ok());
        home.delete_auto_known(&mut known, &ids[4]).unwrap();
        assert!(!path.exists());
    }

    /// A piece that a backup needs is not deleted by what was read before the
    /// backup came, and what is wrong with a list keeps all pieces as before.
    #[test]
    fn what_comes_goes_or_is_damaged_after_the_reading_is_found_out() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let (home, ids) = made_up(dir.path(), now);
        let has = |number: u8| there(&home).1.contains(&piece(number).to_string());
        let mut known = Known::default();
        let read = reads(|| assert!(home.weigh_readable_known(&mut known).is_ok()));
        assert_eq!(read, 6);

        // One comes that alone uses a piece.
        let files = vec![("world/region/r.0.0.mca".to_string(), vec![piece(0)])];
        let came = home.make_up(now - HOUR / 2, 7, files);
        let mut freed = 0;
        assert_eq!(reads(|| freed = home.sweep_known(&mut known).unwrap()), 7);
        assert!(freed == 0 && has(0));
        // Nothing changed since: nothing is read.
        assert_eq!(reads(|| freed = home.sweep_known(&mut known).unwrap()), 0);
        assert_eq!(freed, 0);

        // It goes again, without a word. All are read again, and once more as a
        // piece is to go.
        std::fs::remove_file(home.list_path(&came)).unwrap();
        assert_eq!(
            reads(|| freed = home.sweep_known(&mut known).unwrap()),
            6 + 6
        );
        assert!(freed == 2 && !has(0));

        // One is deleted by whoever tidies: only those that are left are read
        // before its piece goes.
        home.delete_auto_known(&mut known, &ids[0]).unwrap();
        assert_eq!(reads(|| freed = home.sweep_known(&mut known).unwrap()), 5);
        assert!(freed == 2 && !has(1) && has(2));
        let mut weight = None;
        assert_eq!(reads(|| weight = home.weight_known(&mut known).unwrap()), 0);
        assert_eq!(weight, home.weight(&HashSet::new(), None).unwrap());

        // One is damaged: while it cannot be read nothing goes, whatever was
        // read of it before.
        home.make_up_piece(piece(9));
        std::fs::write(home.list_path(&ids[2]), "{}").unwrap();
        assert_eq!(reads(|| freed = home.sweep_known(&mut known).unwrap()), 5);
        assert!(freed == 0 && has(9));
        assert_eq!(home.weight_known(&mut known).unwrap(), None);
        // And one that is deleted without the lists having been read at all.
        let mut unread = Known::default();
        unread.deleted(&ids[3]);
        assert_eq!(home.sweep_known(&mut unread).unwrap(), 0);
        assert!(has(9));
    }

    /// What the pieces take, which `room` is asked for before each.
    fn backed_up_within(home: &Home, server: &Server, room: u64) -> Result<Made> {
        let dir = home.pieces_dir();
        let taken = || {
            let pieces = pieces::look(&dir).map_or(Vec::new(), |found| found.pieces);
            let taken = pieces
                .iter()
                .map(|piece| piece.bytes.next_multiple_of(4096));
            taken.sum::<u64>()
        };
        let before = taken();
        let free = || {
            let taken = taken() - before;
            assert!(taken <= room, "{taken} of {room}");
            Some(super::super::room::SPARE + room - taken)
        };
        let room = Room::of(free, Some(4096));
        let worlds = world::find(&server.dir, "world").unwrap();
        let progress = Progress {
            on: &|_, _| {},
            cancel: &CancellationToken::new(),
        };
        let cause = (Cause::Manual, true);
        let now = SystemTime::now();
        home.back_up_with(
            server,
            &worlds,
            cause,
            &room,
            now,
            &progress,
            File::sync_all,
        )
    }

    #[test]
    fn a_backup_never_takes_of_what_is_to_stay_free() {
        let dir = tempfile::tempdir().unwrap();
        let server = a_server(dir.path());
        let home = Home::create(&dir.path().join("backups"), &server).unwrap();
        for number in 0..30u8 {
            let path = server.dir.join(format!("world/{number}"));
            let bytes = (0..100_000u32 / 32)
                .flat_map(|at| Sha256::digest([&at.to_le_bytes()[..], &[number]].concat()));
            std::fs::write(path, bytes.collect::<Vec<u8>>()).unwrap();
        }
        let failed = backed_up_within(&home, &server, 1_000_000);
        assert!(matches!(failed, Err(Error::DiskFull { .. })), "{failed:?}");
        assert!(pieces::look(&home.pieces_dir()).unwrap().pieces.is_empty());
        // The list needs room too.
        let all = 30 * 100_000u64.next_multiple_of(4096) + 4096;
        let failed = backed_up_within(&home, &server, all);
        assert!(matches!(failed, Err(Error::DiskFull { .. })), "{failed:?}");
        assert!(home.weigh_readable().unwrap().is_empty());
        // What four are writing is reckoned until each has its name.
        backed_up_within(&home, &server, all + 5 * 102_400).unwrap();
    }

    /// What a stopped backup leaves is no concern of its own: it goes with all that no
    /// list names, and while a list is held nobody knows what that is.
    #[test]
    fn what_a_held_list_may_be_missing_is_not_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let server = a_server(dir.path());
        let home = Home::create(&dir.path().join("backups"), &server).unwrap();
        let made = backed_up_within(&home, &server, u64::MAX / 2).unwrap();
        assert_eq!(home.look_at_all().unwrap(), 0);
        let piece = pieces::look(&home.pieces_dir()).unwrap().pieces.remove(0);
        std::fs::remove_file(&piece.path).unwrap();
        let mut options = OpenOptions::new();
        options.read(true).share_mode(0);
        let held = options.open(home.list_path(&made.info.id)).unwrap();
        // Enough for the piece and not for the list.
        let failed = backed_up_within(&home, &server, 4096);
        assert!(matches!(failed, Err(Error::DiskFull { .. })), "{failed:?}");
        drop(held);
        assert!(piece.path.exists());
        // What was found of that backup before counts no more.
        assert!(home.weigh_readable().unwrap().iter().all(|one| !one.looked));
        assert_eq!(home.look_at_all().unwrap(), 0);
    }

    /// The decision was made by other lists than are there when it is carried out.
    #[test]
    fn nothing_goes_by_lists_that_are_not_the_same_any_more() {
        let dir = tempfile::tempdir().unwrap();
        let server = a_server(dir.path());
        let home = Home::create(&dir.path().join("backups"), &server).unwrap();
        let mut ids = Vec::new();
        for _ in 0..4 {
            let made = backed_up_within(&home, &server, u64::MAX / 2).unwrap();
            ids.push(made.info.id);
        }
        assert_eq!(home.look_at_all().unwrap(), 0);
        let third = home.list_path(&ids[2]);
        let text = std::fs::read(&third).unwrap();
        let time = std::fs::metadata(&third).unwrap().modified().unwrap();
        // Written to again, and its time put back.
        let mut known = home.know().unwrap();
        std::fs::write(&third, &text).unwrap();
        let file = OpenOptions::new().write(true).open(&third).unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        let refused = home.delete_auto_known(&mut known, &ids[0]);
        assert!(
            matches!(refused, Err(Error::UnknownBackup(_))),
            "{refused:?}"
        );
        assert!(home.list_path(&ids[0]).exists());
        // One that is only held is as it was read.
        let mut known = home.know().unwrap();
        let mut options = OpenOptions::new();
        let held = options.read(true).share_mode(0).open(&third).unwrap();
        home.delete_auto_known(&mut known, &ids[0]).unwrap();
        // If it was held when they were read, nothing is decided by them.
        let mut known = home.know().unwrap();
        let refused = home.delete_auto_known(&mut known, &ids[1]);
        assert!(matches!(refused, Err(Error::BackupKept)), "{refused:?}");
        drop(held);
        // Nor does one go that was made after the last whole one.
        let made = backed_up_within(&home, &server, u64::MAX / 2).unwrap();
        let mut known = home.know().unwrap();
        for id in [&ids[3], &made.info.id] {
            let refused = home.delete_auto_known(&mut known, id);
            assert!(matches!(refused, Err(Error::BackupKept)), "{refused:?}");
        }
        home.delete_auto_known(&mut known, &ids[1]).unwrap();
    }

    #[test]
    fn each_mark_that_is_not_the_same_has_the_file_reckoned() {
        let dir = tempfile::tempdir().unwrap();
        let server = a_server(dir.path());
        let home = Home::create(&dir.path().join("backups"), &server).unwrap();
        let worlds = world::find(&server.dir, "world").unwrap();
        let progress = Progress {
            on: &|_, _| {},
            cancel: &CancellationToken::new(),
        };
        let made = home.back_up(
            &server,
            &worlds,
            Cause::Manual,
            SystemTime::now(),
            &progress,
        );
        made.unwrap();
        let root = world::resolved(&server.dir).unwrap();
        let files = world::walk(&root, &worlds.folders).unwrap().files;
        let there: HashSet<PieceId> = home.newest().unwrap().unwrap().list.pieces().collect();
        let changed = |change: &dyn Fn(&mut List), there: &HashSet<PieceId>| {
            let mut newest = home.newest().unwrap().unwrap();
            change(&mut newest.list);
            Newest::changed(Some(&newest), &root, &files, there)
        };
        let all = "level".len() as u64;
        assert_eq!(changed(&|_| {}, &there), 0);
        assert_eq!(changed(&|_| {}, &HashSet::new()), all);
        assert_eq!(Newest::changed(None, &root, &files, &there), all);
        assert_eq!(changed(&|list| list.files[0].size += 1, &there), all);
        assert_eq!(changed(&|list| list.files[0].modified += 1, &there), all);
        assert_eq!(changed(&|list| list.files[0].number += 1, &there), all);
        assert_eq!(changed(&|list| list.files[0].changed += 1, &there), all);
        // What nobody knows is no change.
        assert_eq!(changed(&|list| list.files[0].number = 0, &there), 0);
        assert_eq!(changed(&|list| list.files[0].changed = 0, &there), 0);
        let elsewhere = |list: &mut List| {
            list.drive = list.drive.map(|drive| drive ^ 1);
            list.files[0].number += 1;
        };
        assert_eq!(changed(&elsewhere, &there), 0);
    }

    #[test]
    fn marks_tell_only_if_there_are_all_and_none_is_new() {
        let now = SystemTime::now();
        let ago = |seconds| to_ticks(now - Duration::from_secs(seconds));
        let old = Marks {
            size: 1,
            modified: ago(9),
            number: 1,
            changed: ago(9),
        };
        assert!(do_tell(&old, now));
        let later = to_ticks(now + HOUR);
        for marks in [
            Marks { number: 0, ..old },
            Marks { changed: 0, ..old },
            Marks {
                changed: ago(3),
                ..old
            },
            Marks {
                modified: ago(3),
                ..old
            },
            Marks {
                changed: later,
                ..old
            },
            Marks {
                modified: later,
                ..old
            },
        ] {
            assert!(!do_tell(&marks, now), "{marks:?}");
        }
        assert!(is_same_drive(Some(1), Some(1)));
        for (listed, now) in [
            (Some(1), Some(2)),
            (None, Some(1)),
            (Some(1), None),
            (None, None),
        ] {
            assert!(!is_same_drive(listed, now));
        }
        let mapped = [4096, 64 << 20].map(may_be_mapped);
        let others = [0, 4095, 4097, (64 << 20) + 4096].map(may_be_mapped);
        assert_eq!((mapped, others), ([true; 2], [false; 4]));
    }

    #[test]
    fn a_list_that_may_not_be_on_the_disk_is_no_success_and_stays() {
        let dir = tempfile::tempdir().unwrap();
        let server = a_server(dir.path());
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
            &Room::default(),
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
