//! Bringing a backup back into the folder of a server.
//!
//! That takes away what is there. So the backup is first unpacked beside it, in
//! `.mcsm-restore\new`, and read to its end, and what is there is backed up. Only
//! then each thing is moved aside to `.mcsm-restore\old` and what was unpacked into
//! its place. A record in the app's own folder names all of them before the first is
//! moved, and says so once the last is: whenever the program ends, the record tells
//! whether the folder is whole, and if not, how to make it what it was. Until then
//! the server is not started.
//!
//! Nothing but renaming happens between the two, so each thing is either where it
//! was or where it is to be, and never half of it.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

use super::auto::from_ticks;
use super::live::POLL;
use super::moment::{Moment, reached};
use super::place::Home;
use super::service::{Backups, Job, Stage, Step, Tab};
use super::world::{LEVEL_FILES, LOCK_FILE, Seen, Walked, is_below, path_of, resolved, walk};
use super::{Auto, Cause, Contents, Entry, EntryKind};
use crate::catalog::Catalog;
use crate::config::{level_name, load, world_path};
use crate::files::handles::{
    Identity, Stamp, erase, failed, hold, is_link, keeps_id_on_rename, locate, long_name, move_new,
    open_plain, stamp, stamp_of,
};
use crate::files::{RESTORE_DIR, runs_elsewhere};
use crate::http::long_path;
use crate::install::launch_files;
use crate::model::{Server, ServerConfig, ServerKind};
use crate::paths::is_file_name;
use crate::run::{RunState, can_start_in};
use crate::store::{
    Changing, MAX_CONFIG, SERVER_FILE, config_bytes, persist, read_up_to, stage, write_atomic,
};
use crate::{Error, Result};

/// The folder among the app's records in which it is written down what is being
/// put back, for each server in a file of its id.
const RECORDS: &str = "restoring";
const SCHEMA: u32 = 1;
/// More than a record of any server folder takes.
const MAX_RECORD: u64 = 64 * 1024 * 1024;
/// The largest `server.properties` that is read, as where the settings are.
const MAX_SETTINGS: u64 = 5 * 1024 * 1024;
/// In `.mcsm-restore`: what was unpacked, and what was there.
const NEW: &str = "new";
const OLD: &str = "old";
/// A file that is written there to have all that was moved on the disk.
const SETTLED: &str = "settled";
/// A file there that says which restore the folder is of, and the most of it
/// that is read.
const MARK: &str = "id";
const MAX_MARK: u64 = 64;
const EULA_FILE: &str = "eula.txt";
const PROPERTIES_FILE: &str = "server.properties";
const LEVEL_NAME: &str = "level-name";
const LEVEL_FILE: &str = "level.dat";
/// Begins the names of what the app itself puts together in a server folder, which
/// no backup holds and none takes away.
const OWN_PREFIX: &str = ".mcsm-";
/// How often a server is told to stop before it is given up.
const STOPS: u32 = 5;
/// How often it is tried again to move what something holds.
const HELD_POLL: Duration = Duration::from_millis(50);
/// What a whole backup says of the server that the server is from then on. The
/// rest of `server.json` is what the user chose, and stays.
const FROM_BACKUP: [&str; 7] = [
    "kind",
    "loader",
    "game",
    "build",
    "java_major",
    "launch",
    "settings_ready",
];

/// How much of a backup is put back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    /// Its worlds, in the place of those there are. An automatic backup holds no
    /// more.
    World,
    /// All of the server folder, but for what the user chose for the server since
    /// and for `eula.txt`.
    Whole,
}

/// Whether a backup of the game version `backup_game` is from a later one than
/// `now_game`, so that its world may not open. `false` if that cannot be told.
pub fn is_newer(backup_game: &str, now_game: &str, catalog: &Catalog) -> bool {
    // The newest first.
    let versions = catalog.versions(ServerKind::Vanilla, None).items;
    let place = |game: &str| versions.iter().position(|version| version.id == game);
    matches!((place(backup_game), place(now_game)), (Some(backup), Some(now)) if backup < now)
}

/// What is exchanged in a server folder, written down before the first of it is.
#[derive(Serialize, Deserialize)]
struct Record {
    schema: u32,
    /// Which restore this is. `.mcsm-restore` says the same of itself, or what is
    /// in it is not what this record is about.
    id: String,
    /// The folder is whole, as the backup has it or as it was, and all there is
    /// left to do is to remove `.mcsm-restore`.
    done: bool,
    units: Vec<Unit>,
    files: Vec<Rewritten>,
}

