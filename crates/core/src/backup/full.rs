//! The whole backups, one zip of the server folder each, and the export of an
//! automatic backup as such a zip. Any program that opens zips opens them.
//!
//! What is said about a whole backup is in the comment of its zip. The note comes
//! last there, in room that is kept for the longest one, so that it can be changed
//! where it is: if that is cut short, nothing but the note is harmed.
//!
//! Nothing that is read from a zip is trusted.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, BufReader, BufWriter, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use zip::result::ZipError;
use zip::write::{ExtendedFileOptions, FileOptions, SimpleFileOptions};
use zip::{CompressionMethod, DateTime, ExtraField, ZipArchive, ZipWriter};

use super::auto::{
    MAX_MILLIS, Meter, Untaken, fill, from_millis, from_ticks, gather, is_as_read, name_of, open,
    order, settle, take, to_millis,
};
use super::past::Past;
use super::pieces::{self, UNFINISHED, make_folder, unwritten};
use super::place::{BadPlace, Home};
use super::room::{Room, Roomed};
use super::world::{self, Seen, Worlds, WorldsWhole, is_below, may_be_left_out};
use super::{BackupInfo, Cause, Contents, Entry, EntryKind, Listing, Progress};
use crate::config::world_path;
use crate::content::{CARRIED, MAX_CARRIED};
use crate::files::handles::{
    self, Identity, Marks, failed, hold, is_link, marks_of, open_to_delete, stamp_of, thing_of,
};
use crate::http::{long_path, write_error_to_error};
use crate::java::Places;
use crate::model::{Server, ServerKind};
use crate::paths::{is_file_name, is_stored_name};
use crate::schedule::{Clock, WindowsClock};
use crate::store::persist_if;
use crate::together::give_way;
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
/// The most files a comment names as left out.
const MAX_LEFT_OUT: usize = 500;
/// More than any disk holds. Sizes that add up to no more can be counted with.
const MAX_BYTES: u64 = u64::MAX / 4;
/// From this size on a file is written as one that may pass 4 GB, also when
/// packing makes it larger.
const LARGE: u64 = 0xF000_0000;
/// The extra field of a zip that holds times as Windows counts them.
const NTFS_TIMES: u16 = 0x000A;
const CHUNK: usize = 256 * 1024;
/// How the names of zips end that are still written, and how many random letters
/// and digits are before that.
const PART: &str = ".part";
const RANDOM: usize = 6;

/// What came of a whole backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullMade {
    pub info: BackupInfo,
    /// The links in the server folder, which were not followed.
    pub links_left_out: Vec<String>,
    /// The files of a running server that it could not take.
    pub left_out: Vec<String>,
}

/// The marks of the files as a backup read them.
pub(crate) type Marked = BTreeMap<String, Marks>;

/// A backup that was made, and which file it is, if that can be told.
pub(super) type Packed = (FullMade, Marked, Option<Identity>);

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
    /// What is on the disk but not in the zip. A zip that says nothing of it left out
    /// nothing.
    #[serde(default)]
    left_out: Vec<String>,
    /// The zip holds, under [`CARRIED`], what the app noted of the contents
    /// of the server. In a zip that does not say so, a file of that name is
    /// one of the server's as any other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    carried: bool,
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
        let is_place = |path: &String| path.split('/').all(is_stored_name);
        let sound = about.schema == SCHEMA
            && about.at <= MAX_MILLIS
            && world_path(&about.level_name).as_ref() == Some(&about.level_name)
            && about.worlds.iter().all(is_place)
            && about.left_out.len() <= MAX_LEFT_OUT
            && about.left_out.iter().all(is_place);
        sound.then_some(about)
    }

    fn info(self, id: String, on_disk: u64, stamp: String) -> BackupInfo {
        BackupInfo {
            id,
            at: from_millis(self.at),
            cause: self.cause,
            note: shortened(&self.note),
            kind: self.kind,
            game: self.game,
            new_bytes: on_disk,
            whole_bytes: self.bytes,
            left_out: self.left_out.len(),
            kept: false,
            stamp,
        }
    }
}

