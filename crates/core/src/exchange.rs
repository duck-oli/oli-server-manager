//! Exchanging what is in the folder of a server for something else: a backup
//! that is put back, or another core.
//!
//! That takes away what is there. So what is to come is first put beside it, in
//! `.mcsm-restore\new`, all of it. Only then each thing is moved aside to
//! `.mcsm-restore\old` and what comes into its place. A record in the app's own
//! folder names all of them before the first is moved, and says so once the last
//! is: whenever the program ends, the record tells whether the folder is whole,
//! and if not, how to make it what it was. Until then the server is not started.
//!
//! Nothing but renaming happens between the two, so each thing is either where it
//! was or where it is to be, and never half of it.
//!
//! A server has one such folder and one record, whatever is exchanged in it: only
//! one thing is done with a server at a time.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

use crate::backup::moment::{Moment, reached};
use crate::backup::world::path_of;
use crate::files::RESTORE_DIR;
use crate::files::handles::{
    Identity, Stamp, erase, failed, hold, is_link, keeps_id_on_rename, locate, long_name, move_new,
    open_plain, stamp, stamp_of,
};
use crate::http::long_path;
use crate::paths::is_file_name;
use crate::store::{SERVER_FILE, persist, read_up_to, stage, write_atomic};
use crate::{Error, Result};

/// The folder among the app's records in which it is written down what is being
/// exchanged, for each server in a file of its id.
const RECORDS: &str = "restoring";
const SCHEMA: u32 = 1;
/// More than a record of any server folder takes.
const MAX_RECORD: u64 = 64 * 1024 * 1024;
/// The largest `server.properties` that is read, as where the settings are.
pub(crate) const MAX_SETTINGS: u64 = 5 * 1024 * 1024;
/// In `.mcsm-restore`: what is to come, and what was there.
const NEW: &str = "new";
const OLD: &str = "old";
/// A file that is written there to have all that was moved on the disk.
const SETTLED: &str = "settled";
/// A file there that says which exchange the folder is of, and the most of it
/// that is read.
const MARK: &str = "id";
const MAX_MARK: u64 = 64;
const EULA_FILE: &str = "eula.txt";
pub(crate) const PROPERTIES_FILE: &str = "server.properties";
/// Begins the names of what the app itself puts together in a server folder, which
/// no backup holds and nothing takes away.
const OWN_PREFIX: &str = ".mcsm-";
/// How often it is tried again to move what something holds.
const HELD_POLL: Duration = Duration::from_millis(50);

/// What something is exchanged for, which its record says: by this whoever
/// finds one that was broken off knows what it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Purpose {
    /// A backup is put back. Also what a record says that names nothing: it was
    /// written when nothing else was exchanged.
    #[default]
    Restore,
    /// The server gets another core.
    Core,
}

/// How far an exchange is, told to whoever asked for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SwapStep {
    /// It is written down what is exchanged, and nothing is moved yet.
    Swapping,
    /// The next thing has its turn.
    Unit,
    /// Something was looked at for the last time where it is, and is moved now:
    /// aside, or back to where it was.
    Moving,
    /// All is in its place, or back where it was, and what is left of the
    /// exchange is removed.
    Tidying,
}

/// An exchange in the folder `root` of the server `id`, with its record among
/// the app's own in `state`.
pub(crate) struct Swap<'a> {
    pub(crate) state: &'a Path,
    pub(crate) id: &'a str,
    /// The folder of the server, with no link on the way to it.
    pub(crate) root: &'a Path,
    /// How long it is tried again to move or remove what something holds.
    pub(crate) held_limit: Duration,
}

