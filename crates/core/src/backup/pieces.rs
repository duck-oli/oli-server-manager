//! The pieces that automatic backups are made of: at most 256 KB of a file each,
//! under the SHA-256 of what they hold, so that what is the same is there once.
//!
//! A name is trusted by every later backup. So a piece gets it only when all of it
//! is on the disk.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{DirEntry, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use super::look::is_broken;
use super::moment::{Moment, reached};
use super::past;
use super::place::BadPlace;
use super::room::Room;
use crate::files::handles::{self, Identity, failed, hold, id_of, open_to_delete, thing_of};
use crate::http::long_path;
use crate::store::persist;
use crate::{Error, Result};

/// The most a piece holds.
pub(super) const PIECE: usize = 256 * 1024;

/// How a piece is stored, which its first byte says.
const PLAIN: u8 = 0;
const DEFLATED: u8 = 1;

/// How the names of files begin that are still written to, as `tempfile` makes them.
pub(super) const UNFINISHED: &str = ".tmp";

/// The name of a piece: the SHA-256 of what it holds.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PieceId([u8; 32]);

impl PieceId {
    /// The one of a piece that holds `content`.
    pub fn of(content: &[u8]) -> PieceId {
        PieceId(Sha256::digest(content).into())
    }

    /// Takes only the one way it is written, so that no other name of a file can
    /// come from a list.
    pub(super) fn parse(text: &str) -> Option<PieceId> {
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        let text: &[u8; 64] = text.as_bytes().try_into().ok()?;
        let mut id = [0; 32];
        for (byte, [high, low]) in id.iter_mut().zip(text.as_chunks().0) {
            *byte = digit(*high)? << 4 | digit(*low)?;
        }
        Some(PieceId(id))
    }
}

impl fmt::Display for PieceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for PieceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl Serialize for PieceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PieceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<PieceId, D::Error> {
        let text = <&str>::deserialize(deserializer)?;
        PieceId::parse(text).ok_or_else(|| serde::de::Error::custom("not the name of a piece"))
    }
}

/// A file with the name of a piece.
pub(super) struct PieceFile {
    pub(super) id: PieceId,
    pub(super) path: PathBuf,
    pub(super) bytes: u64,
}

/// What is among the pieces.
#[derive(Default)]
pub(super) struct Found {
    pub(super) pieces: Vec<PieceFile>,
    /// Files that never got their name, with their sizes.
    pub(super) unfinished: Vec<(PathBuf, u64)>,
}

/// Looks through the folder `dir` of the pieces. What is not the app's is not told,
/// and no folder is looked into but those the app makes there.
pub(super) fn look(dir: &Path) -> Result<Found> {
    look_as(dir, false)
}

/// As [`look`], with the pieces in whatever letters too: Windows finds one by
/// its name so, and so it is read. For moving them; nothing is deleted by this.
pub(super) fn look_to_move(dir: &Path) -> Result<Found> {
    look_as(dir, true)
}

fn look_as(dir: &Path, any_letters: bool) -> Result<Found> {
    let lower = |name: &str| match any_letters {
        true => name.to_ascii_lowercase(),
        false => name.to_string(),
    };
    let mut found = Found::default();
    for entry in listed(dir)? {
        let name = entry.file_name();
        let shard = lower(&name.to_string_lossy());
        let is_shard = shard.len() == 2
            && shard
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        // A link is none, wherever it leads to.
        let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !is_shard || !is_folder {
            continue;
        }
        for (path, bytes) in entries(&entry.path())? {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match PieceId::parse(&lower(&name)) {
                // Elsewhere it would never be looked for.
                Some(id) if id.to_string().starts_with(&shard) => {
                    found.pieces.push(PieceFile { id, path, bytes });
                }
                None if is_unfinished(&name) => found.unfinished.push((path, bytes)),
                _ => {}
            }
        }
    }
    Ok(found)
}