/// One file or folder that goes, comes, or both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Unit {
    /// Its place in the server folder, with `/` between the names, spelled as it
    /// is there.
    at: String,
    /// Whether something was there, which is moved aside to the same place in
    /// `old`.
    was_there: bool,
    /// Where what takes its place is in `new`, spelled as the backup has it. It
    /// gets the last of these names.
    comes: Option<String>,
    /// Which file or folder that is, by what moving it leaves alone, see
    /// `thing_at`: only that very one is moved out of the way again.
    #[serde(default)]
    came: Option<Identity>,
}

/// A file that is not exchanged but written anew: the `server.json` when the whole
/// server goes back, and the settings when the world has another name.
#[derive(Serialize, Deserialize)]
struct Rewritten {
    name: String,
    /// `None` if there was none.
    before: Option<Vec<u8>>,
    after: Vec<u8>,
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

/// Puts a backup back, see [`Backups::restore`]. The caller has the turn of the
/// server and that of copying.
pub(super) fn restore(
    this: &Backups,
    job: &Job,
    id: &str,
    asked: Asked,
    may_stop: bool,
) -> Result<()> {
    let Asked { tab, backup, what } = asked;
    if (tab, what) == (Tab::Auto, What::Whole) {
        return Err(Error::BadValue {
            key: "what".to_string(),
            reason: "an automatic backup holds only worlds",
        });
    }
    // Without a name for its record nothing is exchanged.
    let file = record_file(&this.ctx.paths.state, id);
    let file = file.ok_or_else(|| Error::BadName(id.to_string()))?;
    // A server without a backup folder has no backup, and none is made for this.
    if this.ctx.plans.get(id)?.backup.dir.is_none() {
        return Err(Error::UnknownBackup(backup.to_string()));
    }
    // Before the server is stopped for it: for one that is not there none is.
    // What it holds is read when it is unpacked.
    let home = this.home(id)?;
    match tab {
        Tab::Auto => home.auto_contents(backup).map(drop)?,
        Tab::Manual => home.full_contents(backup).map(drop)?,
    }
    let _kept = stopped(this, job, id, may_stop)?;
    job.stage(Stage::Waiting);
    let unfinished = || Error::RestoreUnfinished(id.to_string());
    // Not over one that was broken off: what that put aside would be lost.
    recover_one(this, id).map_err(|error| {
        tracing::warn!(server = %id, kind = error.kind(), "cannot take back what was broken off");
        unfinished()
    })?;
    let limit = this.options.held_limit;
    this.ctx.store.with_server(id, |server| {
        refuse_running(this, server)?;
        let root = resolved(&server.dir)?;
        // Before anything is there that would be removed if this fails. What is
        // there under that name is not the app's, and stays.
        make_folder(&root.join(RESTORE_DIR))?;
        reached(Moment::Begun);
        let prepared = prepared(this, job, &home, server, &root, &asked);
        let record = prepared.and_then(|(mut record, held)| {
            reached(Moment::Unrecorded);
            job.check()?;
            // Which thing each of them is that comes, now that nothing is written
            // to it any more.
            let new = root.join(RESTORE_DIR).join(NEW);
            for unit in &mut record.units {
                let comes = unit.comes.as_ref().map(|comes| path_of(&new, comes));
                unit.came = comes.map(|comes| thing_at(&comes)).transpose()?;
            }
            // Also as it is once all is moved: it is read again then as well.
            record.done = true;
            record.to_bytes(&file)?;
            record.done = false;
            write_record(&file, &record)?;
            Ok((record, held))
        });
        let (record, held) = match record {
            Ok(prepared) => prepared,
            Err(error) => {
                // Nothing of the server was touched.
                discard(&root, limit);
                return Err(error);
            }
        };
        reached(Moment::Recorded);

        // From here on it goes to its end or back, whoever asks for it to stop.
        job.stage(Stage::Swapping);
        let mut begun = 0;
        let Err(error) = exchange(this, &root, &record, &held, &mut begun) else {
            job.stage(Stage::Tidying);
            return finish(&root, &file, record, limit).map_err(|error| {
                tracing::warn!(server = %id, kind = error.kind(), "cannot note that all is put back");
                unfinished()
            });
        };
        // Only what was begun: what vanished before its turn holds up nothing.
        let back = take_back(this, &root, &record, begun, id).and_then(|()| {
            job.stage(Stage::Tidying);
            finish(&root, &file, record, limit)
        });
        match back {
            Ok(()) => Err(error),
            Err(why) => {
                tracing::warn!(server = %id, kind = why.kind(), "cannot take back what was put back in part");
                Err(unfinished())
            }
        }
    })
}

/// Takes back what an earlier run of the app was putting back when it ended, see
/// [`Backups::recover`].
pub(super) fn recover(this: &Backups) -> Vec<(String, Result<()>)> {
    let mut ids: Vec<String> = Vec::new();
    let records = this.ctx.paths.state.join(RECORDS);
    for entry in std::fs::read_dir(records).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let id = name.to_str().and_then(|name| name.strip_suffix(".json"));
        ids.extend(id.map(String::from));
    }
    // And what ended before anything was written down, which is only in the way.
    // A folder that cannot be looked into now, as on a drive that is away, has
    // nothing to tell: without a record nothing in it was moved.
    for (id, dir) in this.ctx.store.folders() {
        if is_there(&dir.join(RESTORE_DIR)).unwrap_or(false) {
            ids.push(id);
        }
    }
    ids.sort();
    ids.dedup();
    let mut told = Vec::new();
    for id in ids {
        // The folder of one that is not listed any more is not known.
        if this.ctx.store.dir(&id).is_none() {
            continue;
        }
        match recover_one(this, &id) {
            Ok(Recovered::PutBack) => {
                tracing::info!(server = %id, "took back a backup that was put back in part");
                told.push((id, Ok(())));
            }
            Ok(Recovered::Nothing) => {}
            Err(error) => {
                tracing::warn!(server = %id, kind = error.kind(), "cannot take back what was broken off");
                told.push((id, Err(error)));
            }
        }
    }
    told
}