impl Swap<'_> {
    /// Makes `.mcsm-restore`, which says from then on that it is the app's, and
    /// in it the folder for what is to come, which this returns. Fails if
    /// something of that name is there, which stays. What is put into the folder
    /// goes into the server's by [`Swap::run`], or away by [`Swap::discard`].
    pub(crate) fn new_folder(&self) -> Result<PathBuf> {
        let scratch = self.root.join(RESTORE_DIR);
        // Before anything is there that would be removed if this fails. What is
        // there under that name is not the app's, and stays.
        make_folder(&scratch)?;
        reached(Moment::Begun);
        let new = scratch.join(NEW);
        let made = || {
            // Before anything is unpacked, and long before anything is moved.
            let mark = Uuid::new_v4().to_string();
            note(&scratch.join(MARK), mark.as_bytes())?;
            reached(Moment::Owned);
            make_folder(&new)
        };
        if let Err(error) = made() {
            self.discard();
            return Err(error);
        }
        Ok(new)
    }

    /// Exchanges `units` and writes `files` anew, after [`Swap::new_folder`] and
    /// with all that comes in that folder and on the disk.
    ///
    /// `may_go` is asked of each thing that goes, by the folder it is in and its
    /// place there: right before it is moved aside, in the folder of the server,
    /// and once more where it was put aside, when nothing finds it any more.
    /// If it fails nothing is taken away.
    ///
    /// `Err` is after the folder was made what it was, with nothing left of the
    /// exchange. If not even that could be done it is
    /// [`Error::RestoreUnfinished`], and the server is not started.
    pub(crate) fn run(
        &self,
        purpose: Purpose,
        units: Vec<Unit>,
        files: Vec<Rewritten>,
        may_go: &dyn Fn(&Path, &str) -> Result<()>,
        on_step: &dyn Fn(SwapStep),
    ) -> Result<()> {
        let (id, root, limit) = (self.id, self.root, self.held_limit);
        let unfinished = || Error::RestoreUnfinished(id.to_string());
        let recorded = || {
            // Without a name for its record nothing is exchanged.
            let file = record_file(self.state, id);
            let file = file.ok_or_else(|| Error::BadName(id.to_string()))?;
            let scratch = root.join(RESTORE_DIR);
            // The record is about the folder that says so of itself.
            let mark = mark_in(&scratch)?.ok_or_else(|| Error::Changed {
                name: RESTORE_DIR.to_string(),
            })?;
            let mut record = Record {
                schema: SCHEMA,
                id: mark,
                purpose,
                done: false,
                units,
                files,
            };
            // Which thing each of them is that comes, now that nothing is written
            // to it any more.
            let new = scratch.join(NEW);
            for unit in &mut record.units {
                let comes = unit.comes.as_ref().map(|comes| path_of(&new, comes));
                unit.came = comes.map(|comes| thing_at(&comes)).transpose()?;
            }
            // Also as it is once all is moved: it is read again then as well.
            record.done = true;
            record.to_bytes(&file)?;
            record.done = false;
            write_record(&file, &record)?;
            Ok((file, record))
        };
        let (file, record) = match recorded() {
            Ok(recorded) => recorded,
            Err(error) => {
                // Nothing of the server was touched.
                self.discard();
                return Err(error);
            }
        };
        reached(Moment::Recorded);

        // From here on it goes to its end or back, whoever asks for it to stop.
        on_step(SwapStep::Swapping);
        let mut begun = 0;
        let Err(error) = exchange(root, &record, limit, may_go, on_step, &mut begun) else {
            on_step(SwapStep::Tidying);
            return finish(root, &file, record, limit).map_err(|error| {
                tracing::warn!(server = %id, kind = error.kind(), "cannot note that all is put back");
                unfinished()
            });
        };
        // Only what was begun: what vanished before its turn holds up nothing.
        let back = take_back(root, &record, begun, id, limit, on_step).and_then(|()| {
            on_step(SwapStep::Tidying);
            finish(root, &file, record, limit)
        });
        match back {
            Ok(()) => Err(error),
            Err(why) => {
                tracing::warn!(server = %id, kind = why.kind(), "cannot take back what was put back in part");
                Err(unfinished())
            }
        }
    }

    /// Makes the folder whole again, by the record and by what `.mcsm-restore`
    /// says of itself. Tells what it was for if something was taken back, or
    /// something removed that was only in the way, and `None` if nothing was
    /// left or the folder was whole.
    ///
    /// `may_move` is asked before anything is moved back, and what it gives is
    /// kept until all is: by it the caller keeps the server from being started
    /// or removed meanwhile, or refuses one that runs.
    pub(crate) fn recover<G>(
        &self,
        may_move: impl FnOnce() -> Result<G>,
        on_step: &dyn Fn(SwapStep),
    ) -> Result<Option<Purpose>> {
        let (id, root, limit) = (self.id, self.root, self.held_limit);
        let Some(file) = record_file(self.state, id) else {
            return Ok(None);
        };
        let unfinished = || Error::RestoreUnfinished(id.to_string());
        match standing(&file, id, root) {
            Standing::Clear => Ok(None),
            // Nothing is moved or removed.
            Standing::Unknown => Err(unfinished()),
            // Told this once. Keeping the server from starting would gain nothing.
            Standing::Lost => {
                std::fs::remove_file(&file).map_err(|error| failed(&file, error))?;
                Err(unfinished())
            }
            // Nothing says what it was unpacked for.
            Standing::Whole(None) => Ok(match clear(root, None, limit)? {
                true => Some(Purpose::Restore),
                false => None,
            }),
            Standing::Whole(Some(record)) => {
                finish(root, &file, record, limit)?;
                Ok(None)
            }
            Standing::Open(record) => {
                // Neither started nor removed while its folder is put together.
                let _kept = may_move()?;
                let purpose = record.purpose;
                // Nobody knows how far it got: all of it.
                take_back(root, &record, record.units.len(), id, limit, on_step)?;
                finish(root, &file, record, limit)?;
                Ok(Some(purpose))
            }
        }
    }

    /// Removes what was put together for one that is given up before
    /// [`Swap::run`]. If that fails it goes the next time.
    pub(crate) fn discard(&self) {
        if let Err(error) = clear(self.root, None, self.held_limit) {
            tracing::warn!(
                kind = error.kind(),
                "cannot remove what was unpacked of a backup"
            );
        }
    }
}

/// The servers of which something is written down, by their ids.
pub(crate) fn recorded(state: &Path) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let records = state.join(RECORDS);
    for entry in std::fs::read_dir(records).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let id = name.to_str().and_then(|name| name.strip_suffix(".json"));
        ids.extend(id.map(String::from));
    }
    ids
}

/// What is exchanged in a server folder, written down before the first of it is.
#[derive(Serialize, Deserialize)]
struct Record {
    schema: u32,
    /// Which exchange this is. `.mcsm-restore` says the same of itself, or what
    /// is in it is not what this record is about.
    id: String,
    /// One that was written before there was anything but a backup to put back
    /// does not say.
    #[serde(default)]
    purpose: Purpose,
    /// The folder is whole, with what came or as it was, and all there is left
    /// to do is to remove `.mcsm-restore`.
    done: bool,
    units: Vec<Unit>,
    files: Vec<Rewritten>,
}

/// One file or folder that goes, comes, or both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Unit {
    /// Its place in the server folder, with `/` between the names, spelled as it
    /// is there.
    pub(crate) at: String,
    /// Whether something was there, which is moved aside to the same place in
    /// `old`.
    pub(crate) was_there: bool,
    /// Where what takes its place is in `new`, spelled as it is there. It gets
    /// the last of these names.
    pub(crate) comes: Option<String>,
    /// Which file or folder that is, by what moving it leaves alone, see
    /// `thing_at`: only that very one is moved out of the way again.
    #[serde(default)]
    came: Option<Identity>,
}

impl Unit {
    pub(crate) fn new(at: impl Into<String>, was_there: bool, comes: Option<&str>) -> Unit {
        Unit {
            at: at.into(),
            was_there,
            comes: comes.map(String::from),
            // Noted when it is written down, see `Swap::run`.
            came: None,
        }
    }
}

