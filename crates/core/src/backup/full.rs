//! The whole backups, one zip of the server folder each, and the export of an
//! automatic backup as such a zip. Any program that opens zips opens them.
//!
//! What is said about a whole backup is in the comment of its zip. The note comes
//! last there, in room that is kept for the longest one, so that it can be changed
//! where it is: if that is cut short, nothing but the note is harmed.
//!
//! Nothing that is read from a zip is trusted.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio_util::sync::CancellationToken;
use zip::result::ZipError;
use zip::write::{ExtendedFileOptions, FileOptions, SimpleFileOptions};
use zip::{CompressionMethod, DateTime, ExtraField, ZipArchive, ZipWriter};

use super::auto::{
    MAX_MILLIS, Meter, Untaken, fill, from_millis, from_ticks, gather, give_way, is_as_read,
    name_of, open, order, settle, take, to_millis,
};
use super::pieces::{self, UNFINISHED, make_folder, unwritten};
use super::place::Home;
use super::world::{self, Seen, Worlds, is_below};
use super::{BackupInfo, Cause, Contents, Entry, EntryKind, Listing, Progress};
use crate::config::world_path;
use crate::files::handles::{failed, stamp_of};
use crate::http::{long_path, write_error_to_error};
use crate::java::Places;
use crate::model::{Server, ServerKind};
use crate::paths::is_file_name;
use crate::schedule::{Clock, WindowsClock};
use crate::store::persist;
use crate::{Error, Result};

const SCHEMA: u32 = 1;
/// How long a note can be, in characters.
const MAX_NOTE: usize = 200;
/// The most such a note takes in a comment: `\u0001` for each character.
const NOTE_ROOM: usize = 6 * MAX_NOTE;
/// Where the note begins in a comment. A quote inside a string is written `\"`,
/// so nothing before the note can hold this.
const NOTE: &[u8] = br#","note":""#;
/// The record at the end of a zip, without its comment, and how it begins.
const END: usize = 22;
const END_MARK: &[u8] = b"PK\x05\x06";
const MAX_COMMENT: usize = u16::MAX as usize;
/// More than any disk holds. Sizes that add up to no more can be counted with.
const MAX_BYTES: u64 = u64::MAX / 4;
/// From this size on a file is written as one that may pass 4 GB, also when
/// packing makes it larger.
const LARGE: u64 = 0xF000_0000;
/// The extra field of a zip that holds times as Windows counts them.
const NTFS_TIMES: u16 = 0x000A;
const CHUNK: usize = 256 * 1024;
/// How the names of zips end that are still written.
const PART: &str = ".part";

/// What came of a whole backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullMade {
    pub info: BackupInfo,
    /// The links in the server folder, which were not followed.
    pub links_left_out: Vec<String>,
}

/// What the comment of a whole backup says.
#[derive(Serialize, Deserialize)]
struct About {
    schema: u32,
    /// The id of the server.
    server: String,
    kind: ServerKind,
    game: String,
    /// In milliseconds since 1970.
    at: u64,
    cause: Cause,
    worlds: Vec<String>,
    level_name: String,
    /// The size of all the files.
    bytes: u64,
    /// Last, so that a change of it that is cut short harms nothing before.
    note: String,
}

impl About {
    /// `None` if it does not fit into a comment.
    fn to_comment(&self) -> Option<Vec<u8>> {
        let mut comment = serde_json::to_vec(self).ok()?;
        let start = find(&comment, NOTE)? + NOTE.len();
        // The longest note with its closing quote and brace.
        comment.resize(start + NOTE_ROOM + 2, b' ');
        (comment.len() <= MAX_COMMENT).then_some(comment)
    }