/// What was done for a server whose folder may not be whole.
enum Recovered {
    /// It was whole: nothing was left, or only something to remove.
    Nothing,
    /// It is as it was before a backup was put back that did not get to its end.
    PutBack,
}

/// Makes the folder of a server whole again, by the record and by what
/// `.mcsm-restore` says of itself.
fn recover_one(this: &Backups, id: &str) -> Result<Recovered> {
    let state = &this.ctx.paths.state;
    let Some(file) = record_file(state, id) else {
        return Ok(Recovered::Nothing);
    };
    let limit = this.options.held_limit;
    let unfinished = || Error::RestoreUnfinished(id.to_string());
    this.ctx.store.with_server(id, |server| {
        let root = resolved(&server.dir)?;
        match standing(&file, id, &root) {
            Standing::Clear => Ok(Recovered::Nothing),
            // Nothing is moved or removed.
            Standing::Unknown => Err(unfinished()),
            // Told this once. Keeping the server from starting would gain nothing.
            Standing::Lost => {
                std::fs::remove_file(&file).map_err(|error| failed(&file, error))?;
                Err(unfinished())
            }
            Standing::Whole(None) => Ok(match clear(&root, None, limit)? {
                true => Recovered::PutBack,
                false => Recovered::Nothing,
            }),
            Standing::Whole(Some(record)) => {
                finish(&root, &file, record, limit)?;
                Ok(Recovered::Nothing)
            }
            Standing::Open(record) => {
                // Neither started nor removed while its folder is put together.
                let kept = this.ctx.store.reserve_mending(id)?;
                if kept.running {
                    return Err(Error::AlreadyRunning(id.to_string()));
                }
                refuse_running(this, server)?;
                // Nobody knows how far it got: all of it.
                take_back(this, &root, &record, record.units.len(), id)?;
                finish(&root, &file, record, limit)?;
                Ok(Recovered::PutBack)
            }
        }
    })
}

/// Nothing is moved in the folder of a server that runs, whoever started it.
fn refuse_running(this: &Backups, server: &Server) -> Result<()> {
    let id = &server.config.id;
    if this.supervisor.in_use(server) {
        return Err(Error::AlreadyRunning(id.clone()));
    }
    if runs_elsewhere(&server.dir) {
        return Err(Error::RunsElsewhere(id.clone()));
    }
    Ok(())
}

/// Stops the server if it runs and `may_stop` says that it may be, and keeps it
/// from being started.
fn stopped<'a>(this: &'a Backups, job: &Job, id: &str, may_stop: bool) -> Result<Changing<'a>> {
    for _ in 0..STOPS {
        job.check()?;
        let now = this.supervisor.state(id).borrow().state.clone();
        match now {
            // Nothing can be typed to it.
            RunState::Left { .. } | RunState::Unknown => break,
            RunState::Stopped | RunState::Crashed { .. } => {
                let kept = this.ctx.store.reserve_mending(id)?;
                // Otherwise it is about to be started.
                if !kept.running {
                    return Ok(kept);
                }
            }
            _ => {}
        }
        if !may_stop {
            break;
        }
        job.stage(Stage::Stopping);
        let stop = job.cancel.run_until_cancelled(this.supervisor.stop(id));
        let stop = tokio::runtime::Handle::current().block_on(stop);
        stop.ok_or(Error::Cancelled)??;
        std::thread::sleep(POLL);
    }
    Err(Error::AlreadyRunning(id.to_string()))
}

/// Which backup is asked for, and how much of it.
pub(super) struct Asked<'a> {
    pub(super) tab: Tab,
    pub(super) backup: &'a str,
    pub(super) what: What,
}