impl Home {
    /// Makes a whole backup: a zip of all that is in the server folder, but the
    /// `session.lock` of the worlds and what the app itself is putting together.
    /// Links are not followed. The zip gets its name when all of it was read back.
    ///
    /// Of a `running` server, a file outside the worlds that a plugin keeps from
    /// being read, or keeps writing, is left out and named. Every other such file
    /// fails the backup.
    ///
    /// The caller has stopped the server from saving, or keeps it from starting,
    /// and gives the worlds as `world::find` does. What a server only appends to,
    /// its logs, is taken as far as it went when it was opened. The progress
    /// counts every byte twice: when it is packed and when it is read back.
    ///
    /// `carried` is what the app notes of the contents of the server, which
    /// the zip holds under a name of its own and says so. Nothing is written
    /// into the folder, and if the folder has something of that name, that
    /// goes in instead.
    #[expect(clippy::too_many_arguments)]
    pub fn back_up_whole(
        &self,
        server: &Server,
        worlds: &Worlds,
        running: bool,
        cause: Cause,
        note: &str,
        at: SystemTime,
        carried: Option<&[u8]>,
        p: &Progress,
    ) -> Result<FullMade> {
        let (settle, room) = (&File::sync_all, Room::default());
        self.back_up_whole_with(
            server, worlds, running, cause, note, at, carried, p, settle, &room,
        )
        .map(|(made, ..)| made)
    }