/// A file that is not exchanged but written anew: the `server.json` when the whole
/// server goes back, and the settings when the world has another name.
#[derive(Serialize, Deserialize)]
pub(crate) struct Rewritten {
    pub(crate) name: String,
    /// `None` if there was none.
    pub(crate) before: Option<Vec<u8>>,
    pub(crate) after: Vec<u8>,
}

impl Record {
    /// What in it cannot be: a place that is not in the server folder or is the
    /// app's own there, a file that is never written anew, or that it is not of
    /// this version of the app.
    fn unsound(&self) -> Option<&str> {
        let is_place = |path: &str| path.split('/').all(is_file_name);
        if self.schema != SCHEMA || Uuid::parse_str(&self.id).is_err() {
            return Some(&self.id);
        }
        for unit in &self.units {
            if !is_place(&unit.at) || is_own(&unit.at) {
                return Some(&unit.at);
            }
            if let Some(comes) = unit.comes.as_ref().filter(|comes| !is_place(comes)) {
                return Some(comes);
            }
        }
        let mut names = self.files.iter().map(|file| file.name.as_str());
        names.find(|name| ![SERVER_FILE, PROPERTIES_FILE].contains(name))
    }

    /// The record that these bytes are, as far as it is taken: by this a record
    /// is read, and nothing else is ever written.
    fn of(bytes: &[u8]) -> Option<Record> {
        if bytes.len() as u64 > MAX_RECORD {
            return None;
        }
        let record: Record = serde_json::from_slice(bytes).ok()?;
        record.unsound().is_none().then_some(record)
    }

    /// As it is written, which is refused if it would not be read again: by such
    /// a record nothing could be taken back.
    fn to_bytes(&self, file: &Path) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self).map_err(|source| Error::Json {
            path: file.to_path_buf(),
            source,
        })?;
        match (Record::of(&bytes), self.unsound()) {
            (Some(_), _) => Ok(bytes),
            (None, Some(name)) => Err(Error::BadName(name.to_string())),
            (None, None) => Err(Error::Io {
                path: file.to_path_buf(),
                source: ErrorKind::FileTooLarge.into(),
            }),
        }
    }
}

/// Where it is written down what is being put back for the server `id`, if that
/// can be the name of a file.
fn record_file(state: &Path, id: &str) -> Option<PathBuf> {
    is_file_name(id).then(|| state.join(RECORDS).join(format!("{id}.json")))
}

/// `None` if there is none. One that cannot be read or understood is
/// [`Error::RestoreUnfinished`]: it may say that the folder is not whole.
fn read_record(file: &Path, id: &str) -> Result<Option<Record>> {
    let unfinished = || Error::RestoreUnfinished(id.to_string());
    let bytes = match read_up_to(file, MAX_RECORD) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unfinished()),
    };
    Record::of(&bytes).map(Some).ok_or_else(unfinished)
}

/// Puts the record where the next start of the app finds it, whatever happens.
fn write_record(file: &Path, record: &Record) -> Result<()> {
    let io = |source| Error::Io {
        path: file.to_path_buf(),
        source,
    };
    let bytes = record.to_bytes(file)?;
    let folder = file.parent().unwrap_or(file);
    std::fs::create_dir_all(folder).map_err(io)?;
    let staged = stage(file, &bytes)?;
    let written = staged.as_file().try_clone().map_err(io)?;
    persist(staged, file).map_err(io)?;
    // Its name too: what is moved next is on another drive, which knows nothing of
    // the order.
    written.sync_all().map_err(io)
}

/// Whether the folder `dir` of the server `id` is between how it was and a backup,
/// or may be for all that can be read: it is not started then. Whoever starts a
/// server, takes a restore back or begins one is told by `standing`.
pub(crate) fn is_unfinished(state: &Path, id: &str, dir: &Path) -> bool {
    let Some(file) = record_file(state, id) else {
        return false;
    };
    match is_there(dir) {
        // Of a folder that is away nothing is asked. The record stays for when
        // it is back.
        Ok(false) => false,
        Ok(true) => !matches!(
            standing(&file, id, dir),
            Standing::Clear | Standing::Whole(_)
        ),
        // Nothing is done in a folder that cannot be looked at, and whoever tries
        // is told why. Only a record says that a restore is unfinished in it.
        Err(_) => !matches!(read_record(&file, id), Ok(None)),
    }
}

/// Whether a record says that a backup is being put back into the folder of the
/// server `id`, or one that cannot be read may say so. What was there may be only
/// in its backups then, wherever its folder is by now.
pub(crate) fn is_open(state: &Path, id: &str) -> bool {
    let Some(file) = record_file(state, id) else {
        return false;
    };
    !matches!(
        read_record(&file, id),
        Ok(None) | Ok(Some(Record { done: true, .. }))
    )
}

/// How far putting a backup back into the folder of a server is.
enum Standing {
    /// Nothing is left of any.
    Clear,
    /// The folder is whole, as it was or as a backup has it, and what is left is
    /// only in the way: a record that says so, or without one what was unpacked
    /// before anything was moved.
    Whole(Option<Record>),
    /// It is to be made what it was, by this record.
    Open(Record),
    /// It was not finished, and `.mcsm-restore` is gone: nothing can be put back
    /// any more.
    Lost,
    /// Nobody knows: the record cannot be read or is not about what is in the
    /// folder, or something is put aside there without one.
    Unknown,
}