/// What of a backup was unpacked.
struct Coming {
    /// The places of its worlds, as it spells them.
    worlds: Vec<String>,
    level_name: String,
    /// What it went without, which stays as it is.
    left_out: Vec<String>,
    /// Its `server.json`, when the whole server goes back.
    config: Option<ServerConfig>,
}

/// What of the folder is in a backup by now, so that it may be taken away.
enum Kept {
    /// There was no world to back up.
    Nothing,
    /// These worlds, in an automatic backup.
    Worlds(Vec<String>),
    /// All of it, in a whole one.
    All,
}

/// What the backup that was just made holds of the folder, by its place: of a file
/// its size and when it was written, of a folder nothing.
type Held = HashMap<String, Option<(u64, SystemTime)>>;

fn held_in(contents: &dyn Contents) -> Held {
    let held = contents.entries().iter().map(|entry| {
        let file = match entry.kind {
            EntryKind::File { size, modified } => Some((size, modified)),
            EntryKind::Dir => None,
        };
        (entry.path.clone(), file)
    });
    held.collect()
}

/// Fails unless all that is at the place `at`, which is about to go, is what the
/// backup holds of it: nothing new, nothing gone, and every file of the size and
/// the time it has there. Only the lock of the game, which says nothing and is
/// right beside the `level.dat` of a world, may go without being in it. It is
/// looked at in `from`: the folder of the server `root`, or where it was put
/// aside.
fn unchanged(from: &Path, root: &Path, at: &str, held: &Held) -> Result<()> {
    let changed = |at: &str| Error::ChangedOnDisk(path_of(root, at));
    let (root, place) = (from, path_of(from, at));
    let found = match std::fs::symlink_metadata(&place) {
        Ok(found) => found,
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(changed(at)),
        Err(error) => return Err(failed(&place, error)),
    };
    let walked = if found.is_dir() && !is_link(&found) {
        walk(root, &[at.to_string()])?
    } else if is_game_lock(at, held) {
        return Ok(());
    } else {
        let seen = Seen {
            size: found.len(),
            modified: found.last_write_time(),
        };
        Walked {
            files: vec![(at.to_string(), seen)],
            ..Walked::default()
        }
    };
    // A link was not there when it was told what is exchanged.
    if let Some(other) = walked.links.first().or(walked.gone.first()) {
        return Err(changed(other));
    }
    for (path, seen) in &walked.files {
        let kept = held.get(path).copied().flatten();
        // A folder can have a file as it was before: then the file itself is asked.
        let asked = || std::fs::metadata(path_of(root, path)).ok();
        let asked = || asked().and_then(|now| Some((now.len(), now.modified().ok()?)));
        if kept != Some((seen.size, from_ticks(seen.modified))) && kept != asked() {
            return Err(changed(path));
        }
    }
    if let Some(folder) = walked.dirs.iter().find(|dir| held.get(*dir) != Some(&None)) {
        return Err(changed(folder));
    }
    let kept = held.keys().filter(|path| is_below(path, at)).count();
    if kept != walked.files.len() + walked.dirs.len() {
        return Err(changed(at));
    }
    Ok(())
}

/// Whether the file at the place `at` is the lock of the game, which the backup
/// passed over: one that it does not hold, right beside a `level.dat` or
/// `level.dat_old` that it holds.
fn is_game_lock(at: &str, held: &Held) -> bool {
    let (folder, name) = at.rsplit_once('/').unwrap_or(("", at));
    let is_level = |path: &String| {
        let (of, name) = path.rsplit_once('/').unwrap_or(("", path));
        of == folder
            && LEVEL_FILES
                .iter()
                .any(|level| name.eq_ignore_ascii_case(level))
    };
    name.eq_ignore_ascii_case(LOCK_FILE) && !held.contains_key(at) && held.keys().any(is_level)
}