    /// `None` if it is not a comment of this version of the app, or says what
    /// cannot be.
    fn from_comment(comment: &[u8]) -> Option<About> {
        let about: About = serde_json::from_slice(comment).ok().or_else(|| {
            // A change of the note that was cut short leaves only its end broken.
            let before = &comment[..find(comment, NOTE)?];
            serde_json::from_slice(&[before, NOTE, br#""}"#].concat()).ok()
        })?;
        let is_place = |path: &String| path.split('/').all(is_file_name);
        let sound = about.schema == SCHEMA
            && about.at <= MAX_MILLIS
            && world_path(&about.level_name).as_ref() == Some(&about.level_name)
            && about.worlds.iter().all(is_place);
        sound.then_some(about)
    }

    fn info(self, id: String, on_disk: u64) -> BackupInfo {
        BackupInfo {
            id,
            at: from_millis(self.at),
            cause: self.cause,
            note: shortened(&self.note),
            kind: self.kind,
            game: self.game,
            new_bytes: on_disk,
            whole_bytes: self.bytes,
            kept: false,
        }
    }
}

impl Home {
    /// Makes a whole backup: a zip of all that is in the server folder, but the
    /// `session.lock` of the worlds and what the app itself is putting together.
    /// Links are not followed. The zip gets its name when all of it was read back.
    ///
    /// The caller has stopped the server from saving, or keeps it from starting,
    /// and gives the worlds as `world::find` does. What a server only appends to,
    /// its logs, is taken as far as it went when it was opened. The progress
    /// counts every byte twice: when it is packed and when it is read back.
    pub fn back_up_whole(
        &self,
        server: &Server,
        worlds: &Worlds,
        cause: Cause,
        note: &str,
        at: SystemTime,
        p: &Progress,
    ) -> Result<FullMade> {
        let _changing = self.change();
        let folder = self.manual();
        make_folder(&folder)?;
        // It can take much of the room that this one needs.
        self.remove_unfinished_whole()?;
        let root = world::resolved(&server.dir)?;
        let about = About {
            schema: SCHEMA,
            server: server.config.id.clone(),
            kind: server.config.kind,
            game: server.config.game.clone(),
            at: to_millis(at),
            cause,
            worlds: Vec::new(),
            level_name: worlds.level_name.clone(),
            bytes: 0,
            note: shortened(note),
        };
        in_background(|| pack_server(&folder, &root, worlds, about, p))
    }

    /// The whole backups, and what they take with what is left of unfinished ones.
    /// A zip that is not a backup of this server counts as unreadable.
    pub fn full_listing(&self) -> Result<Listing> {
        let mut listing = Listing::default();
        for (path, bytes) in pieces::entries(&self.manual())? {
            let name = name_of(&path);
            if is_zip(&name) {
                match self.about(&path) {
                    Ok(Some(about)) => listing.backups.push(about.info(name, bytes)),
                    _ => listing.unreadable += 1,
                }
            } else if !is_unfinished(&name) {
                continue;
            }
            listing.bytes += bytes;
        }
        listing
            .backups
            .sort_by(|a, b| (b.at, order(&b.id)).cmp(&(a.at, order(&a.id))));
        Ok(listing)
    }

    /// Every file of a whole backup, and the worlds as they were then. Paths that
    /// lead out of a folder, or that Windows cannot take, are
    /// [`Error::BadName`].
    pub fn full_contents(&self, id: &str) -> Result<Box<dyn Contents>> {
        let (path, about) = self.existing_full(id)?;
        let file = open(&path).map_err(|error| failed(&path, error))?;
        let made = from_millis(about.at);
        let mut contents = ZipContents::read(file, id, made)?;
        // Putting back a world that is not there would only take the one away.
        if !about.worlds.iter().all(|world| contents.has_folder(world)) {
            return Err(Error::BackupDamaged(id.to_string()));
        }
        contents.worlds = about.worlds;
        contents.level_name = about.level_name;
        Ok(Box::new(contents))
    }

    pub fn delete_full(&self, id: &str) -> Result<()> {
        let _changing = self.change();
        let (path, _) = self.existing_full(id)?;
        std::fs::remove_file(&path).map_err(|error| failed(&path, error))
    }

    /// Changes the note of a whole backup, of which 200 characters are kept. The
    /// zip is not written again.
    pub fn set_note(&self, id: &str, note: &str) -> Result<()> {
        let _changing = self.change();
        let (path, _) = self.existing_full(id)?;
        let damaged = || Error::BackupDamaged(id.to_string());
        let unwritable = |error| failed(&path, error);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(unwritable)?;
        let (at, comment) = comment_of(&mut file)
            .map_err(unwritable)?
            .ok_or_else(damaged)?;
        // Nothing before the note is written, not even as it was.
        let start = find(&comment, NOTE).ok_or_else(damaged)? + NOTE.len();
        let quoted = serde_json::to_string(&shortened(note)).map_err(|_| damaged())?;
        let mut rest = [&quoted.as_bytes()[1..], b"}"].concat();
        if start + rest.len() > comment.len() {
            return Err(damaged());
        }
        rest.resize(comment.len() - start, b' ');
        file.seek(SeekFrom::Start(at + start as u64))
            .and_then(|_| file.write_all(&rest))
            .and_then(|()| file.sync_all())
            .map_err(|error| unwritten(&path, error))
    }

    /// Removes the zips that a program was writing when it ended. Returns how many
    /// bytes that freed. Only while nothing is written here.
    pub(super) fn remove_unfinished_whole(&self) -> Result<u64> {
        let mut freed = 0;
        for (path, bytes) in pieces::entries(&self.manual())? {
            let name = name_of(&path);
            if !is_unfinished(&name) {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => freed += bytes,
                Err(error) => {
                    tracing::warn!(file = %name, kind = ?error.kind(), "cannot remove an unfinished zip");
                }
            }
        }
        Ok(freed)
    }

    fn manual(&self) -> PathBuf {
        self.dir().join("manual")
    }

    /// What the zip at `path` says of itself, if it is a backup of this server.
    fn about(&self, path: &Path) -> io::Result<Option<About>> {
        let comment = comment_of(&mut open(path)?)?;
        Ok(comment
            .and_then(|(_, comment)| About::from_comment(&comment))
            .filter(|about| about.server == self.server))
    }

    /// The whole backup of this server with this id, which comes from outside.
    fn existing_full(&self, id: &str) -> Result<(PathBuf, About)> {
        let unknown = || Error::UnknownBackup(id.to_string());
        if !is_file_name(id) || !is_zip(id) {
            return Err(unknown());
        }
        let path = self.manual().join(id);
        match self.about(&path) {
            Ok(Some(about)) => Ok((path, about)),
            Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(&path, error)),
            _ => Err(unknown()),
        }
    }
}

/// Writes what is in a backup as an ordinary zip at `to`, over what may be there.
/// That is only replaced when the zip is whole and was read back. The progress
/// counts every byte twice, for these two.
pub fn export(contents: &mut dyn Contents, to: &Path, p: &Progress) -> Result<()> {
    let folder = match to.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    // Cut so that what is added to it still makes a name.
    let prefix: String = name_of(to).chars().take(100).collect();
    let part = part_in(folder, &format!("{prefix}."))?;
    in_background(|| {
        let meter = Meter::new(p.on);
        let sizes = contents.entries().iter().map(|entry| match entry.kind {
            EntryKind::File { size, .. } => size,
            EntryKind::Dir => 0,
        });
        meter.expect(2 * sizes.sum::<u64>());
        let mut packing = Packing::new(&part, p.cancel);
        for number in 0..contents.entries().len() {
            packing.check()?;
            let Entry { path, kind } = contents.entries()[number].clone();
            let EntryKind::File { size, modified } = kind else {
                packing.dir(&path)?;
                continue;
            };
            packing.start(&path, size, to_ticks(modified))?;
            let mut into = Watched {
                to: &mut packing.zip,
                meter: &meter,
                cancel: p.cancel,
            };
            let copied = contents.copy(number, &mut into);
            packing.check()?;
            copied.map_err(|error| match error {
                // It does not know where it writes to.
                Error::Io { path, source } if path.as_os_str().is_empty() => unwritten(to, source),
                error => error,
            })?;
            packing.put.insert(path, Some(size));
        }
        let put = packing.finish(Vec::new())?;
        read_back(&part, &put, &meter, p.cancel)?;
        meter.finish();
        persist(part, to).map_err(|error| unwritten(to, error))?;
        settle(to);
        Ok(())
    })
}

/// Packs the server folder `root` into a zip in `folder`.
fn pack_server(
    folder: &Path,
    root: &Path,
    worlds: &Worlds,
    mut about: About,
    p: &Progress,
) -> Result<FullMade> {
    let part = part_in(folder, UNFINISHED)?;
    let meter = Meter::new(p.on);
    let mut packing = Packing::new(&part, p.cancel);
    let mut buffer = vec![0; CHUNK];
    let (mut dirs, mut links) = (BTreeSet::new(), BTreeSet::new());
    let still_gone = gather(root, &[String::new()], |mut walked| {
        dirs = walked.dirs.into_iter().collect();
        links = walked.links.into_iter().collect();
        packing.follow(root, &worlds.folders, &walked.files)?;
        walked
            .files
            .retain(|(path, _)| !packing.put.contains_key(path));
        if walked.files.is_empty() {
            return Ok((false, Vec::new()));
        }
        meter.expect(2 * walked.files.iter().map(|(_, seen)| seen.size).sum::<u64>());
        let mut gone = Vec::new();
        for (path, _) in walked.files {
            let at = world::path_of(root, &path);
            // A log of the server, not a file of a world that only looks like one.
            let appended = at
                .extension()
                .is_some_and(|ending| ending.eq_ignore_ascii_case("log"))
                && !worlds.folders.iter().any(|world| is_below(&path, world));
            let taken = take(
                &path,
                &at,
                || {},
                || packing.take_in(&path, &at, appended, &mut buffer, &meter),
            )?;
            if taken.is_none() {
                gone.push(path);
            }
        }
        Ok((true, gone))
    })?;
    if let Some(name) = still_gone.into_iter().next() {
        return Err(Error::WorldChanging(name));
    }
    // It would look like a whole backup without being one.
    let linked = |world: &&String| links.iter().any(|link| is_below(world, link));
    if let Some(world) = worlds.folders.iter().find(linked) {
        return Err(Error::WorldIsLink(world.clone()));
    }
    for path in &dirs {
        packing.check()?;
        packing.dir(path)?;
    }
    about.worlds = worlds.folders.clone();
    about.worlds.retain(|world| dirs.contains(world));
    about.bytes = packing.put.values().flatten().sum();
    let comment = about
        .to_comment()
        .ok_or_else(|| unwritten(part.path(), ErrorKind::InvalidData.into()))?;
    let put = packing.finish(comment)?;
    read_back(&part, &put, &meter, p.cancel)?;
    meter.finish();
    let on_disk = part
        .as_file()
        .metadata()
        .map_err(|error| failed(part.path(), error))?
        .len();
    let id = publish(part, folder, from_millis(about.at))?;
    Ok(FullMade {
        info: about.info(id, on_disk),
        links_left_out: links.into_iter().collect(),
    })
}

/// A file in `folder` that a zip is written into before it gets its name. It is
/// removed when dropped.
fn part_in(folder: &Path, prefix: &str) -> Result<NamedTempFile> {
    long_path(folder)
        .and_then(|folder| {
            tempfile::Builder::new()
                .prefix(prefix)
                .suffix(PART)
                .tempfile_in(folder)
        })
        .map_err(|error| unwritten(folder, error))
}

/// Gives a whole backup its name, which is the time on the clock of the PC, with
/// a number if that is taken. Returns the name.
fn publish(mut part: NamedTempFile, folder: &Path, at: SystemTime) -> Result<String> {
    let t = WindowsClock.local(at);
    let stamp = format!(
        "{:04}-{:02}-{:02} {:02}.{:02}.{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    );
    let mut number = 1u32;
    loop {
        let id = match number {
            1 => format!("{stamp}.zip"),
            _ => format!("{stamp} ({number}).zip"),
        };
        let to = folder.join(&id);
        let target = long_path(&to).map_err(|error| unwritten(&to, error))?;
        match part.persist_noclobber(target) {
            Ok(_) => {
                settle(&to);
                return Ok(id);
            }
            Err(taken) if taken.error.kind() == ErrorKind::AlreadyExists => part = taken.file,
            Err(other) => return Err(unwritten(&to, other.error)),
        }
        number += 1;
    }
}

/// Reads the zip that was written to the end of every file, which checks their
/// CRCs, and sees that it holds just what was `put` in, under names that are
/// taken when it is opened again.
fn read_back(
    part: &NamedTempFile,
    put: &BTreeMap<String, Option<u64>>,
    meter: &Meter,
    cancel: &CancellationToken,
) -> Result<()> {
    let name = name_of(part.path());
    let file = File::open(part.path()).map_err(|error| failed(part.path(), error))?;
    let mut contents = ZipContents::read(file, &name, SystemTime::UNIX_EPOCH)?;
    let found = contents.entries.iter().map(|entry| {
        let size = match entry.kind {
            EntryKind::File { size, .. } => Some(size),
            EntryKind::Dir => None,
        };
        (&entry.path, size)
    });
    let found: BTreeMap<&String, Option<u64>> = found.collect();
    if !found
        .into_iter()
        .eq(put.iter().map(|(path, size)| (path, *size)))
    {
        return Err(Error::BackupDamaged(name));
    }
    for number in 0..contents.entries.len() {
        let mut into = Watched {
            to: io::sink(),
            meter,
            cancel,
        };
        let copied = contents.copy(number, &mut into);
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        copied?;
    }
    Ok(())
}

/// A zip that is being written into a file that has no name yet.
struct Packing<'a> {
    zip: ZipWriter<BufWriter<&'a File>>,
    file: &'a File,
    /// Where the file is, for what goes wrong.
    path: &'a Path,
    cancel: &'a CancellationToken,
    /// What was put in: files with their sizes, folders with none.
    put: BTreeMap<String, Option<u64>>,
    /// The files as they were read.
    read: BTreeMap<String, Seen>,
}

impl<'a> Packing<'a> {
    fn new(part: &'a NamedTempFile, cancel: &'a CancellationToken) -> Packing<'a> {
        let file = part.as_file();
        Packing {
            zip: ZipWriter::new(BufWriter::with_capacity(CHUNK, file)),
            file,
            path: part.path(),
            cancel,
            put: BTreeMap::new(),
            read: BTreeMap::new(),
        }
    }