/// Tells that of the server `id` by the record at `file` and by what is in its
/// folder `root`, which is there.
fn standing(file: &Path, id: &str, root: &Path) -> Standing {
    let scratch = root.join(RESTORE_DIR);
    // What cannot be looked at may be there: nobody knows then.
    let Ok((is_scratch, is_aside, mark)) = look(&scratch) else {
        return Standing::Unknown;
    };
    match read_record(file, id) {
        Ok(None) if !is_scratch => Standing::Clear,
        Ok(None) if !is_aside => Standing::Whole(None),
        Ok(Some(record)) if mark.as_ref() == Some(&record.id) => match record.done {
            true => Standing::Whole(Some(record)),
            false => Standing::Open(record),
        },
        // Nothing of it is left but the record.
        Ok(Some(record)) if record.done && !is_aside => Standing::Whole(Some(record)),
        Ok(Some(_)) | Err(_) if !is_scratch => Standing::Lost,
        _ => Standing::Unknown,
    }
}

/// Whether something is at `scratch`, whether something is put aside in it, and
/// which restore it says it is of. Only "not found" says that something is
/// absent: any other failure is one.
fn look(scratch: &Path) -> Result<(bool, bool, Option<String>)> {
    let found = match std::fs::symlink_metadata(scratch) {
        Ok(found) => found,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok((false, false, None)),
        Err(error) => return Err(failed(scratch, error)),
    };
    // In a file of that name there is nothing.
    if found.file_attributes() & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Ok((true, false, None));
    }
    Ok((true, is_there(&scratch.join(OLD))?, mark_in(scratch)?))
}

/// The id of the restore that `.mcsm-restore` says it is of. `None` if nothing
/// there says so as the app writes it: then nothing in it is the app's, whatever
/// it is called.
fn mark_in(scratch: &Path) -> Result<Option<String>> {
    let path = scratch.join(MARK);
    let found = match std::fs::symlink_metadata(&path) {
        Ok(found) => found,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(&path, error)),
    };
    if !found.is_file() || is_link(&found) || found.len() > MAX_MARK {
        return Ok(None);
    }
    let mark = read_up_to(&path, MAX_MARK).map_err(|error| failed(&path, error))?;
    let mark = String::from_utf8(mark).ok();
    Ok(mark.filter(|mark| Uuid::parse_str(mark).is_ok()))
}

/// Holds `.mcsm-restore` and the folders in it of what was put aside and what was
/// unpacked, so that they stay the folders they are while things are moved: none
/// of them is a link, and none can become one. Fails unless it is of the restore
/// that `record` is of.
fn hold_scratch(scratch: &Path, record: &Record) -> Result<Vec<File>> {
    let mut held = vec![hold(scratch)?];
    for part in [OLD, NEW] {
        let folder = scratch.join(part);
        if is_there(&folder)? {
            held.push(hold(&folder)?);
        }
    }
    if mark_in(scratch)?.as_ref() != Some(&record.id) {
        return Err(Error::Changed {
            name: RESTORE_DIR.to_string(),
        });
    }
    Ok(held)
}

/// Makes a small file, never through something that is there: one of the app's
/// own in `.mcsm-restore`, or a copy of settings that someone wrote. It is on the
/// disk when this returns.
fn note(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    let made = options.write(true).create_new(true).open(path);
    let written = made.and_then(|mut file| {
        reached(Moment::Noting);
        file.write_all(bytes).and_then(|()| file.sync_all())
    });
    written.map_err(|error| unwritten(path, error))
}

/// Makes a folder that is not there yet.
fn make_folder(folder: &Path) -> Result<()> {
    std::fs::create_dir(folder).map_err(|error| unwritten(folder, error))?;
    in_place(folder)
}

/// Fails unless what was just made at `path` is there itself: something else may
/// have made a link of a folder on the way, and nothing is written through one.
pub(crate) fn in_place(path: &Path) -> Result<()> {
    let unread = |error| failed(path, error);
    let (_, real) = locate(path).map_err(unread)?;
    let named = long_path(path).map_err(unread)?;
    if real.as_os_str().eq_ignore_ascii_case(named.as_os_str()) {
        return Ok(());
    }
    Err(Error::Link {
        name: name_of(path),
    })
}

/// Why something could not be made in the folder of the server.
pub(crate) fn unwritten(path: &Path, error: io::Error) -> Error {
    match error.kind() {
        ErrorKind::StorageFull => Error::DiskFull { need: None },
        ErrorKind::AlreadyExists => Error::Exists {
            name: name_of(path),
        },
        _ => failed(path, error),
    }
}

pub(crate) fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// The last name of a place.
pub(crate) fn last(at: &str) -> &str {
    at.rsplit('/').next().unwrap_or(at)
}

/// Whether a place in a server folder is the app's own, in any case: its
/// `server.json`, the `eula.txt` that only the user changes, and what it puts
/// together there. None of them is taken from a backup or taken away for one.
pub(crate) fn is_own(at: &str) -> bool {
    let first = at.split('/').next().unwrap_or(at);
    let begins = first.get(..OWN_PREFIX.len());
    first.eq_ignore_ascii_case(SERVER_FILE)
        || first.eq_ignore_ascii_case(EULA_FILE)
        || begins.is_some_and(|begins| begins.eq_ignore_ascii_case(OWN_PREFIX))
}

/// All of a file of the server folder itself, `None` if it is not there. A link
/// is not read: writing it anew would make a file of it.
pub(crate) fn read_whole(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    match std::fs::symlink_metadata(path) {
        Ok(found) if is_link(&found) => {
            return Err(Error::Link {
                name: name_of(path),
            });
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(path, error)),
    }
    match read_up_to(path, limit) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(failed(path, error)),
    }
}

/// Whether something is at `path`, a link itself.
pub(crate) fn is_there(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failed(path, error)),
    }
}

/// A place in a folder, as far as it leads through folders that are there.
pub(crate) struct Spot {
    /// Spelled as it is on the disk. If nothing is there, it ends with the first
    /// name that is missing, as it was asked for.
    pub(crate) at: String,
    pub(crate) is_there: bool,
}