/// Unpacks the backup into `.mcsm-restore`, which was just made, backs up what is
/// there and tells what is to be exchanged, and what the backup of what is there
/// holds. Nothing of the server is changed.
fn prepared(
    this: &Backups,
    job: &Job,
    home: &Home,
    server: &Server,
    root: &Path,
    asked: &Asked,
) -> Result<(Record, Held)> {
    let id = &server.config.id;
    let scratch = root.join(RESTORE_DIR);
    let new = scratch.join(NEW);
    // Before anything is unpacked, and long before anything is moved.
    let mark = Uuid::new_v4().to_string();
    note(&scratch.join(MARK), mark.as_bytes())?;
    reached(Moment::Owned);
    make_folder(&new)?;
    job.stage(Stage::Copying);
    let coming = {
        // So that they stay the folders that were made.
        let _held = (hold(&scratch)?, hold(&new)?);
        let mut contents = match asked.tab {
            Tab::Auto => home.auto_contents(asked.backup)?,
            Tab::Manual => home.full_contents(asked.backup)?,
        };
        unpack(&mut *contents, asked.what, &new, job)?
    };
    if let Some(config) = &coming.config {
        check_config(config, &server.dir, &new)?;
    }

    let whole = || {
        let made = this.whole_now(job, id, Cause::BeforeRestore, "")?;
        Ok((Kept::All, held_in(&*home.full_contents(&made.info.id)?)))
    };
    let (kept, held, going) = match asked.what {
        What::Whole => {
            let (kept, held) = whole()?;
            (kept, held, Vec::new())
        }
        What::World => {
            let now = this.worlds_of(server)?.folders;
            let (kept, held) = if now.is_empty() {
                (Kept::Nothing, Held::new())
            } else {
                match this.auto_now(job, id, Cause::BeforeRestore) {
                    Ok(Auto::Made(made)) => {
                        let contents = home.auto_contents(&made.id)?;
                        (
                            Kept::Worlds(contents.worlds().to_vec()),
                            held_in(&*contents),
                        )
                    }
                    Ok(Auto::Nobody) => return Err(Error::NoWorld),
                    // The world that the settings name is gone or empty, and the
                    // others are still not to be lost.
                    Err(Error::NoWorld) => whole()?,
                    Err(error) => return Err(error),
                }
            };
            (kept, held, now)
        }
    };
    let units = plan(root, &new, asked.what, &coming, &going, &kept)?;
    // What goes is deleted in the end: all of it has to be in that backup as it is.
    for unit in units.iter().filter(|unit| unit.was_there) {
        unchanged(root, root, &unit.at, &held)?;
    }
    let files = match asked.what {
        What::World => level_named(server, root, &coming.level_name)?,
        What::Whole => merged(server, root, coming.config.as_ref())?,
    };
    let record = Record {
        schema: SCHEMA,
        id: mark,
        done: false,
        units,
        files: files.into_iter().collect(),
    };
    Ok((record, held))
}

/// Makes a folder that is not there yet.
fn make_folder(folder: &Path) -> Result<()> {
    std::fs::create_dir(folder).map_err(|error| unwritten(folder, error))?;
    in_place(folder)
}

/// Fails unless what was just made at `path` is there itself: something else may
/// have made a link of a folder on the way, and nothing is written through one.
fn in_place(path: &Path) -> Result<()> {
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
fn unwritten(path: &Path, error: io::Error) -> Error {
    match error.kind() {
        ErrorKind::StorageFull => Error::DiskFull { need: None },
        ErrorKind::AlreadyExists => Error::Exists {
            name: name_of(path),
        },
        _ => failed(path, error),
    }
}

fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// The last name of a place.
fn last(at: &str) -> &str {
    at.rsplit('/').next().unwrap_or(at)
}

/// Whether a place in a server folder is the app's own, in any case: its
/// `server.json`, the `eula.txt` that only the user changes, and what it puts
/// together there. None of them is taken from a backup or taken away for one.
fn is_own(at: &str) -> bool {
    let first = at.split('/').next().unwrap_or(at);
    let begins = first.get(..OWN_PREFIX.len());
    first.eq_ignore_ascii_case(SERVER_FILE)
        || first.eq_ignore_ascii_case(EULA_FILE)
        || begins.is_some_and(|begins| begins.eq_ignore_ascii_case(OWN_PREFIX))
}

/// Unpacks into `new` what is to be put back, each file read to its end, which
/// tells whether it is what was stored. Every file is on the disk when this
/// returns.
fn unpack(contents: &mut dyn Contents, what: What, new: &Path, job: &Job) -> Result<Coming> {
    let entries = contents.entries().to_vec();
    let worlds = contents.worlds().to_vec();
    let is_wanted = |path: &str| match what {
        What::World => worlds.iter().any(|world| is_below(path, world)),
        What::Whole => !is_own(path),
    };
    let size = |entry: &Entry| match entry.kind {
        EntryKind::File { size, .. } => size,
        EntryKind::Dir => 0,
    };
    let wanted = || entries.iter().filter(|entry| is_wanted(&entry.path));
    if what == What::World {
        // Without one a world does not open, and what is there would go for it.
        let is_level = |entry: &Entry| {
            let in_world = entry.path.rsplit_once('/').is_some_and(|(folder, name)| {
                name.eq_ignore_ascii_case(LEVEL_FILE) && worlds.iter().any(|world| world == folder)
            });
            in_world && matches!(entry.kind, EntryKind::File { .. })
        };
        if !wanted().any(is_level) {
            return Err(Error::NoWorldInBackup);
        }
    }
    let total: u64 = wanted().map(size).sum();
    let mut done = 0;
    let mut config = None;
    let mut folders = HashSet::new();
    for (number, entry) in entries.iter().enumerate() {
        job.check()?;
        let is_config = entry.path.eq_ignore_ascii_case(SERVER_FILE);
        if what == What::Whole && is_config && size(entry) <= MAX_CONFIG {
            let mut bytes = Vec::new();
            contents.copy(number, &mut bytes)?;
            config = serde_json::from_slice(&bytes).ok();
        }
        if !is_wanted(&entry.path) {
            continue;
        }
        let to = path_of(new, &entry.path);
        let EntryKind::File { modified, .. } = entry.kind else {
            make_folders(new, &entry.path, &mut folders)?;
            continue;
        };
        if let Some((folder, _)) = entry.path.rsplit_once('/') {
            make_folders(new, folder, &mut folders)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&to)
            .map_err(|error| unwritten(&to, error))?;
        in_place(&to)?;
        let mut into = Counted {
            to: &mut file,
            job,
            done: &mut done,
            total,
        };
        let copied = contents.copy(number, &mut into);
        job.check()?;
        copied.map_err(|error| match error {
            // It does not know where it writes to.
            Error::Io { path, source } if path.as_os_str().is_empty() => unwritten(&to, source),
            error => error,
        })?;
        // The time it had: by that the next backup knows it again.
        file.set_modified(modified)
            .and_then(|()| file.sync_all())
            .map_err(|error| unwritten(&to, error))?;
        reached(Moment::Unpacked);
    }
    if what == What::Whole && config.is_none() {
        return Err(Error::BackupDamaged(SERVER_FILE.to_string()));
    }
    Ok(Coming {
        worlds,
        level_name: contents.level_name().to_string(),
        left_out: contents.left_out().to_vec(),
        config,
    })
}

/// Makes the folder `at` in `new` and those it is in, as far as they are not among
/// those that were `made`.
fn make_folders(new: &Path, at: &str, made: &mut HashSet<String>) -> Result<()> {
    if made.contains(at) {
        return Ok(());
    }
    let mut folder = new.to_path_buf();
    for part in at.split('/') {
        folder.push(part);
        match std::fs::create_dir(&folder) {
            Ok(()) => in_place(&folder)?,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                // Only a folder that was made here before.
                hold(&folder)?;
            }
            Err(error) => return Err(unwritten(&folder, error)),
        }
    }
    made.insert(at.to_string());
    Ok(())
}