    fn check(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn dir(&mut self, path: &str) -> Result<()> {
        self.zip
            .add_directory(path, SimpleFileOptions::default())
            .map_err(|error| unzipped(self.path, error))?;
        self.put.insert(path.to_string(), None);
        Ok(())
    }

    /// Begins the file `path` of `size` bytes, last written `modified` as Windows
    /// counts. What is written to the zip next is what it holds.
    fn start(&mut self, path: &str, size: u64, modified: u64) -> Result<()> {
        let t = WindowsClock.local(from_ticks(modified));
        // What a zip program shows: the time on the clock of the PC.
        let shown = DateTime::from_date_and_time(
            u16::try_from(t.year).unwrap_or_default(),
            t.month,
            t.day,
            t.hour,
            t.minute,
            t.second,
        );
        let mut options = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated)
            // Worlds are mostly compressed already, so more work gains little.
            .compression_level(Some(1))
            .last_modified_time(shown.unwrap_or_default())
            .large_file(size >= LARGE);
        // The time to the 100 ns: when last written, read and made.
        let mut times = [&[0; 4][..], &1u16.to_le_bytes(), &24u16.to_le_bytes()].concat();
        times.extend([modified; 3].iter().flat_map(|time| time.to_le_bytes()));
        options
            .add_extra_field(NTFS_TIMES, times, false)
            .and_then(|()| self.zip.start_file(path, options))
            .map_err(|error| unzipped(self.path, error))
    }