/// Looks for the place `at` in `folder`. A link on the way there is not followed,
/// and neither is a file one: both are in the way.
pub(crate) fn spot(folder: &Path, at: &str) -> Result<Spot> {
    let mut path = folder.to_path_buf();
    let mut names: Vec<String> = Vec::new();
    let mut parts = at.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let found = match std::fs::symlink_metadata(&path) {
            Ok(found) => found,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                names.push(part.to_string());
                return Ok(Spot {
                    at: names.join("/"),
                    is_there: false,
                });
            }
            Err(error) => return Err(failed(&path, error)),
        };
        // `MAPS~1` and `Maps` are both `maps`, which must not count as others.
        names.push(name_of(&long_name(&path)?));
        if parts.peek().is_none() {
            break;
        }
        if is_link(&found) {
            return Err(Error::Link {
                name: names.join("/"),
            });
        }
        if !found.is_dir() {
            return Err(Error::Exists {
                name: names.join("/"),
            });
        }
    }
    Ok(Spot {
        at: names.join("/"),
        is_there: true,
    })
}

/// Which file or folder is at `path`, by what moving it within its drive leaves
/// alone. On NTFS that is its number, which is not given again as it was. When it
/// was made is not: a file that gets a name which another gave up just before
/// gets the time of that one with it. Elsewhere what is moved gets another
/// number, so there a file is known by its size and when it was last written,
/// and a folder by when it was made.
fn thing_at(path: &Path) -> Result<Identity> {
    let Stamp { id, file } = stamp(path)?;
    let (volume, number, made) = id;
    Ok(match file {
        _ if keeps_id_on_rename(path) => (volume, number, 0),
        Some((size, written)) => (volume, size, written),
        None => (volume, 0, made),
    })
}

/// Whether what is in the place of `unit` is the very thing that came there.
fn is_what_came(root: &Path, unit: &Unit) -> Result<bool> {
    let Some(comes) = &unit.comes else {
        return Ok(false);
    };
    let came = path_of(root, &unit.at).with_file_name(last(comes));
    Ok(unit.came == Some(thing_at(&came)?))
}

/// Whether an error says that something has a file or folder open. Windows
/// refuses to rename a folder in which a file is open as if it were not allowed.
fn is_held(error: &Error) -> bool {
    match error {
        Error::InUse { .. } => true,
        Error::Io { source, .. } => source.kind() == ErrorKind::PermissionDenied,
        _ => false,
    }
}

/// Tries `work` again for a while as long as something holds what it is about:
/// virus scanners do that with what has just appeared.
fn patiently<T>(limit: Duration, mut work: impl FnMut() -> Result<T>) -> Result<T> {
    let end = Instant::now() + limit;
    loop {
        match work() {
            Err(error) if is_held(&error) && Instant::now() < end => {
                std::thread::sleep(HELD_POLL);
            }
            done => return done,
        }
    }
}

/// Holds the folders on the way from `base` to the place `at` in it, none of
/// which is a link: while it is moved none of them becomes one, or gives way to
/// one.
fn way(base: &Path, at: &str) -> Result<Vec<File>> {
    let mut path = base.to_path_buf();
    let folders = at.rsplit_once('/').map(|(folders, _)| folders.split('/'));
    let held = folders.into_iter().flatten().map(|folder| {
        path.push(folder);
        hold(&path)
    });
    held.collect()
}

/// Whether a move to `to` that was told to have failed may have been done all the
/// same, as on a drive of the network whose answer was lost: something lies
/// there, or that cannot be told. Only what did nothing for sure is left out of
/// what is taken back.
fn may_be_at(to: &Path) -> bool {
    is_there(to).unwrap_or(true)
}

/// Renames within the server folder, never over something.
fn moved(from: &Path, to: &Path, limit: Duration) -> Result<()> {
    patiently(limit, || move_new(from, to)).map_err(|error| match error {
        error if is_held(&error) => Error::InUse {
            name: name_of(from),
        },
        error => error,
    })
}

/// Moves what is there aside and what was unpacked into its place, name by name,
/// and writes the files that are written anew. Nothing goes of which `may_go`
/// fails. What it leaves when it fails is for `take_back`: `begun` tells of how
/// many of the units something was moved, or may have been.
fn exchange(
    root: &Path,
    record: &Record,
    limit: Duration,
    may_go: &dyn Fn(&Path, &str) -> Result<()>,
    on_step: &dyn Fn(SwapStep),
    begun: &mut usize,
) -> Result<()> {
    let scratch = root.join(RESTORE_DIR);
    let (old, new) = (scratch.join(OLD), scratch.join(NEW));
    make_folder(&old)?;
    let _held = hold_scratch(&scratch, record)?;
    for (index, unit) in record.units.iter().enumerate() {
        on_step(SwapStep::Unit);
        let place = path_of(root, &unit.at);
        if unit.was_there {
            let aside = path_of(&old, &unit.at);
            let folder = aside.parent().unwrap_or(&old);
            std::fs::create_dir_all(folder).map_err(|error| unwritten(folder, error))?;
            let _way = (way(root, &unit.at)?, way(&old, &unit.at)?);
            // Once more, now that it goes: something may have been written since.
            may_go(root, &unit.at)?;
            on_step(SwapStep::Moving);
            reached(Moment::Moving);
            let went = moved(&place, &aside, limit);
            if went.is_ok() || may_be_at(&aside) {
                *begun = index + 1;
            }
            went?;
            reached(Moment::Moved);
            // And now that nothing finds it any more: what was written while it
            // went is not deleted with it.
            may_go(&old, &unit.at)?;
        }
        if let Some(comes) = &unit.comes {
            let _way = (way(root, &unit.at)?, way(&new, comes)?);
            reached(Moment::Moving);
            let to = place.with_file_name(last(comes));
            let came = moved(&path_of(&new, comes), &to, limit);
            if came.is_ok() || may_be_at(&to) {
                *begun = index + 1;
            }
            came?;
            reached(Moment::Moved);
        }
    }
    for file in &record.files {
        let path = root.join(&file.name);
        let now = read_whole(&path, MAX_SETTINGS)?;
        // Not over what someone wrote there meanwhile.
        if now != file.before {
            return Err(Error::ChangedOnDisk(path));
        }
        write_atomic(&path, &file.after)?;
    }
    Ok(())
}