/// Whether a file has the name of one that was still written to: just what
/// `tempfile` makes, so that nothing of the user passes for one.
pub(super) fn is_unfinished(name: &str) -> bool {
    name.strip_prefix(UNFINISHED).is_some_and(|random| {
        random.len() == 6 && random.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

/// What is in `folder`, with the sizes; nothing if it is not there. A link is
/// refused.
pub(super) fn entries(folder: &Path) -> Result<Vec<(PathBuf, u64)>> {
    let sized = |entry: DirEntry| Ok((entry.path(), entry.metadata()?.len()));
    listed(folder)?
        .into_iter()
        .map(|entry| sized(entry).map_err(|error| failed(folder, error)))
        .collect()
}

fn listed(folder: &Path) -> Result<Vec<DirEntry>> {
    refuse_link(folder)?;
    match std::fs::read_dir(folder) {
        Ok(entries) => entries.collect::<io::Result<_>>(),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => Err(error),
    }
    .map_err(|error| failed(folder, error))
}

/// Holds `folder`, which is the app's own, so that it stays the plain folder it
/// is while something is written or deleted in it: through a link, that would
/// be somewhere else. `None` if it is not there.
pub(super) fn hold_folder(folder: &Path) -> Result<Option<File>> {
    match hold(folder) {
        Ok(held) => Ok(Some(held)),
        Err(Error::Link { .. }) => Err(Error::BackupPlace(BadPlace::Link)),
        Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Removes the files at `paths` and tells of each whether it is gone. The
/// folder each is in is held meanwhile; from one that cannot be, nothing goes.
pub(super) fn remove_held(paths: impl Iterator<Item = PathBuf>, gone: impl FnMut(&Path, bool)) {
    let remove = |path: &Path, ()| std::fs::remove_file(path).is_ok();
    remove_each(paths.map(|path| (path, ())), remove, gone)
}

/// As [`remove_held`], and of each only the file that was `seen` there: what
/// has taken its place since is another's and stays. It is deleted through
/// the handle it was known by.
pub(super) fn remove_seen(
    files: impl Iterator<Item = (PathBuf, Identity)>,
    gone: impl FnMut(&Path, bool),
) {
    remove_known(files, id_of, gone)
}

/// As [`remove_seen`], of files that got their names since: each with what
/// [`thing_of`] told of it.
pub(super) fn remove_named(
    files: impl Iterator<Item = (PathBuf, Identity)>,
    gone: impl FnMut(&Path, bool),
) {
    remove_known(files, thing_of, gone)
}

fn remove_known(
    files: impl Iterator<Item = (PathBuf, Identity)>,
    which: impl Fn(&File) -> io::Result<Identity>,
    gone: impl FnMut(&Path, bool),
) {
    let remove = |path: &Path, known: Identity| {
        let Ok(held) = open_to_delete(path) else {
            return false;
        };
        which(&held).is_ok_and(|id| id == known) && handles::remove(held, path).is_ok()
    };
    remove_each(files, remove, gone)
}

fn remove_each<T>(
    files: impl Iterator<Item = (PathBuf, T)>,
    remove: impl Fn(&Path, T) -> bool,
    mut gone: impl FnMut(&Path, bool),
) {
    let mut held: Option<(PathBuf, Option<File>)> = None;
    for (path, known) in files {
        let folder = path.parent().unwrap_or(Path::new(""));
        if held.as_ref().is_none_or(|(of, _)| of != folder) {
            // The one before is let go first.
            drop(held.take());
            let folder_held = hold_folder(folder).ok().flatten();
            held = Some((folder.to_path_buf(), folder_held));
        }
        let is_held = held.as_ref().is_some_and(|(_, held)| held.is_some());
        let removed = is_held && remove(&path, known);
        gone(&path, removed);
    }
}

/// Fails if a link is at `folder`, which is the app's own: what it leads to is not,
/// and things are deleted there.
pub(super) fn refuse_link(folder: &Path) -> Result<()> {
    match std::fs::symlink_metadata(folder) {
        Ok(meta) if meta.is_symlink() => Err(Error::BackupPlace(BadPlace::Link)),
        _ => Ok(()),
    }
}

fn path_of(dir: &Path, id: PieceId) -> PathBuf {
    let name = id.to_string();
    dir.join(&name[..2]).join(name)
}

/// All of a file of the backups that is no longer than `limit`, which is the
/// most the app writes there: whatever else has that name is not read into
/// memory. Such a one is [`ErrorKind::FileTooLarge`].
pub(super) fn read_within(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    read_open(File::open(path)?, limit)
}

/// As [`read_within`], of a file that is open.
pub(super) fn read_open(file: File, limit: u64) -> io::Result<Vec<u8>> {
    if file.metadata()?.len() > limit {
        return Err(ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::new();
    // It may grow meanwhile.
    file.take(limit + 1).read_to_end(&mut bytes)?;
    match bytes.len() as u64 > limit {
        true => Err(ErrorKind::FileTooLarge.into()),
        false => Ok(bytes),
    }
}

/// What the piece `id` holds. `None` if it is not there or holds something else.
pub(super) fn read(dir: &Path, id: PieceId) -> Result<Option<Vec<u8>>> {
    let path = path_of(dir, id);
    // How it is stored, and no more than a piece.
    let stored = match read_within(&path, PIECE as u64 + 1) {
        Ok(stored) => stored,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) if error.kind() == ErrorKind::FileTooLarge => return Ok(None),
        Err(error) => return Err(failed(&path, error)),
    };
    Ok(content_of(&stored, id))
}

/// What the drive has of a piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OnDrive {
    Whole,
    /// Not there, or something else.
    Bad,
    /// The drive says that it cannot read it, which can also pass.
    Doubtful,
}

/// What the drive has of the piece `id`. Fails if that cannot be told now.
pub(super) fn on_drive(dir: &Path, id: PieceId) -> Result<OnDrive> {
    let path = path_of(dir, id);
    match past::read_within(&path, PIECE as u64 + 1) {
        Ok(stored) if content_of(&stored, id).is_some() => Ok(OnDrive::Whole),
        Ok(_) => Ok(OnDrive::Bad),
        Err(error) if is_broken(&error) => Ok(OnDrive::Doubtful),
        Err(error) if error.kind() == ErrorKind::FileTooLarge => Ok(OnDrive::Bad),
        // With the drive away nothing is there.
        Err(error) if error.kind() == ErrorKind::NotFound && dir.is_dir() => Ok(OnDrive::Bad),
        Err(error) => Err(failed(&path, error)),
    }
}

/// Whether the drive has the piece `id` as it is to be.
pub(super) fn is_on_drive(dir: &Path, id: PieceId) -> Result<bool> {
    Ok(on_drive(dir, id)? == OnDrive::Whole)
}

/// Whether the drive has the very bytes of the file `from` as the piece `id`.
pub(super) fn is_same_on_drive(from: &Path, dir: &Path, id: PieceId) -> bool {
    let read = |path: &Path| past::read_within(path, PIECE as u64 + 1);
    matches!((read(from), read(&path_of(dir, id))), (Ok(from), Ok(there)) if from == there)
}

/// Whether what is `stored` like this is the piece `id`.
pub(super) fn is_sound(stored: &[u8], id: PieceId) -> bool {
    content_of(stored, id).is_some()
}

/// What the piece `id` holds that is `stored` like this, if it is that piece.
fn content_of(stored: &[u8], id: PieceId) -> Option<Vec<u8>> {
    let content = match stored.split_first() {
        Some((&PLAIN, content)) => Some(content.to_vec()),
        Some((&DEFLATED, packed)) => inflated(packed),
        _ => None,
    };
    content.filter(|content| PieceId::of(content) == id)
}

/// `None` if it is not deflated, or is more than a piece holds.
fn inflated(packed: &[u8]) -> Option<Vec<u8>> {
    let mut content = vec![0; PIECE];
    let mut state = Decompress::new(false);
    let status = state.decompress(packed, &mut content, FlushDecompress::Finish);
    if !matches!(status, Ok(Status::StreamEnd)) {
        return None;
    }
    content.truncate(state.total_out() as usize);
    Some(content)
}

/// Makes pieces smaller. One for each thread, as it is large.
pub(super) struct Packer {
    state: Compress,
    packed: Vec<u8>,
}

impl Packer {
    pub(super) fn new() -> Packer {
        Packer {
            // Worlds are mostly compressed already, so more work gains little.
            state: Compress::new(Compression::fast(), false),
            packed: vec![0; PIECE],
        }
    }

    /// `content` deflated, if that is shorter.
    fn pack(&mut self, content: &[u8]) -> Option<&[u8]> {
        self.state.reset();
        let room = &mut self.packed[..content.len().saturating_sub(1)];
        let status = self.state.compress(content, room, FlushCompress::Finish);
        // Otherwise it did not fit.
        matches!(status, Ok(Status::StreamEnd))
            .then(|| &self.packed[..self.state.total_out() as usize])
    }
}

/// Where a new backup puts its pieces.
pub(super) struct Writer<'a> {
    dir: PathBuf,
    /// What the lists use.
    uses: Uses,
    /// What of the pieces that are there is read before it is used again.
    trust: Trust,
    tells: Tells<'a>,
    room: &'a Room<'a>,
    state: Mutex<Stored>,
}

/// Whom a writer tells of what it does.
#[derive(Clone, Copy)]
pub(super) struct Tells<'a> {
    /// Called before and after a piece is written again that may be of another backup too.
    pub(super) raise: &'a (dyn Fn() + Sync),
    /// Called with each piece that was read from the drive itself.
    pub(super) read: &'a (dyn Fn(PieceId) + Sync),
}

/// What is known of the pieces that the lists use.
#[derive(Default)]
pub(super) struct Uses {
    pub(super) pieces: HashSet<PieceId>,
    /// Something held a list just now, so what it uses is not among them. It can have
    /// been looked at.
    pub(super) misses_some: bool,
}

/// How far the pieces that are there are trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trust {
    /// Those that a list uses are what they were.
    Used,
    /// Each is read before it is used.
    Read,
    /// It is read from the drive itself.
    Drive,
}

struct Stored {
    /// What the pieces that are there take on the disk.
    bytes: HashMap<PieceId, u64>,
    /// Those one thread has seen to, or is seeing to. If it fails, so does the
    /// whole backup.
    claimed: HashSet<PieceId>,
}

impl<'a> Writer<'a> {
    pub(super) fn new(
        dir: PathBuf,
        uses: Uses,
        trust: Trust,
        room: &'a Room<'a>,
        tells: Tells<'a>,
    ) -> Result<Writer<'a>> {
        let there = look(&dir)?.pieces;
        Ok(Writer {
            dir,
            uses,
            trust,
            tells,
            room,
            state: Mutex::new(Stored {
                bytes: there
                    .into_iter()
                    .map(|piece| (piece.id, piece.bytes))
                    .collect(),
                claimed: HashSet::new(),
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, Stored> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether all of these are there, as far as their sizes tell.
    pub(super) fn has(&self, pieces: &[PieceId]) -> bool {
        let state = self.state();
        pieces
            .iter()
            .all(|id| state.bytes.get(id).is_some_and(|bytes| *bytes > 1))
    }

    /// Sees to it that `content` is stored, on the disk and under its name.
    pub(super) fn put(&self, content: &[u8], packer: &mut Packer) -> Result<PieceId> {
        let id = PieceId::of(content);
        let there = {
            let mut state = self.state();
            if !state.claimed.insert(id) {
                return Ok(id);
            }
            state.bytes.get(&id).copied()
        };
        if there.is_some_and(|bytes| bytes > 1) {
            // One that no list uses may be there in name only, after a power cut.
            // What cannot be read at all is written again too.
            let is_whole = match self.trust {
                Trust::Used if self.uses.pieces.contains(&id) => true,
                Trust::Used | Trust::Read => matches!(read(&self.dir, id), Ok(Some(_))),
                Trust::Drive => {
                    let is_whole = matches!(is_on_drive(&self.dir, id), Ok(true));
                    if is_whole {
                        (self.tells.read)(id);
                    }
                    is_whole
                }
            };
            if is_whole {
                return Ok(id);
            }
        }
        let (how, bytes) = match packer.pack(content) {
            Some(packed) => (DEFLATED, packed),
            None => (PLAIN, content),
        };
        let is_of_another = self.uses.pieces.contains(&id) || self.uses.misses_some;
        if is_of_another {
            (self.tells.raise)();
        }
        let written = self.write(id, how, bytes);
        if is_of_another {
            (self.tells.raise)();
        }
        written?;
        let mut state = self.state();
        state.bytes.insert(id, bytes.len() as u64 + 1);
        Ok(id)
    }

    fn write(&self, id: PieceId, how: u8, bytes: &[u8]) -> Result<()> {
        let path = path_of(&self.dir, id);
        let folder = path.parent().unwrap_or(&self.dir);
        make_folder(folder)?;
        let _held = hold_folder(folder)?;
        let write = || {
            let _taken = self.room.take(bytes.len() as u64 + 1)?;
            let mut temp = NamedTempFile::new_in(long_path(folder)?)?;
            temp.write_all(&[how])?;
            reached(Moment::PieceHalfWritten);
            temp.write_all(bytes)?;
            temp.as_file().sync_all()?;
            reached(Moment::PieceUnnamed);
            persist(temp, &path)
        };
        write().map_err(|error| unwritten(&path, error))
    }

    /// What those of `pieces` take that no list used before.
    pub(super) fn new_bytes(&self, pieces: &HashSet<PieceId>) -> u64 {
        let state = self.state();
        pieces
            .difference(&self.uses.pieces)
            .filter_map(|id| state.bytes.get(id))
            .sum()
    }
}

/// Makes `folder` unless it is there. The one it is in is not made: on a drive that
/// was unplugged none is. A link that is there is refused.
pub(super) fn make_folder(folder: &Path) -> Result<()> {
    match std::fs::create_dir(folder) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(unwritten(folder, error)),
        _ => refuse_link(folder),
    }
}

/// Why something at `path` in the backup folder could not be written.
pub(super) fn unwritten(path: &Path, error: io::Error) -> Error {
    match error.kind() {
        ErrorKind::StorageFull => Error::DiskFull { need: None },
        _ => failed(path, error),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;

    const NOBODY: Tells = Tells {
        raise: &|| (),
        read: &|_| (),
    };

    fn writer<'a>(dir: &Path, room: &'a Room<'a>) -> Writer<'a> {
        let uses = Uses::default();
        Writer::new(dir.to_path_buf(), uses, Trust::Used, room, NOBODY).unwrap()
    }

    #[test]
    fn only_what_shrinks_is_stored_deflated() {
        let dir = tempfile::tempdir().unwrap();
        let room = Room::default();
        let pieces = writer(dir.path(), &room);
        let mut packer = Packer::new();
        let hashes: Vec<u8> = (0..PIECE as u32 / 32)
            .flat_map(|number| PieceId::of(&number.to_le_bytes()).0)
            .collect();
        for (content, how) in [
            (vec![0; PIECE], DEFLATED),
            (b"abcabcabcabcabcabcabcabcabcabc".to_vec(), DEFLATED),
            (hashes, PLAIN),
            (vec![7], PLAIN),
        ] {
            let id = pieces.put(&content, &mut packer).unwrap();
            let stored = std::fs::read(path_of(dir.path(), id)).unwrap();
            assert_eq!(stored[0], how);
            assert!(stored.len() <= content.len() + 1);
            assert_eq!(read(dir.path(), id).unwrap(), Some(content));
        }
    }

    /// Neither a look that began before it is written nor one that saw only a part of that
    /// may count: what the others that use it have is another thing by then.
    #[test]
    fn the_number_goes_up_before_a_shared_piece_is_written_and_after() {
        let dir = tempfile::tempdir().unwrap();
        let room = Room::default();
        let id = PieceId::of(b"one");
        let path = path_of(dir.path(), id);
        let seen = Mutex::new(Vec::new());
        let raise = || seen.lock().unwrap().push(std::fs::read(&path).ok());
        let put = |is_used: bool| {
            let mut uses = Uses::default();
            if is_used {
                uses.pieces.insert(id);
            }
            let tells = Tells {
                raise: &raise,
                ..NOBODY
            };
            let pieces = Writer::new(dir.path().to_path_buf(), uses, Trust::Drive, &room, tells);
            pieces.unwrap().put(b"one", &mut Packer::new()).unwrap();
            std::mem::take(&mut *seen.lock().unwrap())
        };
        assert_eq!(put(false), []);
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"\0two").unwrap();
        assert_eq!(put(true), [Some(b"\0two".to_vec()), Some(whole)]);
        // It is whole, so nothing is written.
        assert_eq!(put(true), []);
    }

    #[test]
    fn a_piece_that_holds_too_much_or_too_little_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let mut packer = Packer::new();
        let whole = vec![0; PIECE];
        let packed = packer.pack(&whole).unwrap().to_vec();
        assert_eq!(inflated(&packed), Some(whole));
        assert_eq!(inflated(&packed[..packed.len() - 1]), None);

        let mut state = Compress::new(Compression::fast(), false);
        let mut packed = vec![0; PIECE];
        state
            .compress(&[0; PIECE + 1], &mut packed, FlushCompress::Finish)
            .unwrap();
        assert_eq!(inflated(&packed[..state.total_out() as usize]), None);
        assert_eq!(read(dir.path(), PieceId::of(b"x")).unwrap(), None);
    }

    #[test]
    fn a_file_that_is_longer_than_a_piece_can_be_is_none() {
        let dir = tempfile::tempdir().unwrap();
        // What it holds is what its name says, but no piece is that long.
        let content = vec![7; PIECE + 1];
        let id = PieceId::of(&content);
        let path = path_of(dir.path(), id);
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [&[PLAIN][..], &content].concat()).unwrap();
        assert!(read(dir.path(), id).unwrap().is_none());
        // The longest there is.
        let content = vec![7; PIECE];
        let id = PieceId::of(&content);
        let path = path_of(dir.path(), id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [&[PLAIN][..], &content].concat()).unwrap();
        assert!(read(dir.path(), id).unwrap() == Some(content));
    }

    #[test]
    fn a_piece_that_the_drive_has_otherwise_is_told_from_one_that_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let room = Room::default();
        let pieces = writer(dir.path(), &room);
        let id = pieces.put(b"one", &mut Packer::new()).unwrap();
        let is_there = || is_on_drive(dir.path(), id);
        let asked = past::tests::asked_in(dir.path());
        assert!(is_there().unwrap());
        assert_eq!(past::tests::asked_in(dir.path()), asked + 1);
        assert!(!is_on_drive(dir.path(), PieceId::of(b"two")).unwrap());
        let path = path_of(dir.path(), id);
        let whole = std::fs::read(&path).unwrap();
        for bad in [&b"\0two"[..], &whole[..whole.len() - 1], b""] {
            std::fs::write(&path, bad).unwrap();
            assert!(!is_there().unwrap());
        }
        std::fs::write(&path, &whole).unwrap();
        let held = OpenOptions::new().read(true).share_mode(0).open(&path);
        assert!(is_there().is_err());
        drop(held);
        assert!(is_there().unwrap());
    }

    #[test]
    fn a_name_is_written_in_one_way() {
        let id = PieceId::of(b"");
        let text = id.to_string();
        assert_eq!(
            text,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(PieceId::parse(&text), Some(id));
        for other in [&text[1..], &text.to_uppercase(), &"../a".repeat(16), ""] {
            assert_eq!(PieceId::parse(other), None);
        }
    }
}