/// Counts what is written, and takes no more once the user has stopped it.
struct Counted<'a> {
    to: &'a mut File,
    job: &'a Job,
    done: &'a mut u64,
    total: u64,
}

impl Write for Counted<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.job.cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let written = self.to.write(bytes)?;
        *self.done += written as u64;
        self.job.show(*self.done, self.total, false);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

/// What the `server.json` of a backup has to be, as that of a folder that is
/// added: one of the app's, which starts something that is in the folder.
fn check_config(config: &ServerConfig, dir: &Path, new: &Path) -> Result<()> {
    let damaged = || Error::BackupDamaged(SERVER_FILE.to_string());
    for file in launch_files(&config.launch) {
        // Java reads a name that starts so as something else.
        let place = world_path(file).filter(|_| !file.starts_with(['-', '@']));
        let place = place.ok_or_else(damaged)?;
        let found = std::fs::symlink_metadata(path_of(new, &place));
        if !found.is_ok_and(|found| found.is_file() && !is_link(&found)) {
            return Err(damaged());
        }
    }
    if launch_files(&config.launch).is_empty() {
        return Err(damaged());
    }
    if !can_start_in(dir, &config.launch) {
        return Err(Error::PathTooLong(dir.to_path_buf()));
    }
    Ok(())
}

/// The `server.json` that says what the backup says the server is, and all else
/// as it is now.
fn merged(
    server: &Server,
    root: &Path,
    backup: Option<&ServerConfig>,
) -> Result<Option<Rewritten>> {
    let file = server.dir.join(SERVER_FILE);
    let json = |source| Error::Json {
        path: file.clone(),
        source,
    };
    let backup = backup.ok_or_else(|| Error::BackupDamaged(SERVER_FILE.to_string()))?;
    let before = read_whole(&root.join(SERVER_FILE), MAX_CONFIG)?;
    let before = before.ok_or_else(|| failed(&file, ErrorKind::NotFound.into()))?;
    // As it was read, keys of a later version included.
    let mut written: Map<String, Value> = serde_json::from_slice(&before).map_err(json)?;
    let theirs: Map<String, Value> = serde_json::to_value(backup)
        .and_then(serde_json::from_value)
        .map_err(json)?;
    for (key, value) in theirs {
        if FROM_BACKUP.contains(&key.as_str()) {
            written.insert(key, value);
        }
    }
    let after = config_bytes(&file, &written)?;
    // It is still the server it was.
    let config: ServerConfig = serde_json::from_slice(&after).map_err(json)?;
    if config.id != server.config.id {
        return Err(Error::OtherServer(server.dir.clone()));
    }
    Ok((after != before).then(|| Rewritten {
        name: SERVER_FILE.to_string(),
        before: Some(before),
        after,
    }))
}