    /// Forgets the files that are not among `files` any more, which are there now,
    /// and those of `worlds` that are others by now, to be read again. What else a
    /// server has changes all the time and is left as it was read. The bytes of
    /// what is forgotten stay in the zip, where nothing leads to them.
    fn follow(&mut self, root: &Path, worlds: &[String], files: &[(String, Seen)]) -> Result<()> {
        let there: BTreeMap<&str, Seen> = files
            .iter()
            .map(|(path, now)| (path.as_str(), *now))
            .collect();
        let read = std::mem::take(&mut self.read);
        for (path, read) in read {
            let of_a_world = || worlds.iter().any(|world| is_below(&path, world));
            let stays = there.get(path.as_str()).is_some_and(|now| {
                !of_a_world() || is_as_read(&world::path_of(root, &path), *now, read)
            });
            if stays {
                self.read.insert(path, read);
                continue;
            }
            self.zip
                .hide_file(&path)
                .map_err(|error| unzipped(self.path, error))?;
            self.put.remove(&path);
        }
        Ok(())
    }

    /// Takes back the file that was begun last, of which nothing is left.
    fn abort(&mut self) -> Result<()> {
        self.zip
            .abort_file()
            .map_err(|error| unzipped(self.path, error))?;
        // The zip goes on from where the file began, and what was written after
        // that would be left at its end.
        let mut file = self.file;
        file.stream_position()
            .and_then(|end| file.set_len(end))
            .map_err(|error| unwritten(self.path, error))
    }