/// Makes the folder what it was before `exchange`, however far that got, by the
/// record and by what is in `old`. It can be done again after it was broken off.
/// Only the first `begun` units are looked at: the others were not touched.
///
/// What was there is either put aside, or in its place with what was to come
/// still where it was unpacked. If it is neither, which no step of this leaves,
/// nobody knows what the folder holds: nothing is moved then, and it is
/// [`Error::RestoreUnfinished`]. So is nothing through a link on the way. And so
/// it is if something else is where what came was moved to: that is someone's
/// own, and is neither moved out of the way nor deleted.
fn take_back(
    root: &Path,
    record: &Record,
    begun: usize,
    id: &str,
    limit: Duration,
    on_step: &dyn Fn(SwapStep),
) -> Result<()> {
    let units = &record.units[..begun];
    let scratch = root.join(RESTORE_DIR);
    let (old, new) = (scratch.join(OLD), scratch.join(NEW));
    let _held = hold_scratch(&scratch, record)?;
    let unfinished = || Error::RestoreUnfinished(id.to_string());
    for unit in units {
        let is_aside = spot(&old, &unit.at)?.is_there;
        let in_place = spot(root, &unit.at)?.is_there;
        let unpacked = match &unit.comes {
            Some(comes) => spot(&new, comes)?.is_there,
            None => true,
        };
        if unit.was_there && !is_aside && !(in_place && unpacked) {
            return Err(unfinished());
        }
        // In the place of what is aside, and of what came where nothing was, only
        // that which came is expected.
        let came = unit.comes.is_some() && !unpacked;
        if in_place && (is_aside || came) && !(came && is_what_came(root, unit)?) {
            return Err(unfinished());
        }
    }
    for file in record.files.iter().rev() {
        let path = root.join(&file.name);
        let now = read_whole(&path, MAX_SETTINGS)?;
        if now == file.before {
            continue;
        }
        // Neither as it was nor as it was written here: someone's own, of which
        // a copy is kept beside. Only then the one from before takes its place,
        // in one step: at no moment is there none, without which the server could
        // not even be read. With the one from before the folder is whole.
        if let Some(now) = now.as_ref().filter(|now| **now != file.after) {
            keep_beside(&path, now)?;
            reached(Moment::KeptBeside);
        }
        match &file.before {
            Some(before) => write_atomic(&path, before)?,
            None => remove_file(&path)?,
        }
    }
    for unit in units.iter().rev() {
        let place = path_of(root, &unit.at);
        let aside = path_of(&old, &unit.at);
        let is_aside = is_there(&aside)?;
        // What is there while the old one is aside, or where none was, is what
        // came, and goes back to where it was unpacked.
        if let Some(comes) = &unit.comes
            && (is_aside || !unit.was_there)
        {
            let came = place.with_file_name(last(comes));
            let back = path_of(&new, comes);
            if is_there(&came)? && !is_there(&back)? {
                let _way = (way(root, &unit.at)?, way(&new, comes)?);
                if !is_what_came(root, unit)? {
                    return Err(unfinished());
                }
                on_step(SwapStep::Moving);
                moved(&came, &back, limit)?;
                reached(Moment::MovedBack);
            }
        }
        if is_aside {
            let _way = (way(root, &unit.at)?, way(&old, &unit.at)?);
            on_step(SwapStep::Moving);
            moved(&aside, &place, limit)?;
            reached(Moment::MovedBack);
        }
    }
    Ok(())
}

/// Keeps `bytes`, which someone wrote to the file at `path`, in a file beside it
/// under a name that nothing has. One that an earlier try kept is not kept again.
fn keep_beside(path: &Path, bytes: &[u8]) -> Result<()> {
    let name = name_of(path);
    let is_kept = |beside: &Path| {
        let found = std::fs::metadata(beside);
        found.is_ok_and(|found| found.len() == bytes.len() as u64)
            && std::fs::read(beside).is_ok_and(|kept| kept == bytes)
    };
    let mut free = path.with_file_name(format!("{name}.edited"));
    let mut nth = 1;
    while is_there(&free)? {
        if is_kept(&free) {
            return Ok(());
        }
        nth += 1;
        free = path.with_file_name(format!("{name}.edited-{nth}"));
    }
    note(&free, bytes)
}

/// Removes a file, if it is there.
fn remove_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(path, error)),
        _ => Ok(()),
    }
}

/// Notes that the folder is whole, removes what is left in it and then the record.
/// `Ok` also if something of `.mcsm-restore` could not be removed or looked at
/// yet: the record stays then, so that it goes at the next start of the app.
fn finish(root: &Path, file: &Path, mut record: Record, limit: Duration) -> Result<()> {
    if !record.done {
        settle(root)?;
        reached(Moment::Unmarked);
        record.done = true;
        write_record(file, &record)?;
        reached(Moment::Marked);
    }
    if let Err(error) = clear(root, Some(&record), limit) {
        tracing::warn!(
            kind = error.kind(),
            "cannot remove what putting a backup back left"
        );
        return Ok(());
    }
    reached(Moment::Cleared);
    if let Err(error) = std::fs::remove_file(file) {
        tracing::warn!(kind = %error.kind(), "cannot remove the record of a backup put back");
    }
    Ok(())
}