/// The settings with the world of the backup as the one to open, unless they
/// name it already.
fn level_named(server: &Server, root: &Path, level: &str) -> Result<Option<Rewritten>> {
    let mut settings = load(&server.dir)?;
    if world_path(level_name(&settings)).as_deref() == Some(level) {
        return Ok(None);
    }
    let before = read_whole(&root.join(PROPERTIES_FILE), MAX_SETTINGS)?;
    settings.set(LEVEL_NAME, level);
    Ok(Some(Rewritten {
        name: PROPERTIES_FILE.to_string(),
        before,
        after: settings.to_bytes(),
    }))
}

/// All of a file of the server folder itself, `None` if it is not there. A link
/// is not read: writing it anew would make a file of it.
fn read_whole(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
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
fn is_there(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failed(path, error)),
    }
}

/// A place in a folder, as far as it leads through folders that are there.
struct Spot {
    /// Spelled as it is on the disk. If nothing is there, it ends with the first
    /// name that is missing, as it was asked for.
    at: String,
    is_there: bool,
}

/// Looks for the place `at` in `folder`. A link on the way there is not followed,
/// and neither is a file one: both are in the way.
fn spot(folder: &Path, at: &str) -> Result<Spot> {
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

/// The names in a folder, each of which has to be one that can be written down.
fn names_in(folder: &Path) -> Result<Vec<String>> {
    let unread = |error| failed(folder, error);
    let mut names = Vec::new();
    for entry in std::fs::read_dir(folder).map_err(unread)? {
        let name = entry.map_err(unread)?.file_name();
        let name = name.into_string().ok().filter(|name| is_file_name(name));
        names.push(name.ok_or_else(|| Error::BadName(name_of(folder)))?);
    }
    names.sort();
    Ok(names)
}

/// Tells what is exchanged: every place where something goes, comes, or both. None
/// of them is in another, and none holds what has to stay.
///
/// `going` is what is there and is to make room, `kept` what of it a backup holds
/// by now. Nothing else is taken away, whatever a backup wants in its place.
fn plan(
    root: &Path,
    new: &Path,
    what: What,
    coming: &Coming,
    going: &[String],
    kept: &Kept,
) -> Result<Vec<Unit>> {
    let world_link = |error| match (what, error) {
        (What::World, Error::Link { name }) => Error::WorldIsLink(name),
        (_, error) => error,
    };
    let mut places: Vec<Spot> = Vec::new();
    match what {
        What::World => {
            for world in coming.worlds.iter().chain(going) {
                places.push(spot(root, world).map_err(world_link)?);
            }
        }
        What::Whole => {
            for name in names_in(root)?.into_iter().chain(names_in(new)?) {
                if !is_own(&name) {
                    places.push(spot(root, &name)?);
                }
            }
        }
    }
    places.sort_by(|a, b| a.at.cmp(&b.at));
    places.dedup_by(|a, b| a.at == b.at);
    let ats: Vec<String> = places.iter().map(|place| place.at.clone()).collect();
    let in_another = |at: &String| ats.iter().any(|other| other != at && is_below(at, other));
    places.retain(|place| !in_another(&place.at));

    // What no backup holds and none takes away: the links that are there now, and
    // the files the backup went without.
    let folders = places.iter().filter(|place| place.is_there);
    let folders = folders.filter(|place| {
        let found = std::fs::symlink_metadata(path_of(root, &place.at));
        found.is_ok_and(|found| found.is_dir() && !is_link(&found))
    });
    let folders: Vec<String> = folders.map(|place| place.at.clone()).collect();
    let mut stays = walk(root, &folders)?.links;
    for place in &places {
        let found = std::fs::symlink_metadata(path_of(root, &place.at));
        if place.is_there && found.is_ok_and(|found| is_link(&found)) {
            if what == What::World {
                return Err(Error::WorldIsLink(place.at.clone()));
            }
            stays.push(place.at.clone());
        }
    }
    for path in &coming.left_out {
        // One behind a link stays with the link.
        if let Ok(left) = spot(root, path)
            && left.is_there
        {
            stays.push(left.at);
        }
    }

    let mut units = Vec::new();
    for place in places {
        let comes = spot(new, &place.at)?;
        let unit = Unit {
            at: place.at,
            was_there: place.is_there,
            comes: comes.is_there.then_some(comes.at),
            came: None,
        };
        exchanged(root, new, unit, &stays, &mut units)?;
    }
    // Only what a backup holds by now is taken away.
    let is_kept = |unit: &Unit| match kept {
        Kept::All => true,
        Kept::Worlds(worlds) => worlds.iter().any(|world| is_below(&unit.at, world)),
        Kept::Nothing => false,
    };
    if let Some(unit) = units.iter().find(|unit| unit.was_there && !is_kept(unit)) {
        return Err(Error::Exists {
            name: last(&unit.at).to_string(),
        });
    }
    Ok(units)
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

/// Adds `unit` to `units` if nothing in it has to stay. Otherwise it stays itself,
/// and what else is in it is exchanged name by name.
fn exchanged(
    root: &Path,
    new: &Path,
    unit: Unit,
    stays: &[String],
    units: &mut Vec<Unit>,
) -> Result<()> {
    if !unit.was_there && unit.comes.is_none() {
        return Ok(());
    }
    if !stays.iter().any(|stay| is_below(stay, &unit.at)) {
        units.push(unit);
        return Ok(());
    }
    // The backup has something where a link is, or a file where a folder holds what
    // stays: neither can give way.
    let in_the_way = || Error::Link {
        name: last(&unit.at).to_string(),
    };
    if stays.contains(&unit.at) {
        return match unit.comes {
            Some(_) => Err(in_the_way()),
            None => Ok(()),
        };
    }
    let place = path_of(root, &unit.at);
    let mut within = Vec::new();
    for name in names_in(&place)? {
        let comes = match &unit.comes {
            Some(comes) => Some(spot(new, &format!("{comes}/{name}"))?),
            None => None,
        };
        within.push(Unit {
            at: format!("{}/{name}", unit.at),
            was_there: true,
            comes: comes.filter(|comes| comes.is_there).map(|comes| comes.at),
            came: None,
        });
    }
    if let Some(comes) = &unit.comes {
        let folder = path_of(new, comes);
        let found = std::fs::symlink_metadata(&folder).map_err(|error| failed(&folder, error))?;
        if !found.is_dir() {
            return Err(in_the_way());
        }
        for name in names_in(&folder)? {
            let there = spot(root, &format!("{}/{name}", unit.at))?;
            if !there.is_there {
                within.push(Unit {
                    at: there.at,
                    was_there: false,
                    comes: Some(format!("{comes}/{name}")),
                    came: None,
                });
            }
        }
    }
    within.sort_by(|a, b| a.at.cmp(&b.at));
    within
        .into_iter()
        .try_for_each(|unit| exchanged(root, new, unit, stays, units))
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
/// and writes the files that are written anew. Nothing goes that is not as `held`
/// has it. What it leaves when it fails is for `take_back`: `begun` tells of how
/// many of the units something was moved, or may have been.
fn exchange(
    this: &Backups,
    root: &Path,
    record: &Record,
    held: &Held,
    begun: &mut usize,
) -> Result<()> {
    let limit = this.options.held_limit;
    let scratch = root.join(RESTORE_DIR);
    let (old, new) = (scratch.join(OLD), scratch.join(NEW));
    make_folder(&old)?;
    let _held = hold_scratch(&scratch, record)?;
    for (index, unit) in record.units.iter().enumerate() {
        (this.options.on_step)(Step::Swapping);
        let place = path_of(root, &unit.at);
        if unit.was_there {
            let aside = path_of(&old, &unit.at);
            let folder = aside.parent().unwrap_or(&old);
            std::fs::create_dir_all(folder).map_err(|error| unwritten(folder, error))?;
            let _way = (way(root, &unit.at)?, way(&old, &unit.at)?);
            // Once more, now that it goes: something may have been written since.
            unchanged(root, root, &unit.at, held)?;
            (this.options.on_step)(Step::Moving);
            reached(Moment::Moving);
            let went = moved(&place, &aside, limit);
            if went.is_ok() || may_be_at(&aside) {
                *begun = index + 1;
            }
            went?;
            reached(Moment::Moved);
            // And now that nothing finds it any more: what was written while it
            // went is not deleted with it.
            unchanged(&old, root, &unit.at, held)?;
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
fn take_back(this: &Backups, root: &Path, record: &Record, begun: usize, id: &str) -> Result<()> {
    let units = &record.units[..begun];
    let limit = this.options.held_limit;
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
                (this.options.on_step)(Step::Moving);
                moved(&came, &back, limit)?;
                reached(Moment::MovedBack);
            }
        }
        if is_aside {
            let _way = (way(root, &unit.at)?, way(&old, &unit.at)?);
            (this.options.on_step)(Step::Moving);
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

/// Removes what was unpacked for one that is given up. If that fails it goes the
/// next time.
fn discard(root: &Path, limit: Duration) {
    if let Err(error) = clear(root, None, limit) {
        tracing::warn!(
            kind = error.kind(),
            "cannot remove what was unpacked of a backup"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_that_would_not_be_read_again_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.json");
        let record = |at: &str, before: usize| Record {
            schema: SCHEMA,
            id: Uuid::new_v4().to_string(),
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