    /// Takes the file at `at` in once. `None` if it changed meanwhile, and then
    /// nothing of it is in the zip.
    fn take_in(
        &mut self,
        path: &str,
        at: &Path,
        appended: bool,
        buffer: &mut [u8],
        meter: &Meter,
    ) -> Result<Option<()>, Untaken> {
        self.check()?;
        let mut file = open(at).map_err(Untaken::Unread)?;
        // Asked of the file itself, as for the automatic backups.
        let before = stamp_of(&file).map_err(Untaken::Unread)?;
        let Some((size, modified)) = before.file else {
            // A folder has taken its place.
            return Err(Untaken::Unread(ErrorKind::NotFound.into()));
        };
        self.start(path, size, modified)?;
        let mut copy = |packing: &mut Packing| -> Result<bool, Untaken> {
            let mut left = size;
            while left > 0 {
                packing.check()?;
                let wanted = left.min(buffer.len() as u64) as usize;
                let length = fill(&mut file, &mut buffer[..wanted]).map_err(Untaken::Unread)?;
                if length == 0 {
                    return Ok(false);
                }
                packing
                    .zip
                    .write_all(&buffer[..length])
                    .map_err(|error| unwritten(packing.path, error))?;
                meter.add(length as u64);
                left -= length as u64;
            }
            Ok(appended || stamp_of(&file).map_err(Untaken::Unread)? == before)
        };
        match copy(self) {
            Ok(true) => {
                self.put.insert(path.to_string(), Some(size));
                self.read.insert(path.to_string(), Seen { size, modified });
                Ok(Some(()))
            }
            Ok(false) => {
                self.abort()?;
                Ok(None)
            }
            Err(Untaken::Unread(error)) => {
                self.abort()?;
                Err(Untaken::Unread(error))
            }
            // Nothing of the zip is kept then.
            Err(failed) => Err(failed),
        }
    }