    /// `settle` puts the zip on the disk once it has its name, so that a test can have
    /// that fail. What `room` does not have is not written.
    #[expect(clippy::too_many_arguments, reason = "all of it is one backup")]
    pub(super) fn back_up_whole_with(
        &self,
        server: &Server,
        worlds: &Worlds,
        running: bool,
        cause: Cause,
        note: &str,
        at: SystemTime,
        carried: Option<&[u8]>,
        p: &Progress,
        settle: &(dyn Fn(&File) -> io::Result<()> + Sync),
        room: &Room,
    ) -> Result<Packed> {
        if server.config.id != self.server {
            return Err(Error::BackupPlace(BadPlace::OtherServer));
        }
        let _changing = self.change();
        let folder = self.manual();
        make_folder(&folder)?;
        let _manual = self
            .hold_manual()?
            .ok_or(Error::BackupPlace(BadPlace::Missing))?;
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
            left_out: Vec::new(),
            carried: false,
            note: shortened(note),
        };
        let left = LeftOut::new(running, &worlds.folders);
        in_background(|| {
            pack_server(
                &folder, &root, worlds, left, about, carried, p, settle, room,
            )
        })
    }

    /// The whole backups, and what they take with what is left of unfinished ones.
    /// A zip that is not a backup of this server counts as unreadable.
    pub fn full_listing(&self) -> Result<Listing> {
        let mut listing = Listing::default();
        let Some(_manual) = self.hold_manual()? else {
            return Ok(listing);
        };
        for (path, bytes) in pieces::entries(&self.manual())? {
            let name = name_of(&path);
            if is_zip(&name) {
                match self.about(&path) {
                    Ok(Some((about, stamp))) => {
                        listing.backups.push(about.info(name, bytes, stamp));
                    }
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

    /// The whole backups to take along to another folder, with their sizes. Fails
    /// rather than leave one of ours behind: a zip that cannot be read may be one,
    /// and one named as the app names them that does not say what it is was one.
    pub(super) fn full_to_move(&self) -> Result<Vec<(String, u64)>> {
        let mut zips = Vec::new();
        let Some(_manual) = self.hold_manual()? else {
            return Ok(zips);
        };
        for (path, bytes) in pieces::entries(&self.manual())? {
            let name = name_of(&path);
            if !is_zip(&name) {
                continue;
            }
            let comment = open(&path).and_then(|file| comment_of(&file));
            let comment = comment.map_err(|error| failed(&path, error))?;
            match comment.and_then(|(_, comment)| About::from_comment(&comment)) {
                Some(about) if about.server == self.server => zips.push((name, bytes)),
                None if is_named_by_us(&name) => return Err(Error::BackupDamaged(name)),
                _ => {}
            }
        }
        Ok(zips)
    }

    /// Every file of a whole backup, and the worlds as they were then. Paths that
    /// lead out of a folder, or that Windows cannot take, are
    /// [`Error::NameUnkept`], and two that Windows takes for one
    /// [`Error::NamesAlike`].
    pub fn full_contents(&self, id: &str) -> Result<Box<dyn Contents>> {
        let _manual = self.hold_manual()?;
        let path = self.zip_path(id)?;
        // What is said of it and what is in it are read from this one file.
        let file = open(&path).map_err(|error| unopened(id, &path, error))?;
        let about = ours(id, &path, self.about_in(&file))?;
        let made = from_millis(about.at);
        let stamp = file.metadata().map_err(|error| failed(&path, error))?;
        let stamp = shown_as(&stamp);
        let mut contents = ZipContents::read(file, id, made, about.left_out)?;
        // Putting back a world that is not there would only take the one away.
        if !about.worlds.iter().all(|world| contents.has_folder(world)) {
            return Err(Error::BackupDamaged(id.to_string()));
        }
        contents.worlds = about.worlds;
        contents.level_name = about.level_name;
        contents.kind = Some(about.kind);
        contents.carries = about.carried;
        contents.stamp = stamp;
        Ok(Box::new(contents))
    }

    /// What the app had noted of the contents of the server, as a whole backup
    /// holds it. `None` if it holds nothing of that.
    pub(crate) fn full_carried(&self, id: &str) -> Result<Option<Vec<u8>>> {
        let mut contents = self.full_contents(id)?;
        if !contents.carries() {
            return Ok(None);
        }
        let at = contents.entries().iter().position(|one| {
            let fits = matches!(one.kind, EntryKind::File { size, .. } if size <= MAX_CARRIED);
            fits && one.path == CARRIED
        });
        let at = at.ok_or_else(|| Error::BackupDamaged(id.to_string()))?;
        let mut bytes = Vec::new();
        contents.copy(at, &mut bytes)?;
        Ok(Some(bytes))
    }

    pub fn delete_full(&self, id: &str) -> Result<()> {
        self.delete_full_if(id, |_, _| true)
    }

    /// Deletes a whole backup if `may_go` says so of its file.
    fn delete_full_if(
        &self,
        id: &str,
        may_go: impl FnOnce(&File, &Metadata) -> bool,
    ) -> Result<()> {
        let _changing = self.change();
        let _manual = self.hold_manual()?;
        let path = self.zip_path(id)?;
        // Nobody else can write to it, rename or delete it while this is open.
        let held = open_to_delete(&path).map_err(|error| match error {
            Error::Io { source, .. } if source.kind() == ErrorKind::NotFound => {
                Error::UnknownBackup(id.to_string())
            }
            error => error,
        })?;
        let meta = held.metadata().map_err(|error| failed(&path, error))?;
        if !may_go(&held, &meta) {
            return Ok(());
        }
        let about = if meta.file_type().is_symlink() {
            Ok(None)
        } else if is_link(&meta) {
            // What OneDrive has to fetch first cannot be read through `held`.
            open(&path).and_then(|file| self.about_in(&file))
        } else {
            self.about_in(&held)
        };
        ours(id, &path, about)?;
        handles::remove(held, &path)
    }

    /// Deletes the backup that was `made` just now as this `file` and is not to be. Another
    /// one that came in its place stays.
    pub(super) fn discard_full(&self, made: &BackupInfo, file: Option<Identity>) -> Result<()> {
        let is_it = |held: &File, meta: &Metadata| {
            let is_file = file.is_none_or(|file| thing_of(held).is_ok_and(|now| now == file));
            is_file && shown_as(meta) == made.stamp
        };
        match self.delete_full_if(&made.id, is_it) {
            Err(Error::UnknownBackup(_)) => Ok(()),
            done => done,
        }
    }

    /// Changes the note of a whole backup, of which 200 characters are kept. The
    /// zip is not written again.
    pub fn set_note(&self, id: &str, note: &str) -> Result<()> {
        let _changing = self.change();
        let _manual = self.hold_manual()?;
        let path = self.zip_path(id)?;
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(Error::UnknownBackup(id.to_string()));
        }
        // Looked at and written through this one handle, while nobody else writes
        // to the file or renames it.
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .map_err(|error| unopened(id, &path, error))?;
        ours(id, &path, self.about_in(&file))?;
        let damaged = || Error::BackupDamaged(id.to_string());
        let unwritable = |error| failed(&path, error);
        let (at, comment) = comment_of(&file).map_err(unwritable)?.ok_or_else(damaged)?;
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
        let Some(_manual) = self.hold_manual()? else {
            return Ok(freed);
        };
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

    /// Holds the `manual` folder, so that it stays the plain folder it is: through
    /// a link, what is written and removed here would be somewhere else. `None`
    /// if it is not there.
    pub(super) fn hold_manual(&self) -> Result<Option<File>> {
        match hold(&self.manual()) {
            Ok(held) => Ok(Some(held)),
            Err(Error::Link { .. }) => Err(Error::BackupPlace(BadPlace::Link)),
            Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// What the zip open as `file` says of itself, if it is a backup of this server.
    fn about_in(&self, file: &File) -> io::Result<Option<About>> {
        Ok(comment_of(file)?
            .and_then(|(_, comment)| About::from_comment(&comment))
            .filter(|about| about.server == self.server))
    }

    /// The same of the zip at `path`, with its [`BackupInfo::stamp`].
    fn about(&self, path: &Path) -> io::Result<Option<(About, String)>> {
        let file = open(path)?;
        let stamp = shown_as(&file.metadata()?);
        Ok(self.about_in(&file)?.map(|about| (about, stamp)))
    }

    /// Where the zip with this id, which comes from outside, would be.
    fn zip_path(&self, id: &str) -> Result<PathBuf> {
        if !is_file_name(id) || !is_zip(id) {
            return Err(Error::UnknownBackup(id.to_string()));
        }
        Ok(self.manual().join(id))
    }
}

/// See [`BackupInfo::stamp`].
fn shown_as(meta: &Metadata) -> String {
    format!("{} {}", meta.file_size(), meta.last_write_time())
}

/// Why the zip `id` at `path` could not be opened.
fn unopened(id: &str, path: &Path, error: io::Error) -> Error {
    match error.kind() {
        ErrorKind::NotFound => Error::UnknownBackup(id.to_string()),
        _ => failed(path, error),
    }
}

/// What was read of the zip `id` at `path`, if that is a backup of the server.
fn ours(id: &str, path: &Path, about: io::Result<Option<About>>) -> Result<About> {
    match about {
        Ok(Some(about)) => Ok(about),
        Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(path, error)),
        _ => Err(Error::UnknownBackup(id.to_string())),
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
        let room = Room::default();
        let mut packing = Packing::new(&part, p.cancel, &room);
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
        let part = read_back(part, (&put, &[]), Vec::new(), &meter, p.cancel)?;
        meter.finish();
        // Asked before every try, also while another program has the old one open.
        let go_on = || {
            if p.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            Ok(())
        };
        persist_if(part, to, go_on).map_err(|error| unwritten(to, error))??;
        settle(to);
        Ok(())
    })
}

/// Packs the server folder `root` into a zip in `folder`.
#[expect(clippy::too_many_arguments, reason = "all of it is one backup")]
fn pack_server(
    folder: &Path,
    root: &Path,
    worlds: &Worlds,
    mut left: LeftOut,
    mut about: About,
    carried: Option<&[u8]>,
    p: &Progress,
    settle: &dyn Fn(&File) -> io::Result<()>,
    room: &Room,
) -> Result<Packed> {
    let part = part_in(folder, UNFINISHED)?;
    let meter = Meter::new(p.on);
    let mut packing = Packing::new(&part, p.cancel, room);
    let mut buffer = vec![0; CHUNK];
    let (mut dirs, mut links) = (BTreeSet::new(), BTreeSet::new());
    let all = &worlds.folders;
    let mut whole = WorldsWhole::of(all);
    let still_gone = gather(root, &[String::new()], |mut walked| {
        // It would look like a whole backup without being one.
        whole.look(&walked)?;
        dirs = walked.dirs.into_iter().collect();
        links = walked.links.into_iter().collect();
        packing.follow(root, all, &walked.files)?;
        walked
            .files
            .retain(|(path, _)| !packing.put.contains_key(path) && !left.names.contains(path));
        if walked.files.is_empty() {
            return Ok((false, Vec::new()));
        }
        meter.expect(2 * walked.files.iter().map(|(_, seen)| seen.size).sum::<u64>());
        let mut gone = Vec::new();
        for (path, _) in walked.files {
            let at = world::path_of(root, &path);
            // A log of the server, which it appends to while it runs.
            let is_log = path.split_once('/').is_some_and(|(folder, name)| {
                folder.eq_ignore_ascii_case("logs") && !name.contains('/')
            }) && at
                .extension()
                .is_some_and(|ending| ending.eq_ignore_ascii_case("log"))
                && !worlds.folders.iter().any(|world| is_below(&path, world));
            let taken = take(
                &path,
                &at,
                || {},
                || packing.take_in(&path, &at, is_log, &mut buffer, &meter),
            );
            match taken {
                Ok(Some(())) => {}
                Ok(None) => gone.push(path),
                Err(why) => left.leave(&path, why)?,
            }
        }
        Ok((true, gone))
    })?;
    for name in still_gone {
        left.leave(&name, Error::WorldChanging(name.clone()))?;
    }
    // What is in the zip as a folder needs no naming.
    left.names.retain(|name| !dirs.contains(name));
    // Putting it back would leave nothing in place of the world there is.
    whole.check()?;
    for path in &dirs {
        packing.check()?;
        packing.dir(path)?;
    }
    // What the user has under the name of what the app notes is theirs, and
    // goes in as any other: then nothing that is noted goes with it.
    // So is a link of that name, which is not followed and not taken.
    let is_theirs = |path: &String| is_below(&path.to_lowercase(), CARRIED);
    let there = dirs.iter().chain(packing.put.keys()).chain(&links);
    let theirs = there.chain(&left.names).any(is_theirs);
    if let Some(carried) = carried.filter(|_| !theirs) {
        packing.add(CARRIED, carried, about.at)?;
        about.carried = true;
    }
    about.worlds = worlds.folders.clone();
    about.bytes = packing.put.values().flatten().sum();
    about.left_out = left.names.into_iter().collect();
    let comment = about.to_comment().ok_or_else(|| {
        // Long names can fill it before there are 500.
        let too_long = || unwritten(part.path(), ErrorKind::InvalidData.into());
        left.first.take().unwrap_or_else(too_long)
    })?;
    let marked = std::mem::take(&mut packing.read);
    let put = packing.finish(comment.clone())?;
    let part = read_back(
        part,
        (&put, &comment),
        about.left_out.clone(),
        &meter,
        p.cancel,
    )?;
    meter.finish();
    let on_disk = part
        .as_file()
        .metadata()
        .map_err(|error| failed(part.path(), error))?
        .len();
    let (id, file) = publish(
        part,
        folder,
        from_millis(about.at),
        &comment,
        settle,
        p.cancel,
    )?;
    let left_out = about.left_out.clone();
    let stamp = std::fs::metadata(folder.join(&id)).map(|meta| shown_as(&meta));
    let made = FullMade {
        info: about.info(id, on_disk, stamp.unwrap_or_default()),
        links_left_out: links.into_iter().collect(),
        left_out,
    };
    Ok((made, marked, file))
}

/// The files that a backup goes without.
struct LeftOut<'a> {
    running: bool,
    worlds: &'a [String],
    names: BTreeSet<String>,
    /// Why the first of them is left out.
    first: Option<Error>,
}

impl<'a> LeftOut<'a> {
    fn new(running: bool, worlds: &'a [String]) -> LeftOut<'a> {
        LeftOut {
            running,
            worlds,
            names: BTreeSet::new(),
            first: None,
        }
    }

    /// Leaves out `path`, which could not be taken for `why`. Fails with that
    /// where nothing may be left out.
    fn leave(&mut self, path: &str, why: Error) -> Result<()> {
        // Of a world nothing is missed, nor of what one is in.
        let may = may_be_left_out(self.running, self.worlds, path, &why);
        if !may || self.names.len() == MAX_LEFT_OUT {
            return Err(why);
        }
        self.names.insert(path.to_string());
        self.first.get_or_insert(why);
        Ok(())
    }
}

/// A file in `folder` that a zip is written into before it gets its name. It is
/// removed when dropped.
pub(super) fn part_in(folder: &Path, prefix: &str) -> Result<NamedTempFile> {
    long_path(folder)
        .and_then(|folder| {
            tempfile::Builder::new()
                .prefix(prefix)
                .rand_bytes(RANDOM)
                .suffix(PART)
                .tempfile_in(folder)
        })
        .map_err(|error| unwritten(folder, error))
}

/// Gives a whole backup its name, which is the time on the clock of the PC, with
/// a number if that is taken. Returns the name once the drive has it, with what the zip
/// says of itself, which is `comment`. Not once the user has stopped it.
fn publish(
    mut part: NamedTempFile,
    folder: &Path,
    at: SystemTime,
    comment: &[u8],
    settle: &dyn Fn(&File) -> io::Result<()>,
    cancel: &CancellationToken,
) -> Result<(String, Option<Identity>)> {
    let t = WindowsClock.local(at);
    let stamp = format!(
        "{:04}-{:02}-{:02} {:02}.{:02}.{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    );
    let mut number = 1u32;
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let id = match number {
            1 => format!("{stamp}.zip"),
            _ => format!("{stamp} ({number}).zip"),
        };
        let to = folder.join(&id);
        let target = long_path(&to).map_err(|error| unwritten(&to, error))?;
        match part.persist_noclobber(target) {
            Ok(file) => {
                // The server may be about to go for this one, so its name has to be on
                // the disk too, and the drive to have it there.
                settle(&file).map_err(Error::BackupUnsettled)?;
                let published = thing_of(&file).ok();
                drop(file);
                let zip = Past::open(&to).map_err(|error| failed(&to, error))?;
                let zip = ZipArchive::new(BufReader::new(zip));
                return match zip.is_ok_and(|zip| zip.comment() == comment) {
                    true => Ok((id, published)),
                    false => Err(Error::BackupDamaged(id)),
                };
            }
            Err(taken) if taken.error.kind() == ErrorKind::AlreadyExists => part = taken.file,
            Err(other) => return Err(unwritten(&to, other.error)),
        }
        number += 1;
    }
}

/// Reads the zip that was written to the end of every file, which checks their
/// CRCs, and sees that it holds just what was `put` in, under names that are
/// taken when it is opened again, with those `left_out` beside them, and says of
/// itself what it was given to say. All of it comes from the drive.
fn read_back(
    part: NamedTempFile,
    (put, comment): (&BTreeMap<String, Option<u64>>, &[u8]),
    left_out: Vec<String>,
    meter: &Meter,
    cancel: &CancellationToken,
) -> Result<NamedTempFile> {
    // While it is open here, Windows may answer from its memory.
    let (file, path) = part.into_parts();
    drop(file);
    let name = name_of(&path);
    let unread = |error| failed(&path, error);
    let file = Past::open(&path).map_err(unread)?;
    let mut contents = ZipContents::read(file, &name, SystemTime::UNIX_EPOCH, left_out)?;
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
        || contents.zip.comment() != comment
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
    drop(contents);
    let file = OpenOptions::new().read(true).write(true).open(&path);
    let file = file.map_err(unread)?;
    Ok(NamedTempFile::from_parts(file, path))
}

/// A zip that is being written into a file that has no name yet.
struct Packing<'a> {
    zip: ZipWriter<BufWriter<Roomed<'a, &'a File>>>,
    file: &'a File,
    /// Where the file is, for what goes wrong.
    path: &'a Path,
    cancel: &'a CancellationToken,
    /// What was put in: files with their sizes, folders with none.
    put: BTreeMap<String, Option<u64>>,
    /// The files as they were read.
    read: Marked,
}

impl<'a> Packing<'a> {
    fn new(
        part: &'a NamedTempFile,
        cancel: &'a CancellationToken,
        room: &'a Room<'a>,
    ) -> Packing<'a> {
        let file = part.as_file();
        let to = Roomed { to: file, room };
        Packing {
            zip: ZipWriter::new(BufWriter::with_capacity(CHUNK, to)),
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

    /// Puts `bytes` in as the file `path`, which is none of the server folder.
    fn add(&mut self, path: &str, bytes: &[u8], at: u64) -> Result<()> {
        self.check()?;
        self.start(path, bytes.len() as u64, to_ticks(from_millis(at)))?;
        self.zip
            .write_all(bytes)
            .map_err(|error| unwritten(self.path, error))?;
        self.put.insert(path.to_string(), Some(bytes.len() as u64));
        Ok(())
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
            let (size, modified) = (read.size, read.modified);
            let was = Seen { size, modified };
            let stays = there.get(path.as_str()).is_some_and(|now| {
                !of_a_world() || is_as_read(&world::path_of(root, &path), *now, was)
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
    /// nothing of it is in the zip. A log that only grew counts as unchanged, and
    /// is taken as far as it went.
    fn take_in(
        &mut self,
        path: &str,
        at: &Path,
        is_log: bool,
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
        // Of before it is read: what is written from then on shows in them.
        let marks = marks_of(&file).map_err(Untaken::Unread)?;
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
            let after = stamp_of(&file).map_err(Untaken::Unread)?;
            if !is_log {
                return Ok(after == before);
            }
            let grew = after.file.is_some_and(|(now, _)| now > size);
            // Another file can have its name by now, as when a log is rotated, and
            // that leaves the one that is open as it was.
            let named = open(at).and_then(|file| stamp_of(&file));
            Ok((after == before || grew) && named.map_err(Untaken::Unread)?.id == before.id)
        };
        match copy(self) {
            Ok(true) => {
                self.put.insert(path.to_string(), Some(size));
                self.read
                    .extend(marks.map(|marks| (path.to_string(), marks)));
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

struct ZipContents<R> {
    zip: ZipArchive<BufReader<R>>,
    worlds: Vec<String>,
    level_name: String,
    /// The kind of server it was made of, if whoever read it knows.
    kind: Option<ServerKind>,
    entries: Vec<Entry>,
    /// Where each entry is in the zip.
    places: Vec<usize>,
    left_out: Vec<String>,
    /// It says that it holds what the app noted of the contents.
    carries: bool,
    /// As `BackupInfo::stamp`, if whoever read it knows.
    stamp: String,
}

impl<R: Read + Seek> ZipContents<R> {
    /// Looks at every name and size in the zip, which is called `id` when it is
    /// damaged. What has no time of its own gets `made`. It names no worlds.
    fn read(file: R, id: &str, made: SystemTime, left_out: Vec<String>) -> Result<Self> {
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
            if !path.split('/').all(is_stored_name) {
                return Err(Error::NameUnkept(name.to_string()));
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
        // Nor is anything where a file that was left out is to stay.
        let paths = paths.chain(left_out.iter().map(|path| (Path::new(path), true)));
        // As Windows takes them: none lands on another.
        if let Err(path) = Places::of(paths) {
            return Err(Error::NamesAlike(path.display().to_string()));
        }
        dirs.sort_by(|(a, _), (b, _)| a.path.cmp(&b.path));
        files.sort_by(|(a, _), (b, _)| a.path.cmp(&b.path));
        let (entries, places) = dirs.into_iter().chain(files).unzip();
        Ok(ZipContents {
            zip,
            worlds: Vec::new(),
            level_name: String::new(),
            kind: None,
            entries,
            places,
            left_out,
            carries: false,
            stamp: String::new(),
        })
    }

    fn has_folder(&self, path: &str) -> bool {
        let is_it = |entry: &Entry| entry.kind == EntryKind::Dir && entry.path == path;
        self.entries.iter().any(is_it)
    }
}

impl<R: Read + Seek + Send> Contents for ZipContents<R> {
    fn worlds(&self) -> &[String] {
        &self.worlds
    }

    fn kind(&self) -> Option<ServerKind> {
        self.kind
    }

    fn level_name(&self) -> &str {
        &self.level_name
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn left_out(&self) -> &[String] {
        &self.left_out
    }

    fn carries(&self) -> bool {
        self.carries
    }

    fn stamp(&self) -> &str {
        &self.stamp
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
fn comment_of(mut file: &File) -> io::Result<Option<(u64, Vec<u8>)>> {
    let length = file.seek(SeekFrom::End(0))?;
    let wanted = length.min((END + MAX_COMMENT) as u64);
    file.seek(SeekFrom::Start(length - wanted))?;
    let mut tail = Vec::new();
    Read::take(file, wanted).read_to_end(&mut tail)?;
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

/// Whether it begins as the names that `publish` gives.
fn is_named_by_us(name: &str) -> bool {
    let stamp = "0000-00-00 00.00.00";
    let fits = |(byte, like): (u8, u8)| match like {
        b'0' => byte.is_ascii_digit(),
        _ => byte == like,
    };
    name.len() >= stamp.len() && name.bytes().zip(stamp.bytes()).all(fits)
}

/// A zip that the app is writing, or was when it ended: just the names it gives.
fn is_unfinished(name: &str) -> bool {
    name.strip_prefix(UNFINISHED)
        .and_then(|rest| rest.strip_suffix(PART))
        .is_some_and(|random| {
            random.len() == RANDOM && random.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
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
pub(crate) fn in_background<T: Send>(work: impl FnOnce() -> T + Send) -> T {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn held(name: &str) -> Error {
        Error::InUse {
            name: name.to_string(),
        }
    }

    #[test]
    fn only_a_running_server_goes_without_a_file_and_never_without_one_of_a_world() {
        let worlds = ["world".to_string(), "maps/a".to_string()];
        let mut left = LeftOut::new(true, &worlds);
        left.leave("plugins/a.db", held("a.db")).unwrap();
        // Only its name begins like a world.
        let changing = Error::WorldChanging("worlds/a.db".to_string());
        left.leave("worlds/a.db", changing).unwrap();
        // Also what holds a world.
        for path in ["world", "world/a.db", "maps/a/b", "maps"] {
            assert!(left.leave(path, held(path)).is_err(), "{path}");
        }
        // Another trouble is none to go on from.
        assert!(left.leave("plugins/b.db", Error::Cancelled).is_err());
        let mut stopped = LeftOut::new(false, &worlds);
        assert!(stopped.leave("plugins/a.db", held("a.db")).is_err());
        assert_eq!(
            left.names.into_iter().collect::<Vec<_>>(),
            ["plugins/a.db", "worlds/a.db"]
        );
    }

    #[test]
    fn no_more_than_500_files_are_left_out() {
        let mut left = LeftOut::new(true, &[]);
        for number in 0..500 {
            left.leave(&number.to_string(), held("first")).unwrap();
        }
        let failed = left.leave("500", held("500"));
        assert!(matches!(failed, Err(Error::InUse { name }) if name == "500"));
        assert_eq!(left.names.len(), 500);
    }

    #[test]
    fn what_still_goes_away_the_last_time_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let root = world::resolved(dir.path()).unwrap();
        let mut times = 0;
        let gone = gather(&root, &[String::new()], |_| {
            times += 1;
            Ok((true, vec![format!("journal {times}")]))
        });
        assert_eq!(gone.unwrap(), ["journal 3"]);
    }

    /// It may be all that is left of a server once a restore or another core has taken
    /// its place.
    #[test]
    fn a_zip_is_read_back_from_the_drive_with_what_it_says_of_itself() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let meter = Meter::new(&|_, _| {});
        let read = |said: &[u8], change: &dyn Fn(&Path)| {
            let part = part_in(dir.path(), UNFINISHED).unwrap();
            let room = Room::default();
            let mut packing = Packing::new(&part, &cancel, &room);
            packing.add("a", &[7; 5000], 0).unwrap();
            let put = packing.finish(b"it".to_vec()).unwrap();
            change(part.path());
            read_back(part, (&put, said), Vec::new(), &meter, &cancel).map(drop)
        };
        read(b"it", &|_| {}).unwrap();
        assert_eq!(super::super::past::tests::asked_in(dir.path()), 1);
        let other = |path: &Path| {
            let mut bytes = std::fs::read(path).unwrap();
            let end = bytes.len() - 1;
            bytes[end] = b's';
            std::fs::write(path, bytes).unwrap();
        };
        assert!(matches!(read(b"it", &other), Err(Error::BackupDamaged(_))));
        assert!(read(b"is", &other).is_ok());
    }
}