/// Has Windows put on the disk all that was moved in the folder. The record is on
/// another drive, and must not say more than the drive of the server has.
fn settle(root: &Path) -> Result<()> {
    let scratch = root.join(RESTORE_DIR);
    // Nothing was moved from or to a folder that is not there.
    if !is_there(&scratch)? {
        return Ok(());
    }
    // Made anew: what is there under its name is not written through.
    let path = scratch.join(SETTLED);
    let _held = hold(&scratch)?;
    remove(&path)?;
    note(&path, b"\n")
}

/// Removes a file, a link or a folder with all in it. No link is followed.
fn remove(path: &Path) -> Result<()> {
    let stamp = match open_plain(path).and_then(|file| stamp_of(&file)) {
        Ok(stamp) => stamp,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(failed(path, error)),
    };
    erase(path, stamp, true)
}

/// Removes from `.mcsm-restore` what the app puts there, each by its name, and
/// then the folder itself if nothing else is in it. What else is there is not the
/// app's and stays, as does a file or a link of that name. Without the app's
/// mark nothing in it is the app's, whatever it is called. What was put aside
/// goes only for the restore `of` which the mark says it is, and without a
/// record never. Tells whether anything was removed.
fn clear(root: &Path, of: Option<&Record>, limit: Duration) -> Result<bool> {
    let scratch = root.join(RESTORE_DIR);
    // Only what is not there, or no folder of the app's, has nothing to remove.
    // Any other failure leaves all as it is, and the record with it.
    match std::fs::symlink_metadata(&scratch) {
        Ok(found) if found.is_dir() && !is_link(&found) => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(failed(&scratch, error)),
    }
    let held = hold(&scratch)?;
    let mark = mark_in(&scratch)?;
    let parts: &[&str] = match (of, &mark) {
        // The mark last: until then it says whose the rest is.
        (Some(record), Some(mark)) if *mark == record.id => &[OLD, NEW, SETTLED, MARK],
        (None, Some(_)) => &[NEW, SETTLED, MARK],
        _ => &[],
    };
    let mut cleared = false;
    for part in parts {
        let path = scratch.join(part);
        if !is_there(&path)? {
            continue;
        }
        // Held, so that it stays the folder it is while what is in it goes. What
        // is no folder goes as it is.
        if let Ok(_folder) = hold(&path) {
            let names: Vec<OsString> = std::fs::read_dir(&path)
                .and_then(|entries| entries.map(|entry| Ok(entry?.file_name())).collect())
                .map_err(|error| failed(&path, error))?;
            for name in names {
                patiently(limit, || remove(&path.join(&name)))?;
                reached(Moment::PartCleared);
            }
        }
        patiently(limit, || remove(&path))?;
        reached(Moment::PartCleared);
        cleared = true;
    }
    // A mark that was made and never written, alone there, is nobody's.
    let names: Vec<OsString> = std::fs::read_dir(&scratch)
        .and_then(|entries| entries.map(|entry| Ok(entry?.file_name())).collect())
        .map_err(|error| failed(&scratch, error))?;
    let mark = scratch.join(MARK);
    let is_empty = || std::fs::symlink_metadata(&mark).is_ok_and(|mark| mark.len() == 0);
    if names == [MARK] && is_empty() {
        std::fs::remove_file(&mark).map_err(|error| failed(&mark, error))?;
    }
    drop(held);
    match std::fs::remove_dir(&scratch) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::DirectoryNotEmpty => Ok(cleared),
        Err(error) => Err(failed(&scratch, error)),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::os::windows::fs::OpenOptionsExt;
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

    use tempfile::TempDir;

    use super::*;

    /// The folder of a server `a` with two files in it, and where the app keeps
    /// its records.
    struct Place {
        _dir: TempDir,
        root: PathBuf,
        state: PathBuf,
    }

    impl Place {
        fn new() -> Place {
            let dir = tempfile::tempdir().unwrap();
            let all = std::fs::canonicalize(dir.path()).unwrap();
            let (root, state) = (all.join("server"), all.join("state"));
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("a.txt"), "old a").unwrap();
            std::fs::write(root.join("b.txt"), "old b").unwrap();
            Place {
                _dir: dir,
                root,
                state,
            }
        }

        fn swap(&self) -> Swap<'_> {
            Swap {
                state: &self.state,
                id: "a",
                root: &self.root,
                held_limit: Duration::ZERO,
            }
        }

        /// The files in the folder of the server, each with what it holds.
        fn holds(&self) -> Vec<(String, String)> {
            let mut names = names_of(&self.root);
            names.retain(|name| name != RESTORE_DIR);
            let read = |name: String| {
                let text = std::fs::read_to_string(self.root.join(&name)).unwrap();
                (name, text)
            };
            names.into_iter().map(read).collect()
        }

        fn is_unfinished(&self) -> bool {
            is_unfinished(&self.state, "a", &self.root)
        }

        /// Whether anything is left of an exchange.
        fn has_rest(&self) -> bool {
            let record = self.state.join(RECORDS).join("a.json");
            record.exists() || self.root.join(RESTORE_DIR).exists()
        }
    }

    fn names_of(folder: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(folder).unwrap();
        let name = |entry: io::Result<std::fs::DirEntry>| entry.unwrap().file_name();
        let mut names: Vec<String> = entries
            .map(|entry| name(entry).into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn pair(name: &str, text: &str) -> (String, String) {
        (name.to_string(), text.to_string())
    }

    /// Makes the folder for what comes, with other files for both that are
    /// there and one where none is, and tells what is exchanged.
    fn unpacked(swap: &Swap) -> Vec<Unit> {
        let new = swap.new_folder().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(new.join(name), name.replace(".txt", " new")).unwrap();
        }
        let unit = |name: &str, was_there| Unit::new(name, was_there, Some(name));
        vec![
            unit("a.txt", true),
            unit("b.txt", true),
            unit("c.txt", false),
        ]
    }

    #[test]
    fn a_record_without_a_purpose_is_a_restore() {
        let place = Place::new();
        // As the app left it before it knew of anything but putting a backup
        // back: the world that was there is aside, and the one that came is in
        // its place.
        let scratch = place.root.join(RESTORE_DIR);
        let mark = Uuid::new_v4().to_string();
        std::fs::create_dir_all(scratch.join(OLD).join("world")).unwrap();
        std::fs::create_dir(scratch.join(NEW)).unwrap();
        std::fs::write(scratch.join(MARK), &mark).unwrap();
        std::fs::write(scratch.join(OLD).join("world/level.dat"), "old").unwrap();
        std::fs::create_dir(place.root.join("world")).unwrap();
        std::fs::write(place.root.join("world/level.dat"), "new").unwrap();
        let (volume, number, made) = thing_at(&place.root.join("world")).unwrap();
        let record = format!(
            r#"{{"schema":1,"id":"{mark}","done":false,"units":[{{"at":"world","was_there":true,"comes":"world","came":[{volume},{number},{made}]}}],"files":[]}}"#
        );
        let file = place.state.join(RECORDS).join("a.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, record).unwrap();
        assert!(place.is_unfinished());

        let told = place.swap().recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Some(Purpose::Restore));
        let level = std::fs::read_to_string(place.root.join("world/level.dat")).unwrap();
        assert_eq!(level, "old");
        assert_eq!(names_of(&place.root), ["a.txt", "b.txt", "world"]);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn a_swap_that_fails_leaves_all_as_it_was() {
        let place = Place::new();
        let before = place.holds();
        let swap = place.swap();
        let units = unpacked(&swap);
        // Another program has the second one open.
        let mut held = OpenOptions::new();
        let held = held.read(true).share_mode(0);
        let held = held.open(place.root.join("b.txt")).unwrap();

        let steps = Cell::new(0);
        let failed = swap.run(Purpose::Core, units, Vec::new(), &|_, _| Ok(()), &|step| {
            steps.set(steps.get() + usize::from(step == SwapStep::Tidying));
        });
        assert!(matches!(&failed, Err(Error::InUse { name }) if name == "b.txt"));
        drop(held);
        // The first, which had gone aside for what came, is back.
        assert_eq!(place.holds(), before);
        assert_eq!(steps.get(), 1);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn what_was_broken_off_is_taken_back_and_told_what_it_was() {
        let place = Place::new();
        let before = place.holds();
        let swap = place.swap();
        let units = unpacked(&swap);
        // The program ends at the turn of the second one.
        let turns = Cell::new(0);
        let ended = catch_unwind(AssertUnwindSafe(|| {
            swap.run(Purpose::Core, units, Vec::new(), &|_, _| Ok(()), &|step| {
                turns.set(turns.get() + usize::from(step == SwapStep::Unit));
                if turns.get() == 2 {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        let between = [pair("a.txt", "a new"), pair("b.txt", "old b")];
        assert_eq!(place.holds(), between);
        assert!(place.is_unfinished() && place.has_rest());

        // Not while whoever asks says that it may not be.
        let refused = swap.recover(|| Err::<(), _>(Error::AlreadyRunning("a".into())), &|_| {});
        assert!(matches!(refused, Err(Error::AlreadyRunning(_))));
        assert!(place.is_unfinished());

        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Some(Purpose::Core));
        assert_eq!(place.holds(), before);
        assert!(!place.is_unfinished() && !place.has_rest());
        // It is told once.
        assert_eq!(swap.recover(|| Ok(()), &|_| {}).unwrap(), None);
    }

    #[test]
    fn a_record_that_would_not_be_read_again_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.json");
        let record = |at: &str, before: usize| Record {
            schema: SCHEMA,
            id: Uuid::new_v4().to_string(),
            purpose: Purpose::Restore,
            done: false,
            units: vec![Unit {
                at: at.to_string(),
                was_there: true,
                comes: None,
                came: None,
            }],
            files: vec![Rewritten {
                name: PROPERTIES_FILE.to_string(),
                before: Some(vec![255; before]),
                after: Vec::new(),
            }],
        };
        let first = |file: &Path| {
            let read = read_record(file, "a").ok().flatten();
            read.map(|record| record.units[0].at.clone())
        };
        write_record(&file, &record("world", 9)).unwrap();
        assert_eq!(first(&file).as_deref(), Some("world"));

        // What the app itself puts into a server folder is no world.
        let refused = write_record(&file, &record(".MCSM-world", 9));
        assert!(matches!(&refused, Err(Error::BadName(name)) if name == ".MCSM-world"));
        // Each byte takes four as it is written: more than is read.
        let refused = write_record(&file, &record("world", MAX_RECORD as usize / 4));
        assert!(matches!(refused, Err(Error::Io { .. })));
        assert_eq!(first(&file).as_deref(), Some("world"));
    }

    #[test]
    fn what_cannot_be_looked_at_is_not_taken_for_absent() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.json");
        // No folder has such a name: Windows says that, and not that nothing is
        // there.
        let unseen = dir.path().join("no|such");
        let absent = dir.path().join("none");
        assert!(matches!(standing(&file, "a", &unseen), Standing::Unknown));
        assert!(matches!(standing(&file, "a", &absent), Standing::Clear));

        let record = Record {
            schema: SCHEMA,
            id: Uuid::new_v4().to_string(),
            purpose: Purpose::Restore,
            done: true,
            units: Vec::new(),
            files: Vec::new(),
        };
        write_record(&file, &record).unwrap();
        assert!(matches!(standing(&file, "a", &unseen), Standing::Unknown));
        assert!(matches!(
            standing(&file, "a", &absent),
            Standing::Whole(Some(_))
        ));
        // Nor is it taken for cleared: the record stays for it.
        assert!(clear(&unseen, Some(&record), Duration::ZERO).is_err());
        assert!(matches!(
            clear(&absent, Some(&record), Duration::ZERO),
            Ok(false)
        ));
    }
}