    /// Writes the end of the zip and sees that all of it is on the disk. Returns
    /// what was put in.
    fn finish(mut self, comment: Vec<u8>) -> Result<BTreeMap<String, Option<u64>>> {
        self.check()?;
        let path = self.path;
        self.zip
            .set_raw_comment(comment.into())
            .map_err(|error| unzipped(path, error))?;
        let mut into = self.zip.finish().map_err(|error| unzipped(path, error))?;
        into.flush()
            .and_then(|()| self.file.sync_all())
            .map_err(|error| unwritten(path, error))?;
        Ok(self.put)
    }
}

/// Counts what goes through, and takes no more once the user has stopped it.
struct Watched<'a, W> {
    to: W,
    meter: &'a Meter<'a>,
    cancel: &'a CancellationToken,
}

impl<W: Write> Write for Watched<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let written = self.to.write(bytes)?;
        self.meter.add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

struct ZipContents {
    zip: ZipArchive<BufReader<File>>,
    worlds: Vec<String>,
    level_name: String,
    entries: Vec<Entry>,
    /// Where each entry is in the zip.
    places: Vec<usize>,
}

impl ZipContents {
    /// Looks at every name and size in the zip, which is called `id` when it is
    /// damaged. What has no time of its own gets `made`. It names no worlds.
    fn read(file: File, id: &str, made: SystemTime) -> Result<ZipContents> {
        let damaged = || Error::BackupDamaged(id.to_string());
        let mut zip = ZipArchive::new(BufReader::new(file)).map_err(|_| damaged())?;
        // Of two of one name the reader keeps only the last.
        if zip.has_duplicate_names() {
            return Err(damaged());
        }
        let (mut dirs, mut files) = (Vec::new(), Vec::new());
        let mut bytes = 0u64;
        for number in 0..zip.len() {
            let entry = zip.by_index_raw(number).map_err(|_| damaged())?;
            let name = entry.name().map_err(|_| damaged())?;
            let (path, is_dir) = match name.strip_suffix('/') {
                Some(path) => (path, true),
                None => (&*name, false),
            };
            if !path.split('/').all(is_file_name) {
                return Err(Error::BadName(name.to_string()));
            }
            if entry.is_symlink() || entry.encrypted() {
                return Err(damaged());
            }
            let path = path.to_string();
            if is_dir {
                let kind = EntryKind::Dir;
                dirs.push((Entry { path, kind }, number));
                continue;
            }
            bytes = bytes.saturating_add(entry.size());
            if bytes > MAX_BYTES {
                return Err(damaged());
            }
            let times = entry.extra_data_fields().find_map(|field| match field {
                ExtraField::Ntfs(times) => i64::try_from(times.mtime()).ok(),
                _ => None,
            });
            let kind = EntryKind::File {
                size: entry.size(),
                modified: times.map_or(made, |time| from_ticks(time as u64)),
            };
            files.push((Entry { path, kind }, number));
        }
        let paths = dirs.iter().chain(&files).map(|(entry, _)| {
            let is_file = matches!(entry.kind, EntryKind::File { .. });
            (Path::new(&entry.path), is_file)
        });
        // As Windows takes them: none lands on another.
        if let Err(path) = Places::of(paths) {
            return Err(Error::BadName(path.display().to_string()));
        }
        dirs.sort_by(|(a, _), (b, _)| a.path.cmp(&b.path));
        files.sort_by(|(a, _), (b, _)| a.path.cmp(&b.path));
        let (entries, places) = dirs.into_iter().chain(files).unzip();
        Ok(ZipContents {
            zip,
            worlds: Vec::new(),
            level_name: String::new(),
            entries,
            places,
        })
    }

    fn has_folder(&self, path: &str) -> bool {
        let is_it = |entry: &Entry| entry.kind == EntryKind::Dir && entry.path == path;
        self.entries.iter().any(is_it)
    }
}

impl Contents for ZipContents {
    fn worlds(&self) -> &[String] {
        &self.worlds
    }

    fn level_name(&self) -> &str {
        &self.level_name
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn copy(&mut self, entry: usize, to: &mut dyn Write) -> Result<()> {
        let EntryKind::File { size, .. } = self.entries[entry].kind else {
            return Ok(());
        };
        let damaged = || Error::BackupDamaged(self.entries[entry].path.clone());
        let mut from = self
            .zip
            .by_index(self.places[entry])
            .map_err(|_| damaged())?;
        // One more than it holds, so that the end is reached with room to spare.
        let mut buffer = vec![0; size.saturating_add(1).min(CHUNK as u64) as usize];
        let mut left = size;
        loop {
            // The CRC is checked when the end is reached.
            let length = match from.read(&mut buffer) {
                Ok(0) => break,
                Ok(length) => length,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Err(damaged()),
            };
            // It may unpack to more than it says.
            left = left.checked_sub(length as u64).ok_or_else(damaged)?;
            to.write_all(&buffer[..length])
                .map_err(|error| write_error_to_error(error.kind()))?;
        }
        if left > 0 {
            return Err(damaged());
        }
        Ok(())
    }
}

/// The comment at the end of a zip and where it begins, without reading the rest.
fn comment_of(file: &mut File) -> io::Result<Option<(u64, Vec<u8>)>> {
    let length = file.seek(SeekFrom::End(0))?;
    let wanted = length.min((END + MAX_COMMENT) as u64);
    file.seek(SeekFrom::Start(length - wanted))?;
    let mut tail = Vec::new();
    file.take(wanted).read_to_end(&mut tail)?;
    // The one whose comment ends where the file does.
    let ends_here = |at: &usize| {
        let said = u16::from_le_bytes([tail[at + END - 2], tail[at + END - 1]]);
        tail[*at..].starts_with(END_MARK) && usize::from(said) == tail.len() - at - END
    };
    let found = tail
        .len()
        .checked_sub(END)
        .and_then(|last| (0..=last).rev().find(ends_here));
    Ok(found.map(|at| {
        let comment = tail.split_off(at + END);
        (length - comment.len() as u64, comment)
    }))
}

/// Where `part` begins first in `whole`.
fn find(whole: &[u8], part: &[u8]) -> Option<usize> {
    whole.windows(part.len()).position(|window| window == part)
}

fn shortened(note: &str) -> String {
    note.chars().take(MAX_NOTE).collect()
}

fn is_zip(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ending| ending.eq_ignore_ascii_case("zip"))
}

/// A zip that the app is writing, or was when it ended.
fn is_unfinished(name: &str) -> bool {
    name.starts_with(UNFINISHED) && name.ends_with(PART)
}

/// The time as Windows counts it: 100 ns since 1601.
fn to_ticks(time: SystemTime) -> u64 {
    let since = time.duration_since(from_ticks(0)).unwrap_or_default();
    u64::try_from(since.as_nanos() / 100).unwrap_or(i64::MAX as u64)
}

fn unzipped(path: &Path, error: ZipError) -> Error {
    match error {
        ZipError::Io(source) => unwritten(path, source),
        other => unwritten(path, io::Error::other(other)),
    }
}

/// Does the work on a thread of its own, which lets the game go first.
fn in_background<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let thread = scope.spawn(|| {
            give_way();
            work()
        });
        thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}
