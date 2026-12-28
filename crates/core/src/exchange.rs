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
use sha2::{Digest, Sha256};
use uuid::Uuid;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

use crate::backup::moment::{Moment, reached};
use crate::backup::world::path_of;
use crate::files::RESTORE_DIR;
use crate::files::handles::{
    Identity, Stamp, erase, failed, hold, is_link, locate, long_name, move_new, open_plain,
    stamp_for_rename, stamp_of,
};
use crate::http::long_path;
use crate::paths::{MAX_FILE_NAME, is_file_name, is_stored_name};
use crate::store::{SERVER_FILE, persist, read_up_to, stage, write_atomic, write_atomic_if};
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
/// How often settings that someone goes on writing are kept beside before it is
/// given up to put those from before in their place.
const KEEPS: u32 = 8;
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

impl Purpose {
    fn is_restore(&self) -> bool {
        *self == Purpose::Restore
    }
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

/// What was done for a server whose folder may not have been whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Recovered {
    /// Nothing was left, or the folder was whole and its record said so.
    Nothing,
    /// Only what was put together for an exchange that never began was
    /// removed. Nothing of the server had been moved, and nothing says what it
    /// was for.
    Tidied,
    /// An exchange for this was broken off, and the folder is as it was before.
    TakenBack(Purpose),
}

/// The folder `root` of the server `id` as a place where something is
/// exchanged, with its record among the app's own in `state`.
#[derive(Clone, Copy)]
pub(crate) struct Swap<'a> {
    pub(crate) state: &'a Path,
    pub(crate) id: &'a str,
    /// The folder of the server, with no link on the way to it.
    pub(crate) root: &'a Path,
    /// How long it is tried again to move or remove what something holds.
    pub(crate) held_limit: Duration,
}

/// An exchange that is begun: `.mcsm-restore` is made and says that it is the
/// app's, and nothing of the server is moved. It goes on by [`Begun::run`] or
/// is given up by [`Begun::discard`], once.
///
/// If it is dropped without either, as by an early return or a panic, nothing
/// is removed: the folder stays with what was put into it, and no record is
/// there. That is what an end of the program at this point leaves. The server
/// starts, no other exchange is begun in it ([`Error::Exists`]), and the next
/// [`Swap::recover`] removes it and tells [`Recovered::Tidied`].
pub(crate) struct Begun<'a> {
    swap: Swap<'a>,
    new: PathBuf,
    /// What was written into `.mcsm-restore` to say which exchange it is of.
    /// Only a folder that still says so is this one's.
    mark: String,
}

impl<'a> Swap<'a> {
    /// Makes `.mcsm-restore`, which says from then on that it is the app's, and
    /// in it the folder for what is to come.
    ///
    /// While an exchange of this server is not finished it touches nothing and
    /// is [`Error::RestoreUnfinished`]: a record is open or cannot be read, or
    /// something is put aside of which no record says that it is done. Only
    /// [`Swap::recover`] leads out of that. If something else of that name is
    /// there, also what an earlier one left that is only in the way, it is
    /// [`Error::Exists`] and that stays, for `recover` to remove if it is the
    /// app's.
    pub(crate) fn new_folder(&self) -> Result<Begun<'a>> {
        let (id, root) = (self.id, self.root);
        // Without a name for its record nothing is exchanged.
        let file = record_file(self.state, id);
        let file = file.ok_or_else(|| Error::BadName(id.to_string()))?;
        // Not over one that was broken off: what that put aside would be lost.
        if !matches!(
            standing(&file, id, root),
            Standing::Clear | Standing::Whole(_)
        ) {
            return Err(Error::RestoreUnfinished(id.to_string()));
        }
        let scratch = root.join(RESTORE_DIR);
        // Before anything is there that would be removed if this fails. What is
        // there under that name is not the app's, and stays.
        make_folder(&scratch)?;
        reached(Moment::Begun);
        let new = scratch.join(NEW);
        let mark = Uuid::new_v4().to_string();
        let made = || {
            // Before anything is put there, and long before anything is moved.
            note(&scratch.join(MARK), mark.as_bytes())?;
            reached(Moment::Owned);
            make_folder(&new)
        };
        if let Err(error) = made() {
            // The folder was made here just now.
            tidy(root, self.held_limit);
            return Err(error);
        }
        Ok(Begun {
            swap: *self,
            new,
            mark,
        })
    }

    /// Makes the folder whole again, by the record and by what `.mcsm-restore`
    /// says of itself, and tells what that took.
    ///
    /// `may_move` is asked before anything is moved back, and what it gives is
    /// kept until all is: by it the caller keeps the server from being started
    /// or removed meanwhile, or refuses one that runs.
    // For whoever exchanges something that is never changed by hand.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn recover<G>(
        &self,
        may_move: impl FnOnce() -> Result<G>,
        on_step: &dyn Fn(SwapStep),
    ) -> Result<Recovered> {
        let recovered = self.recover_naming(may_move, on_step)?;
        Ok(recovered.0)
    }

    /// [`Swap::recover`], which also names what it kept beside while it took
    /// an exchange back, by its place in the folder: what was there instead of
    /// what came, or was changed since it came.
    pub(crate) fn recover_naming<G>(
        &self,
        may_move: impl FnOnce() -> Result<G>,
        on_step: &dyn Fn(SwapStep),
    ) -> Result<(Recovered, Vec<String>)> {
        let (id, root, limit) = (self.id, self.root, self.held_limit);
        let nothing = |recovered| Ok((recovered, Vec::new()));
        let Some(file) = record_file(self.state, id) else {
            return nothing(Recovered::Nothing);
        };
        let unfinished = || Error::RestoreUnfinished(id.to_string());
        match standing(&file, id, root) {
            Standing::Clear => nothing(Recovered::Nothing),
            // Nothing is moved or removed.
            Standing::Unknown => Err(unfinished()),
            // Told this once. Keeping the server from starting would gain nothing.
            Standing::Lost => {
                std::fs::remove_file(&file).map_err(|error| failed(&file, error))?;
                Err(unfinished())
            }
            Standing::Whole(None) => nothing(match clear(root, None, limit)? {
                true => Recovered::Tidied,
                false => Recovered::Nothing,
            }),
            Standing::Whole(Some(record)) => {
                let kept_beside = finish(root, &file, record, limit)?.len();
                if kept_beside > 0 {
                    tracing::info!(server = %id, kept_beside, "kept what came and was written since");
                }
                nothing(Recovered::Nothing)
            }
            Standing::Open(mut record) => {
                // Neither started nor removed while its folder is put together.
                let _kept = may_move()?;
                let purpose = record.purpose;
                let mut kept = take_back(root, &file, &mut record, limit, on_step)?;
                kept.extend(finish(root, &file, record, limit)?);
                Ok((Recovered::TakenBack(purpose), kept))
            }
        }
    }
}

impl Begun<'_> {
    /// Where what is to come is put, each thing at the place that its unit
    /// names as `comes`. What is there when the exchange ends without it, or is
    /// given up, is removed: nothing may be moved there that is to be kept.
    pub(crate) fn folder(&self) -> &Path {
        &self.new
    }

    /// Exchanges `units` and writes `files` anew, with all that comes in
    /// [`Begun::folder`] and on the disk.
    ///
    /// For the whole call the server is off and kept from being started, and
    /// nothing else is done in its folder: that is the caller's to see to, as
    /// it is for [`Swap::recover`] by `may_move`.
    ///
    /// What goes is deleted once all is in its place. `may_go` says of each
    /// such thing whether it may be, which is whether a backup made before
    /// holds all of it as it is now. It is asked twice, by the folder the thing
    /// is in and its place there: right before it is moved aside, in the folder
    /// of the server, and once more where it was put aside, when nothing finds
    /// it any more to write to it. If it fails nothing is taken away. One that
    /// always agrees deletes what no backup has.
    ///
    /// Before anything is written down the units and files are looked at, and
    /// refused if they could not be taken back: units of the same place or one
    /// in another, whatever the case of the letters; a file that is a unit or
    /// in one; a `was_there` or a `before` that is not what the disk has; and
    /// a unit in a folder that the server does not have. For what comes into
    /// such a folder the unit is the first folder that is missing, with all
    /// that comes in it: so `spot` cuts a place, and so putting a backup back
    /// names its units.
    ///
    /// `Err` is after the folder was made what it was, with nothing left of the
    /// exchange. Two are not. [`Error::RestoreUnfinished`]: the folder may be
    /// between the two or a record may say so, the server is not started, and
    /// all is left as it is for [`Swap::recover`]. And [`Error::Changed`] or a
    /// failure to read the mark: `.mcsm-restore` does not say any more that it
    /// is the folder that was made, so nothing is moved and nothing in it is
    /// removed.
    pub(crate) fn run(
        self,
        purpose: Purpose,
        units: Vec<Unit>,
        files: Vec<Rewritten>,
        may_go: &dyn Fn(&Path, &str) -> Result<()>,
        on_step: &dyn Fn(SwapStep),
    ) -> Result<()> {
        let Swap {
            state,
            id,
            root,
            held_limit: limit,
        } = self.swap;
        let unfinished = || Error::RestoreUnfinished(id.to_string());
        let scratch = root.join(RESTORE_DIR);
        // Not over one that is open, which `new_folder` saw none of: what that
        // put aside would be taken for what goes here, and deleted.
        if is_open(state, id) || is_there(&scratch.join(OLD)).unwrap_or(true) {
            return Err(unfinished());
        }
        // Only in the folder that was made for it. Another is not this one's to
        // exchange from, nor to remove.
        if mark_in(&scratch)?.as_ref() != Some(&self.mark) {
            return Err(Error::Changed {
                name: RESTORE_DIR.to_string(),
            });
        }
        let recorded = |mark: String| {
            // Without a name for its record nothing is exchanged.
            let file = record_file(state, id);
            let file = file.ok_or_else(|| Error::BadName(id.to_string()))?;
            let mut record = Record {
                schema: SCHEMA,
                id: mark,
                purpose,
                done: false,
                units,
                files,
                kept: Vec::new(),
            };
            record.refuse_untakable(root)?;
            // Which thing each of them is that comes, now that nothing is written
            // to it any more.
            for unit in &mut record.units {
                let comes = unit.comes.as_ref().map(|comes| path_of(&self.new, comes));
                unit.came = comes.as_ref().map(|comes| thing_at(comes)).transpose()?;
                unit.held = comes.as_ref().map(|comes| holds(comes)).transpose()?;
            }
            // Also as it is once all is moved: it is read again then as well.
            record.done = true;
            record.to_bytes(&file)?;
            record.done = false;
            Ok((file, record))
        };
        let (file, mut record) = match recorded(self.mark.clone()) {
            Ok(recorded) => recorded,
            Err(error) => {
                // Nothing of the server was touched.
                self.discard();
                return Err(error);
            }
        };
        if let Err(error) = write_record(&file, &record) {
            // It may be there all the same, as when only the last step of
            // writing it failed: then it says that the folder is not whole, and
            // has to find what it is about.
            if may_be_recorded(&file, id, &record.id) {
                tracing::warn!(server = %id, kind = error.kind(), "cannot tell whether an exchange is written down");
                return Err(unfinished());
            }
            // Nothing of the server was touched.
            self.discard();
            return Err(error);
        }
        reached(Moment::Recorded);

        // From here on it goes to its end or back, whoever asks for it to stop.
        on_step(SwapStep::Swapping);
        let Err(error) = exchange(root, &record, limit, may_go, on_step) else {
            on_step(SwapStep::Tidying);
            return finish(root, &file, record, limit).map(drop).map_err(|error| {
                tracing::warn!(server = %id, kind = error.kind(), "cannot note that all is in its place");
                unfinished()
            });
        };
        let back = take_back(root, &file, &mut record, limit, on_step).and_then(|kept| {
            // The server was held all the while, so nothing is expected here.
            if !kept.is_empty() {
                tracing::warn!(server = %id, "something was kept beside what was taken back at once");
            }
            on_step(SwapStep::Tidying);
            finish(root, &file, record, limit).map(drop)
        });
        match back {
            Ok(()) => Err(error),
            Err(why) => {
                tracing::warn!(server = %id, kind = why.kind(), "cannot take back what was exchanged in part");
                Err(unfinished())
            }
        }
    }

    /// Removes what was put together for one that is given up. If that fails it
    /// goes with the next [`Swap::recover`]. Nothing goes from a folder that is
    /// not the one that was made any more, or in which something is put aside.
    pub(crate) fn discard(self) {
        let Swap {
            state, id, root, ..
        } = self.swap;
        let scratch = root.join(RESTORE_DIR);
        let is_aside = || is_there(&scratch.join(OLD)).unwrap_or(true);
        let is_made = || matches!(mark_in(&scratch), Ok(Some(mark)) if mark == self.mark);
        if is_open(state, id) || is_aside() || !is_made() {
            tracing::warn!(server = %id, "what was put together for an exchange is not the one to remove");
            return;
        }
        tidy(root, self.swap.held_limit);
    }
}

/// Removes what was put together in `.mcsm-restore` for an exchange of which
/// nothing is written down. If that fails it goes the next time.
fn tidy(root: &Path, limit: Duration) {
    if let Err(error) = clear(root, None, limit) {
        tracing::warn!(
            kind = error.kind(),
            "cannot remove what was put together for an exchange"
        );
    }
}

/// Whether the record at `file` may be the one of the exchange `mark`, the
/// writing of which failed: it is, or what is there cannot be read. One that an
/// earlier exchange left is not.
fn may_be_recorded(file: &Path, id: &str, mark: &str) -> bool {
    match read_record(file, id) {
        Ok(None) => false,
        Ok(Some(record)) => record.id == mark,
        Err(_) => true,
    }
}

/// Whether the place `at` in a server folder is the place `other` or in it,
/// whatever the case of the letters: Windows takes both spellings for one.
fn is_at_or_in(at: &str, other: &str) -> bool {
    let (at, other) = (at.to_lowercase(), other.to_lowercase());
    let rest = at.strip_prefix(&other);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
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

/// [`recorded`] for whoever removes the records: all of them, or an error if
/// they cannot be listed to the last. A list that lacks one would let the
/// record go by which alone what was put aside is found again.
pub(crate) fn all_recorded(state: &Path) -> Result<Vec<String>> {
    let records = state.join(RECORDS);
    let unlisted = |error| failed(&records, error);
    let entries = match std::fs::read_dir(&records) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(unlisted(error)),
    };
    let mut ids: Vec<String> = Vec::new();
    for entry in entries {
        let name = entry.map_err(unlisted)?.file_name();
        let id = name.to_str().and_then(|name| name.strip_suffix(".json"));
        ids.extend(id.map(String::from));
    }
    Ok(ids)
}

/// What is exchanged in a server folder, written down before the first of it is.
#[derive(Serialize, Deserialize)]
struct Record {
    schema: u32,
    /// Which exchange this is. `.mcsm-restore` says the same of itself, or what
    /// is in it is not what this record is about.
    id: String,
    /// One that was written before there was anything but a backup to put back
    /// does not say, and neither does one of a backup since: what a record does
    /// not have is not written either, so that none grows when it is written
    /// again and is then more than is read.
    #[serde(default, skip_serializing_if = "Purpose::is_restore")]
    purpose: Purpose,
    /// The folder is whole, with what came or as it was, and all there is left
    /// to do is to remove `.mcsm-restore`.
    done: bool,
    units: Vec<Unit>,
    files: Vec<Rewritten>,
    /// What was kept beside while this was taken back, by its place in the
    /// server folder: whoever is told that all is back is told of these too,
    /// also when that is only at a later try.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    kept: Vec<String>,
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
    /// `thing_at`: only that very one is deleted when this is taken back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    came: Option<Identity>,
    /// What that held when it was written down, see `holds`. By this it is told
    /// whether something in it was made or written since, which is kept then. A
    /// record of before this was noted does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held: Option<String>,
}

impl Unit {
    /// The place in the server folder of what comes for it, which has the last
    /// name of `comes`.
    fn came_at(&self) -> Option<String> {
        let comes = self.comes.as_deref()?;
        let (folder, _) = self.at.rsplit_once('/').unzip();
        let names: Vec<&str> = folder.into_iter().chain([last(comes)]).collect();
        Some(names.join("/"))
    }

    pub(crate) fn new(at: impl Into<String>, was_there: bool, comes: Option<&str>) -> Unit {
        Unit {
            at: at.into(),
            was_there,
            comes: comes.map(String::from),
            // Noted when it is written down, see `Begun::run`.
            came: None,
            held: None,
        }
    }
}

/// A file that is not exchanged but written anew: the `server.json` when the whole
/// server goes back, and the settings when the world has another name.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Rewritten {
    pub(crate) name: String,
    /// `None` if there was none.
    pub(crate) before: Option<Vec<u8>>,
    pub(crate) after: Vec<u8>,
}

impl Record {
    /// Fails if its units and files contradict each other or what is in the
    /// folder `root` of the server: what is exchanged by such a record could
    /// not be taken back by it.
    fn refuse_untakable(&self, root: &Path) -> Result<()> {
        // Nothing is looked for at a place that cannot be one.
        if let Some(name) = self.unsound() {
            return Err(Error::BadName(name.to_string()));
        }
        let meet = |a: &str, b: &str| is_at_or_in(a, b) || is_at_or_in(b, a);
        for (index, unit) in self.units.iter().enumerate() {
            // What is in another goes aside with it, and is not found again.
            if self.units[..index]
                .iter()
                .any(|other| meet(&unit.at, &other.at))
            {
                return Err(Error::BadName(unit.at.clone()));
            }
            // The folders on the way to it are held while it is moved.
            if let Some((folder, _)) = unit.at.rsplit_once('/')
                && !spot(root, folder)?.is_there
            {
                let folder = path_of(root, folder);
                return Err(failed(&folder, ErrorKind::NotFound.into()));
            }
            // By this it is told later whether it is aside or was never there.
            if spot(root, &unit.at)?.is_there != unit.was_there {
                return Err(Error::ChangedOnDisk(path_of(root, &unit.at)));
            }
        }
        for file in &self.files {
            // Written anew it is another file than the one that came.
            if self.units.iter().any(|unit| meet(&file.name, &unit.at)) {
                return Err(Error::BadName(file.name.clone()));
            }
            // What is taken back to is what was there.
            let path = root.join(&file.name);
            if read_whole(&path, MAX_SETTINGS)? != file.before {
                return Err(Error::ChangedOnDisk(path));
            }
        }
        Ok(())
    }

    /// Whether the place `at` in the server folder is one that this record is
    /// about, or is in one or has one in it: where a unit is or was, where what
    /// came for it is, or a file that is written anew. Such a place may be empty
    /// just now, with the thing aside, and is still not free.
    fn names(&self, at: &str) -> bool {
        let meet = |other: &str| is_at_or_in(at, other) || is_at_or_in(other, at);
        let of_unit =
            |unit: &Unit| meet(&unit.at) || unit.came_at().is_some_and(|came| meet(&came));
        self.units.iter().any(of_unit) || self.files.iter().any(|file| meet(&file.name))
    }

    /// What in it cannot be: a place that is not in the server folder or is the
    /// app's own there, a file that is never written anew, or that it is not of
    /// this version of the app.
    fn unsound(&self) -> Option<&str> {
        let is_place = |path: &str| path.split('/').all(is_stored_name);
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

/// Whether the folder `dir` of the server `id` is between how it was and what was
/// to come, or may be for all that can be read: it is not started then. Whoever
/// starts a server, takes an exchange back or begins one is told by `standing`.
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
        // is told why. Only a record says that an exchange is unfinished in it.
        Err(_) => !matches!(read_record(&file, id), Ok(None)),
    }
}

/// Whether a record says that something is being exchanged in the folder of the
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

/// How far an exchange in the folder of a server is.
enum Standing {
    /// Nothing is left of any.
    Clear,
    /// The folder is whole, as it was or with what came, and what is left is
    /// only in the way: a record that says so, or without one what was put
    /// together before anything was moved.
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
/// which exchange it says it is of. Only "not found" says that something is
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

/// The id of the exchange that `.mcsm-restore` says it is of. `None` if nothing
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

/// Holds `.mcsm-restore` and the folders in it of what was put aside and what is
/// to come, so that they stay the folders they are while things are moved: none
/// of them is a link, and none can become one. Fails unless it is of the
/// exchange that `record` is of.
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

/// Makes a small file of the app's own in `.mcsm-restore`, never through
/// something that is there. It is on the disk when this returns.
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
/// together there. None of them is exchanged, whatever for.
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
///
/// If the volume does not say which of the two it is, that is an error: taken
/// for the other kind, the same thing would be another one the next time.
fn thing_at(path: &Path) -> Result<Identity> {
    let (Stamp { id, file }, keeps_id) = stamp_for_rename(path)?;
    let (volume, number, made) = id;
    Ok(match file {
        _ if keeps_id => (volume, number, 0),
        Some((size, written)) => (volume, size, written),
        None => (volume, 0, made),
    })
}

/// What the file or folder at `path` holds, in few letters: each file in it by
/// its place, its size and when it was last written, each folder and link by its
/// place. Neither its own name nor moving it changes that. What is made, removed
/// or written in it does, unless whoever writes sets size and time back.
fn holds(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    let mut left = vec![(String::new(), path.to_path_buf())];
    while let Some((at, path)) = left.pop() {
        let unread = |error| failed(&path, error);
        // Asked of the thing itself: a folder can have it as it was before.
        let found = std::fs::symlink_metadata(&path).map_err(unread)?;
        let kind = match (is_link(&found), found.is_dir()) {
            (true, _) => "link",
            (false, true) => "folder",
            (false, false) => "file",
        };
        hash.update(format!("{kind}\0{at}\0"));
        match kind {
            "file" => hash.update(format!("{} {}\0", found.len(), found.last_write_time())),
            "folder" => {
                let names: io::Result<Vec<OsString>> = std::fs::read_dir(&path)
                    .and_then(|entries| entries.map(|entry| Ok(entry?.file_name())).collect());
                let mut names = names.map_err(unread)?;
                names.sort();
                for name in names {
                    let at = format!("{at}/{}", name.to_string_lossy());
                    left.push((at, path.join(name)));
                }
            }
            _ => {}
        }
    }
    let hash = hash.finalize();
    Ok(hash.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Whether what is at `path` is known to be what came for `unit` and to hold
/// just what it held then. Only such a thing is deleted with `.mcsm-restore`.
/// What the record does not say, and what cannot be looked at, is not known.
fn is_known(unit: &Unit, path: &Path) -> bool {
    let is_it = unit.came.is_some() && thing_at(path).ok() == unit.came;
    is_it && unit.held.is_some() && holds(path).ok() == unit.held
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

/// Renames within the server folder, never over something.
fn moved(from: &Path, to: &Path, limit: Duration) -> Result<()> {
    patiently(limit, || move_new(from, to)).map_err(|error| match error {
        error if is_held(&error) => Error::InUse {
            name: name_of(from),
        },
        error => error,
    })
}

/// Moves what is there aside and what is to come into its place, name by name,
/// and writes the files that are written anew. Nothing goes of which `may_go`
/// fails. What it leaves when it fails is for `take_back`.
fn exchange(
    root: &Path,
    record: &Record,
    limit: Duration,
    may_go: &dyn Fn(&Path, &str) -> Result<()>,
    on_step: &dyn Fn(SwapStep),
) -> Result<()> {
    let scratch = root.join(RESTORE_DIR);
    let (old, new) = (scratch.join(OLD), scratch.join(NEW));
    make_folder(&old)?;
    let _held = hold_scratch(&scratch, record)?;
    for unit in &record.units {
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
            moved(&place, &aside, limit)?;
            reached(Moment::Moved);
            // And now that nothing finds it any more: what was written while it
            // went is not deleted with it.
            may_go(&old, &unit.at)?;
        }
        if let Some(comes) = &unit.comes {
            let _way = (way(root, &unit.at)?, way(&new, comes)?);
            reached(Moment::Moving);
            let to = place.with_file_name(last(comes));
            moved(&path_of(&new, comes), &to, limit)?;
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
/// record and by what is in `old`, and names what it kept beside.
///
/// Nothing that is there keeps it from that. A unit that had something and has
/// nothing in `old` is as it was: its turn never came, or it is back. Of every
/// other unit, what lies at its place goes away from there, and what is in
/// `old` goes back. What went away is deleted with `.mcsm-restore` only if it
/// is known to be what came and to hold just what it held then; all else is
/// kept beside under a name that is free, and nothing is deleted here.
///
/// So this fails only while something cannot be moved, read or written, and
/// the next try goes on from there: each step is one rename or one file, and
/// each is looked for on the disk before it is taken.
fn take_back(
    root: &Path,
    file: &Path,
    record: &mut Record,
    limit: Duration,
    on_step: &dyn Fn(SwapStep),
) -> Result<Vec<String>> {
    let scratch = root.join(RESTORE_DIR);
    let _held = hold_scratch(&scratch, record)?;
    let (units, files) = (record.units.clone(), record.files.clone());
    let mut back = Back {
        root,
        old: scratch.join(OLD),
        new: scratch.join(NEW),
        file,
        // Also what an earlier try kept, which told nobody.
        kept: record.kept.clone(),
        record,
        limit,
        on_step,
    };
    for file in files.iter().rev() {
        back.rewritten(file)?;
    }
    for unit in units.iter().rev() {
        back.unit(unit)?;
    }
    Ok(back.kept)
}

/// One try to take an exchange back.
struct Back<'a> {
    root: &'a Path,
    old: PathBuf,
    new: PathBuf,
    /// Where the record is.
    file: &'a Path,
    record: &'a mut Record,
    limit: Duration,
    on_step: &'a dyn Fn(SwapStep),
    /// The places of what was kept beside.
    kept: Vec<String>,
}

impl Back<'_> {
    /// Takes one unit back, see `take_back`.
    fn unit(&mut self, unit: &Unit) -> Result<()> {
        let aside = path_of(&self.old, &unit.at);
        let is_aside = is_there(&aside)?;
        // As it was before, whatever is beside it.
        if unit.was_there && !is_aside {
            return Ok(());
        }
        let at = unit.came_at().unwrap_or_else(|| unit.at.clone());
        let place = path_of(self.root, &at);
        let source = unit.comes.as_ref().map(|comes| path_of(&self.new, comes));
        let source = source.as_ref().zip(unit.comes.as_ref());

        // What lies at the place goes to where what came was put for it. It is
        // looked at only there, where nothing finds it any more: what is
        // written to it while it waits to be moved is seen then. If something
        // is there already, it is not what came, and goes beside at once.
        if let Some(_way) = self.way_to(&unit.at, false)?
            && is_there(&place)?
        {
            let free = source.filter(|(source, _)| !is_there(source).unwrap_or(true));
            let free = free.and_then(|(source, comes)| Some((source, way(&self.new, comes).ok()?)));
            match free {
                Some((source, _way)) => {
                    (self.on_step)(SwapStep::Moving);
                    moved(&place, source, self.limit)?;
                    reached(Moment::MovedBack);
                }
                None => self.set_beside(&place, &at)?,
            }
        }
        if let Some((source, comes)) = source
            && is_there(source)?
            && !is_known(unit, source)
        {
            let _way = (self.way_to(&unit.at, true)?, way(&self.new, comes)?);
            self.set_beside(source, &at)?;
        }
        if is_aside {
            let _way = (self.way_to(&unit.at, true)?, way(&self.old, &unit.at)?);
            (self.on_step)(SwapStep::Moving);
            moved(&aside, &path_of(self.root, &unit.at), self.limit)?;
            reached(Moment::MovedBack);
        }
        Ok(())
    }

    /// Puts back a file that was written anew. What someone made of it since
    /// is kept beside first: at no moment is there none, without which the
    /// server could not even be read.
    fn rewritten(&mut self, file: &Rewritten) -> Result<()> {
        let path = self.root.join(&file.name);
        let mut tries = 0;
        loop {
            // No file that could be read: kept as it is, not as a copy.
            if is_no_file(&path, MAX_SETTINGS)? {
                self.set_beside(&path, &file.name)?;
            }
            let now = read_whole(&path, MAX_SETTINGS)?;
            if now == file.before {
                return Ok(());
            }
            // Neither as it was nor as it was written here: someone's own.
            if let Some(now) = now.as_ref().filter(|now| **now != file.after) {
                let (name, is_new) = keep_beside(self.root, &file.name, now, self.record)?;
                if is_new {
                    reached(Moment::KeptBeside);
                }
                self.note_kept(name);
            }
            // Asked before each try: what is written while a program still has
            // the file open is not what was kept, and is kept first.
            let is_same = || match read_whole(&path, MAX_SETTINGS)? == now {
                true => Ok(()),
                false => Err(Error::ChangedOnDisk(path.clone())),
            };
            let put_back = match &file.before {
                Some(before) => write_atomic_if(&path, before, is_same),
                None => is_same().and_then(|()| remove_file(&path)),
            };
            tries += 1;
            match put_back {
                Err(Error::ChangedOnDisk(_)) if tries < KEEPS => {}
                put_back => return put_back,
            }
        }
    }

    /// Holds the folders on the way to the place `at` in the server folder, as
    /// `way` does. What has the name of one and is none, a link or a file, is
    /// kept beside first: nothing is moved through it, and it must not keep
    /// what was there from going back. One that is missing is made if `make`
    /// says so; otherwise this is `None`, and nothing is at the place.
    fn way_to(&mut self, at: &str, make: bool) -> Result<Option<Vec<File>>> {
        let folders = at.rsplit_once('/').map(|(folders, _)| folders.split('/'));
        let (mut held, mut so_far) = (Vec::new(), String::new());
        for folder in folders.into_iter().flatten() {
            so_far = match so_far.is_empty() {
                true => folder.to_string(),
                false => format!("{so_far}/{folder}"),
            };
            let path = path_of(self.root, &so_far);
            let is_missing = match std::fs::symlink_metadata(&path) {
                Ok(found) if found.is_dir() && !is_link(&found) => false,
                Ok(_) => {
                    self.set_beside(&path, &so_far)?;
                    true
                }
                Err(error) if error.kind() == ErrorKind::NotFound => true,
                Err(error) => return Err(failed(&path, error)),
            };
            if is_missing && !make {
                return Ok(None);
            }
            if is_missing {
                make_folder(&path)?;
            }
            held.push(hold(&path)?);
        }
        Ok(Some(held))
    }

    /// Looks once more at what came and lies in `new`, right before it goes
    /// with `.mcsm-restore`: a program that had it open while it was moved
    /// there can have written to it since it was looked at. Only what is still
    /// known to be what came goes, and all else is kept beside. A file goes at
    /// once, as the one that was looked at; a folder is left to `clear`.
    fn keep_changed(&mut self, units: &[Unit]) -> Result<()> {
        for unit in units {
            let Some(comes) = &unit.comes else { continue };
            let source = path_of(&self.new, comes);
            let stamp = match open_plain(&source).and_then(|file| stamp_of(&file)) {
                Ok(stamp) => stamp,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(failed(&source, error)),
            };
            if is_known(unit, &source) {
                if stamp.file.is_none() {
                    continue;
                }
                match patiently(self.limit, || erase(&source, stamp, true)) {
                    // Written in this very moment.
                    Err(Error::Changed { .. }) => {}
                    erased => {
                        erased?;
                        reached(Moment::PartCleared);
                        continue;
                    }
                }
            }
            let at = unit.came_at().unwrap_or_else(|| unit.at.clone());
            let _way = (self.way_to(&unit.at, true)?, way(&self.new, comes)?);
            self.set_beside(&source, &at)?;
        }
        Ok(())
    }

    /// Moves what is at `from` to a free name beside the place `at` of the
    /// server folder. Whoever calls holds the folders on the way to both.
    fn set_beside(&mut self, from: &Path, at: &str) -> Result<()> {
        let name = free_beside(self.root, at, self.record)?;
        (self.on_step)(SwapStep::Moving);
        moved(from, &path_of(self.root, &name), self.limit)?;
        reached(Moment::KeptBeside);
        self.note_kept(name);
        Ok(())
    }

    /// Notes in the record that something was kept beside at `name`, so that
    /// it is told also if all is back only at a later try. A record that
    /// cannot take it stays as it was: it has to be written once more, as done.
    fn note_kept(&mut self, name: String) {
        if self.kept.contains(&name) {
            return;
        }
        self.kept.push(name.clone());
        self.record.kept.push(name);
        if let Err(error) = write_record(self.file, self.record) {
            tracing::warn!(kind = error.kind(), "cannot note what was kept beside");
            self.record.kept.pop();
        }
    }
}

/// Whether something is at `path` that is no file to be read whole: a link, a
/// folder, or more than `limit`.
fn is_no_file(path: &Path, limit: u64) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(found) => Ok(is_link(&found) || found.is_dir() || found.len() > limit),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failed(path, error)),
    }
}

/// The place beside `at` with the `nth` name for what someone made of it:
/// `<name>.edited`, `<name>.edited-2` and so on. The name is cut short as far
/// as that takes to be one a file can have: otherwise nothing could be kept
/// beside a thing with a long name, at any try.
fn beside(at: &str, nth: u32) -> String {
    let ending = match nth {
        1 => ".edited".to_string(),
        nth => format!(".edited-{nth}"),
    };
    let (folder, name) = at.rsplit_once('/').unzip();
    let name = name.unwrap_or(at);
    let room = MAX_FILE_NAME - ending.len();
    let mut units = 0;
    let fits = |letter: &char| {
        units += letter.len_utf16();
        units <= room
    };
    let base: String = name.chars().take_while(fits).collect();
    let names: Vec<&str> = folder.into_iter().chain([base.as_str()]).collect();
    format!("{}{ending}", names.join("/"))
}

/// A place beside `at` in the folder `root` that nothing has and that `record`
/// names nothing by: what is aside has to go back to its place.
fn free_beside(root: &Path, at: &str, record: &Record) -> Result<String> {
    let mut nth = 1;
    loop {
        let place = beside(at, nth);
        if !record.names(&place) && !is_there(&path_of(root, &place))? {
            return Ok(place);
        }
        nth += 1;
    }
}

/// Keeps `bytes`, which someone wrote to the file at the place `at` of the
/// folder `root`, in a file beside it under a name as of `free_beside`, and
/// tells its place. One that an earlier try kept is not kept again: then it
/// tells that place, and that nothing was written.
fn keep_beside(root: &Path, at: &str, bytes: &[u8], record: &Record) -> Result<(String, bool)> {
    let is_kept = |beside: &Path| {
        let found = std::fs::metadata(beside);
        found.is_ok_and(|found| found.len() == bytes.len() as u64)
            && std::fs::read(beside).is_ok_and(|kept| kept == bytes)
    };
    let mut nth = 1;
    loop {
        let place = beside(at, nth);
        let free = path_of(root, &place);
        if !record.names(&place) {
            if is_kept(&free) {
                return Ok((place, false));
            }
            if !is_there(&free)? {
                // All of it or nothing gets the name, and never over something:
                // the half of one would be passed over at the next try, for
                // another beside it.
                let named = long_path(&free).map_err(|error| failed(&free, error))?;
                match stage(&free, bytes)?.persist_noclobber(named) {
                    Ok(_) => return Ok((place, true)),
                    Err(taken) if taken.error.kind() == ErrorKind::AlreadyExists => {}
                    Err(other) => return Err(unwritten(&free, other.error)),
                }
            }
        }
        nth += 1;
    }
}

/// Removes a file, if it is there.
fn remove_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(path, error)),
        _ => Ok(()),
    }
}

/// Notes that the folder is whole, removes what is left in it and then the record,
/// and names what it kept beside instead of removing it.
/// `Ok` also if something of `.mcsm-restore` could not be removed or looked at
/// yet: the record stays then, so that it goes at the next start of the app.
fn finish(root: &Path, file: &Path, mut record: Record, limit: Duration) -> Result<Vec<String>> {
    if !record.done {
        settle(root)?;
        reached(Moment::Unmarked);
        record.done = true;
        write_record(file, &record)?;
        reached(Moment::Marked);
    }
    let (kept, tidied) = keep_changed(root, file, &mut record, limit);
    let cleared = tidied.and_then(|()| clear(root, Some(&record), limit));
    if let Err(error) = cleared {
        tracing::warn!(kind = error.kind(), "cannot remove what an exchange left");
        return Ok(kept);
    }
    reached(Moment::Cleared);
    if let Err(error) = std::fs::remove_file(file) {
        tracing::warn!(kind = %error.kind(), "cannot remove the record of an exchange");
    }
    Ok(kept)
}

/// [`Back::keep_changed`] for an exchange that is whole, and the places of what
/// that kept beside. Only while `old` is there, which is the first to go: after
/// that a folder in `new` may be removed in part, and is what came all the same.
fn keep_changed(
    root: &Path,
    file: &Path,
    record: &mut Record,
    limit: Duration,
) -> (Vec<String>, Result<()>) {
    let scratch = root.join(RESTORE_DIR);
    let units = record.units.clone();
    let held = match is_there(&scratch.join(OLD)) {
        Ok(true) => hold_scratch(&scratch, record),
        Ok(false) => return (Vec::new(), Ok(())),
        Err(error) => Err(error),
    };
    let mut back = Back {
        root,
        old: scratch.join(OLD),
        new: scratch.join(NEW),
        file,
        kept: Vec::new(),
        record,
        limit,
        on_step: &|_| {},
    };
    let tidied = held.and_then(|_held| back.keep_changed(&units));
    (back.kept, tidied)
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
/// goes only for the exchange `of` which the mark says it is, and without a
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
    fn unpacked<'a>(swap: &Swap<'a>) -> (Begun<'a>, Vec<Unit>) {
        let begun = swap.new_folder().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(begun.folder().join(name), name.replace(".txt", " new")).unwrap();
        }
        let unit = |name: &str, was_there| Unit::new(name, was_there, Some(name));
        let units = vec![
            unit("a.txt", true),
            unit("b.txt", true),
            unit("c.txt", false),
        ];
        (begun, units)
    }

    fn free(_: &Path, _: &str) -> Result<()> {
        Ok(())
    }

    /// Begins an exchange and ends the program at the turn of its second unit.
    fn broken_off(place: &Place) {
        let swap = place.swap();
        let (begun, units) = unpacked(&swap);
        let turns = Cell::new(0);
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(Purpose::Core, units, Vec::new(), &free, &|step| {
                turns.set(turns.get() + usize::from(step == SwapStep::Unit));
                if turns.get() == 2 {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
    }

    /// All that is in `folder` and below, with what the files hold.
    fn all_in(folder: &Path) -> Vec<(String, String)> {
        let mut all = Vec::new();
        for name in names_of(folder) {
            let path = folder.join(&name);
            if path.is_dir() {
                let within = all_in(&path).into_iter();
                all.push(pair(&name, "<folder>"));
                all.extend(within.map(|(at, text)| (format!("{name}/{at}"), text)));
            } else {
                all.push((name, std::fs::read_to_string(path).unwrap()));
            }
        }
        all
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
        assert_eq!(told, Recovered::TakenBack(Purpose::Restore));
        let level = std::fs::read_to_string(place.root.join("world/level.dat")).unwrap();
        assert_eq!(level, "old");
        // Such a record does not say what the world that came held, so that one
        // is kept beside.
        let all = ["a.txt", "b.txt", "world", "world.edited"];
        assert_eq!(names_of(&place.root), all);
        let kept = std::fs::read_to_string(place.root.join("world.edited/level.dat")).unwrap();
        assert_eq!(kept, "new");
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn a_swap_that_fails_leaves_all_as_it_was() {
        let place = Place::new();
        let before = place.holds();
        let swap = place.swap();
        let (begun, units) = unpacked(&swap);
        // Another program has the second one open.
        let mut held = OpenOptions::new();
        let held = held.read(true).share_mode(0);
        let held = held.open(place.root.join("b.txt")).unwrap();

        let steps = Cell::new(0);
        let failed = begun.run(Purpose::Core, units, Vec::new(), &free, &|step| {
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
        broken_off(&place);
        let between = [pair("a.txt", "a new"), pair("b.txt", "old b")];
        assert_eq!(place.holds(), between);
        assert!(place.is_unfinished() && place.has_rest());

        // Not while whoever asks says that it may not be.
        let refused = swap.recover(|| Err::<(), _>(Error::AlreadyRunning("a".into())), &|_| {});
        assert!(matches!(refused, Err(Error::AlreadyRunning(_))));
        assert!(place.is_unfinished());

        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        assert_eq!(place.holds(), before);
        assert!(!place.is_unfinished() && !place.has_rest());
        // It is told once.
        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::Nothing);
    }

    #[test]
    fn nothing_is_begun_over_one_that_is_open() {
        let place = Place::new();
        let swap = place.swap();
        broken_off(&place);
        let scratch = place.root.join(RESTORE_DIR);
        let record = place.state.join(RECORDS).join("a.json");
        let left = (all_in(&scratch), std::fs::read(&record).unwrap());
        // `a.txt` from before is only there.
        assert!(left.0.contains(&pair("old/a.txt", "old a")));

        let refused = swap.new_folder().map(drop);
        assert!(matches!(refused, Err(Error::RestoreUnfinished(id)) if id == "a"));
        assert_eq!((all_in(&scratch), std::fs::read(&record).unwrap()), left);

        // Nor where something is put aside and no record says of what.
        std::fs::remove_file(&record).unwrap();
        let refused = swap.new_folder().map(drop);
        assert!(matches!(refused, Err(Error::RestoreUnfinished(_))));
        assert_eq!(all_in(&scratch), left.0);
        // Nor where the record is all that is left of one.
        std::fs::write(&record, &left.1).unwrap();
        let away = place.root.join("away");
        std::fs::rename(&scratch, &away).unwrap();
        let refused = swap.new_folder().map(drop);
        assert!(matches!(refused, Err(Error::RestoreUnfinished(_))));
        assert!(!scratch.exists() && record.exists());
        std::fs::rename(&away, &scratch).unwrap();

        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        swap.new_folder().unwrap().discard();
        assert!(!place.has_rest());
    }

    #[test]
    fn a_record_that_says_done_holds_up_nothing() {
        let place = Place::new();
        let swap = place.swap();
        // One went to its end, and its record could not be removed.
        let (begun, units) = unpacked(&swap);
        begun
            .run(Purpose::Core, units, Vec::new(), &free, &|_| {})
            .unwrap();
        let record = Record {
            schema: SCHEMA,
            id: Uuid::new_v4().to_string(),
            purpose: Purpose::Core,
            done: true,
            units: Vec::new(),
            files: Vec::new(),
            kept: Vec::new(),
        };
        let file = place.state.join(RECORDS).join("a.json");
        write_record(&file, &record).unwrap();

        let begun = swap.new_folder().unwrap();
        std::fs::write(begun.folder().join("a.txt"), "third a").unwrap();
        let units = vec![Unit::new("a.txt", true, Some("a.txt"))];
        begun
            .run(Purpose::Core, units, Vec::new(), &free, &|_| {})
            .unwrap();
        assert_eq!(place.holds()[0], pair("a.txt", "third a"));
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn what_is_given_up_goes_and_nothing_else() {
        let place = Place::new();
        let before = place.holds();
        let swap = place.swap();
        let (begun, _) = unpacked(&swap);
        // While one is there no other is begun, and the first is none the worse.
        let second = swap.new_folder().map(drop);
        assert!(matches!(second, Err(Error::Exists { .. })));
        assert!(begun.folder().join("c.txt").exists());
        begun.discard();
        assert_eq!(place.holds(), before);
        assert!(!place.has_rest());

        // Where something is put aside, nothing is removed.
        let (begun, _) = unpacked(&swap);
        let scratch = place.root.join(RESTORE_DIR);
        std::fs::create_dir(scratch.join(OLD)).unwrap();
        std::fs::write(scratch.join(OLD).join("world"), "theirs").unwrap();
        let left = all_in(&scratch);
        begun.discard();
        assert_eq!(all_in(&scratch), left);
        std::fs::remove_dir_all(scratch.join(OLD)).unwrap();

        // Nor in a folder that is no longer the one that was made.
        swap.recover(|| Ok(()), &|_| {}).unwrap();
        let (begun, _) = unpacked(&swap);
        let other = Uuid::new_v4().to_string();
        std::fs::write(scratch.join(MARK), other).unwrap();
        let left = all_in(&scratch);
        begun.discard();
        assert_eq!(all_in(&scratch), left);
    }

    #[test]
    fn what_is_begun_and_let_go_is_only_in_the_way() {
        let place = Place::new();
        let before = place.holds();
        let swap = place.swap();
        // As after an early return or a panic of whoever began it.
        drop(unpacked(&swap));
        assert!(!place.is_unfinished());
        assert_eq!(place.holds(), before);
        let again = swap.new_folder().map(drop);
        assert!(matches!(again, Err(Error::Exists { .. })));

        // Nothing was taken back, so nothing says what for.
        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::Tidied);
        assert!(!place.has_rest());
        swap.new_folder().unwrap().discard();
    }

    #[test]
    fn a_folder_whose_mark_is_gone_is_not_exchanged() {
        let place = Place::new();
        let before = place.holds();
        let swap = place.swap();
        let scratch = place.root.join(RESTORE_DIR);
        let record = place.state.join(RECORDS).join("a.json");
        let other = Uuid::new_v4().to_string();
        for mark in [None, Some(other)] {
            let (begun, units) = unpacked(&swap);
            std::fs::remove_file(scratch.join(MARK)).unwrap();
            if let Some(mark) = &mark {
                std::fs::write(scratch.join(MARK), mark).unwrap();
            }
            let left = all_in(&scratch);
            let refused = begun.run(Purpose::Core, units, Vec::new(), &free, &|_| {});
            assert!(matches!(refused, Err(Error::Changed { .. })));
            // Nothing in it is taken for what was made.
            assert_eq!(all_in(&scratch), left);
            assert_eq!(place.holds(), before);
            assert!(!place.is_unfinished() && !record.exists());
            std::fs::remove_dir_all(&scratch).unwrap();
        }
    }

    /// What `run` says of units and files that contradict each other or the
    /// disk, after which nothing is left of it.
    fn refused(units: &[(&str, bool)], files: &[(&str, Option<&str>)]) -> Error {
        let place = Place::new();
        std::fs::create_dir(place.root.join("libs")).unwrap();
        std::fs::write(place.root.join("libs/x.jar"), "old x").unwrap();
        std::fs::write(place.root.join(PROPERTIES_FILE), "a=b").unwrap();
        let before = all_in(&place.root);
        let swap = place.swap();
        let begun = swap.new_folder().unwrap();
        // Something comes for each of them.
        let unit = |(at, was_there): &(&str, bool)| {
            let comes = at.to_lowercase().replace('/', "-");
            std::fs::write(begun.folder().join(&comes), "new").unwrap();
            Unit::new(*at, *was_there, Some(&comes))
        };
        let units = units.iter().map(unit).collect();
        let file = |(name, before): &(&str, Option<&str>)| Rewritten {
            name: name.to_string(),
            before: before.map(|before| before.as_bytes().to_vec()),
            after: b"c=d".to_vec(),
        };
        let files = files.iter().map(file).collect();
        let refused = begun.run(Purpose::Core, units, files, &free, &|_| {});
        assert_eq!(all_in(&place.root), before);
        assert!(!place.is_unfinished() && !place.has_rest());
        refused.unwrap_err()
    }

    #[test]
    fn units_that_contradict_each_other_or_the_disk_are_not_written_down() {
        let is_name = |error: Error, name: &str| matches!(error, Error::BadName(at) if at == name);
        let ends_with = |error: Error, name: &str| match error {
            Error::ChangedOnDisk(path) => path.ends_with(name),
            _ => false,
        };
        // One place twice, in any case of letters, and one in another.
        assert!(is_name(
            refused(&[("a.txt", true), ("A.TXT", true)], &[]),
            "A.TXT"
        ));
        assert!(is_name(
            refused(&[("libs", true), ("LIBS/x.jar", true)], &[]),
            "LIBS/x.jar"
        ));
        assert!(is_name(
            refused(&[("libs/x.jar", true), ("libs", true)], &[]),
            "libs"
        ));
        // A file that is written anew and is exchanged too, or is in what is.
        let settings = [(PROPERTIES_FILE, Some("a=b"))];
        let unit = [("Server.Properties", true)];
        assert!(is_name(refused(&unit, &settings), PROPERTIES_FILE));
        // What is said to be there and is not, and the other way round.
        assert!(ends_with(refused(&[("c.txt", true)], &[]), "c.txt"));
        assert!(ends_with(refused(&[("a.txt", false)], &[]), "a.txt"));
        // A file that is not as it is said to have been.
        let other = [(PROPERTIES_FILE, Some("a=c"))];
        assert!(ends_with(refused(&[], &other), PROPERTIES_FILE));
        let none = [(PROPERTIES_FILE, None)];
        assert!(ends_with(refused(&[], &none), PROPERTIES_FILE));
        // A place in a folder that is not there: the folder is what comes.
        let missing = refused(&[("mods/x.jar", false)], &[]);
        assert!(
            matches!(missing, Error::Io { source, .. } if source.kind() == ErrorKind::NotFound)
        );
    }

    #[test]
    fn a_record_that_may_be_on_the_disk_is_not_taken_for_unwritten() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.json");
        let record = |done: bool| Record {
            schema: SCHEMA,
            id: Uuid::new_v4().to_string(),
            purpose: Purpose::Core,
            done,
            units: Vec::new(),
            files: Vec::new(),
            kept: Vec::new(),
        };
        let ours = record(false);
        assert!(!may_be_recorded(&file, "a", &ours.id));
        // One that an earlier exchange left, which is done.
        write_record(&file, &record(true)).unwrap();
        assert!(!may_be_recorded(&file, "a", &ours.id));
        write_record(&file, &ours).unwrap();
        assert!(may_be_recorded(&file, "a", &ours.id));
        // What cannot be read may be it.
        std::fs::write(&file, "{").unwrap();
        assert!(may_be_recorded(&file, "a", &ours.id));
    }

    #[test]
    fn what_came_and_was_changed_since_is_kept_beside() {
        let place = Place::new();
        let swap = place.swap();
        // A file, and a folder where none was, with something that goes back to
        // the name such a thing would be kept under.
        std::fs::write(place.root.join("a.txt.edited"), "earlier").unwrap();
        let before = place.holds();
        let begun = swap.new_folder().unwrap();
        std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
        std::fs::create_dir(begun.folder().join("world")).unwrap();
        std::fs::write(begun.folder().join("world/level.dat"), "level").unwrap();
        let units = vec![
            Unit::new("a.txt", true, Some("a.txt")),
            Unit::new("a.txt.edited", true, None),
            Unit::new("world", false, Some("world")),
        ];
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(Purpose::Restore, units, Vec::new(), &free, &|step| {
                if step == SwapStep::Tidying {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        // The server is played on without the app.
        std::fs::write(place.root.join("a.txt"), "a played").unwrap();
        std::fs::create_dir(place.root.join("world/region")).unwrap();
        std::fs::write(place.root.join("world/region/r.mca"), "built").unwrap();

        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Restore));
        let kept = [
            pair("a.txt.edited-2", "a played"),
            pair("world.edited", "<folder>"),
            pair("world.edited/level.dat", "level"),
            pair("world.edited/region", "<folder>"),
            pair("world.edited/region/r.mca", "built"),
        ];
        let mut expected = [before, kept.to_vec()].concat();
        expected.sort();
        assert_eq!(all_in(&place.root), expected);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    /// A list that may lack one says nothing to whoever removes the records.
    #[test]
    fn the_records_are_listed_whole_or_not_at_all() {
        let place = Place::new();
        assert!(all_recorded(&place.state).unwrap().is_empty());
        let folder = place.state.join(RECORDS);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.json"), "{}").unwrap();
        assert_eq!(all_recorded(&place.state).unwrap(), ["a"]);
        {
            // `FILE_FLAG_BACKUP_SEMANTICS` opens a folder; shared with nobody.
            let mut options = OpenOptions::new();
            let options = options.read(true).share_mode(0).custom_flags(0x0200_0000);
            let _held = options.open(&folder).unwrap();
            assert!(recorded(&place.state).is_empty());
            assert!(all_recorded(&place.state).is_err());
        }
        assert_eq!(all_recorded(&place.state).unwrap(), ["a"]);
    }

    /// Two files that came for `a.txt` and `b.txt`, exchanged to the last, with
    /// the program ended before that is noted.
    fn two_files_came(place: &Place) {
        let begun = place.swap().new_folder().unwrap();
        std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
        std::fs::write(begun.folder().join("b.txt"), "b new").unwrap();
        let unit = |name: &str| Unit::new(name, true, Some(name));
        ended_before_done(begun, vec![unit("a.txt"), unit("b.txt")]);
    }

    /// A program that had the file open while it was moved away can write to it
    /// where it waits to be deleted, after it was looked at there.
    #[test]
    fn what_is_written_to_what_came_after_it_was_looked_at_is_kept_beside() {
        let place = Place::new();
        let before = place.holds();
        two_files_came(&place);
        let waiting = place.root.join(RESTORE_DIR).join(NEW).join("b.txt");
        // `b.txt` is taken back first: written when the one from before goes
        // back, which is the next move.
        let written = Cell::new(false);
        let on_step = |step| {
            if step == SwapStep::Moving && waiting.exists() && !written.replace(true) {
                std::fs::write(&waiting, "b played").unwrap();
            }
        };
        let (told, kept) = place.swap().recover_naming(|| Ok(()), &on_step).unwrap();
        assert!(written.get());
        assert_eq!(told, Recovered::TakenBack(Purpose::Restore));
        assert_eq!(kept, ["b.txt.edited"]);
        let mut expected = [before, vec![pair("b.txt.edited", "b played")]].concat();
        expected.sort();
        assert_eq!(all_in(&place.root), expected);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    /// The same of a unit that a try before this one has taken back already,
    /// which is passed over now.
    #[test]
    fn what_is_written_to_what_came_between_two_tries_is_kept_beside() {
        let place = Place::new();
        let before = place.holds();
        two_files_came(&place);
        let waiting = place.root.join(RESTORE_DIR).join(NEW).join("b.txt");
        // Ended when `b.txt` is back and `a.txt` is about to be moved.
        let moves = Cell::new(0);
        let ended = catch_unwind(AssertUnwindSafe(|| {
            place.swap().recover(|| Ok(()), &|_| {
                moves.set(moves.get() + 1);
                if moves.get() == 3 {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        assert_eq!(std::fs::read(place.root.join("b.txt")).unwrap(), b"old b");
        std::fs::write(&waiting, "b played").unwrap();

        let (_, kept) = place.swap().recover_naming(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(kept, ["b.txt.edited"]);
        let mut expected = [before, vec![pair("b.txt.edited", "b played")]].concat();
        expected.sort();
        assert_eq!(all_in(&place.root), expected);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    /// Exchanges `units` to the last and ends the program before that is noted.
    fn ended_before_done(begun: Begun, units: Vec<Unit>) {
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(Purpose::Restore, units, Vec::new(), &free, &|step| {
                if step == SwapStep::Tidying {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
    }

    #[test]
    fn what_takes_the_place_of_what_came_is_kept_beside_and_holds_up_nothing() {
        let place = Place::new();
        let swap = place.swap();
        broken_off(&place);
        // Something else gets the name between the last look and the move.
        let moves = Cell::new(0);
        let told = swap.recover(|| Ok(()), &|step| {
            moves.set(moves.get() + usize::from(step == SwapStep::Moving));
            if moves.get() == 1 {
                std::fs::remove_file(place.root.join("a.txt")).unwrap();
                std::fs::write(place.root.join("a.txt"), "theirs").unwrap();
            }
        });
        assert_eq!(told.unwrap(), Recovered::TakenBack(Purpose::Core));
        let kept = [
            pair("a.txt", "old a"),
            pair("a.txt.edited", "theirs"),
            pair("b.txt", "old b"),
        ];
        assert_eq!(place.holds(), kept);
        assert!(!place.is_unfinished() && !place.has_rest());

        // Nor is one deleted that lies where what came was put for it, as if
        // it had been moved there, and is not that.
        let place = Place::new();
        let swap = place.swap();
        broken_off(&place);
        let scratch = place.root.join(RESTORE_DIR);
        std::fs::remove_file(place.root.join("a.txt")).unwrap();
        std::fs::write(scratch.join(NEW).join("a.txt"), "theirs").unwrap();
        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        assert_eq!(place.holds(), kept);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn what_is_back_already_holds_up_nothing_at_the_next_start() {
        let place = Place::new();
        let before = place.holds();
        let swap = place.swap();
        let (begun, units) = unpacked(&swap);
        ended_before_done(begun, units);
        std::fs::write(place.root.join("b.txt"), "b played").unwrap();

        // Taking back ends when what was played on is beside and the one from
        // before is back, at the next thing that is moved.
        let ended = catch_unwind(AssertUnwindSafe(|| {
            swap.recover(|| Ok(()), &|step| {
                let now = std::fs::read_to_string(place.root.join("b.txt"));
                if step == SwapStep::Moving && now.is_ok_and(|now| now == "old b") {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        assert!(place.is_unfinished());

        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Restore));
        let mut expected = [before, vec![pair("b.txt.edited", "b played")]].concat();
        expected.sort();
        assert_eq!(place.holds(), expected);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn what_was_kept_beside_is_named_also_if_all_is_back_only_at_a_later_try() {
        let place = Place::new();
        let before = place.holds();
        let swap = place.swap();
        let (begun, units) = unpacked(&swap);
        ended_before_done(begun, units);
        std::fs::write(place.root.join("b.txt"), "b played").unwrap();
        // Another program has the first one open: this try ends once the
        // second is back, and tells nobody what it kept.
        let mut held = OpenOptions::new();
        let held = held.read(true).share_mode(0);
        let held = held.open(place.root.join("a.txt")).unwrap();
        let failed = swap.recover_naming(|| Ok(()), &|_| {});
        assert!(matches!(&failed, Err(Error::InUse { name }) if name == "a.txt"));
        assert!(place.is_unfinished());
        drop(held);

        let (told, kept) = swap.recover_naming(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Restore));
        assert_eq!(kept, ["b.txt.edited"]);
        let mut expected = [before, vec![pair("b.txt.edited", "b played")]].concat();
        expected.sort();
        assert_eq!(place.holds(), expected);
        // Of one that kept nothing, nothing is named.
        broken_off(&place);
        let (told, kept) = swap.recover_naming(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        assert!(kept.is_empty());
    }

    #[test]
    fn taking_back_that_ends_after_each_move_goes_on_at_the_next_try() {
        let place = Place::new();
        std::fs::write(place.root.join(PROPERTIES_FILE), "a=b").unwrap();
        let before = all_in(&place.root);
        let swap = place.swap();
        let (begun, mut units) = unpacked(&swap);
        std::fs::create_dir(begun.folder().join("world")).unwrap();
        std::fs::write(begun.folder().join("world/level.dat"), "level").unwrap();
        units.push(Unit::new("world", false, Some("world")));
        let files = vec![Rewritten {
            name: PROPERTIES_FILE.to_string(),
            before: Some(b"a=b".to_vec()),
            after: b"c=d".to_vec(),
        }];
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(Purpose::Restore, units, files, &free, &|step| {
                if step == SwapStep::Tidying {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        // Played on since: a file that came, a world that came where none
        // was, and the settings.
        std::fs::write(place.root.join("b.txt"), "b played").unwrap();
        std::fs::write(place.root.join("world/r.mca"), "built").unwrap();
        std::fs::write(place.root.join(PROPERTIES_FILE), "mine").unwrap();

        // Each try ends when it is about to move a second thing.
        let mut tries = 0;
        let told = loop {
            let moves = Cell::new(0);
            let tried = catch_unwind(AssertUnwindSafe(|| {
                swap.recover_naming(|| Ok(()), &|step| {
                    moves.set(moves.get() + usize::from(step == SwapStep::Moving));
                    if moves.get() == 2 {
                        resume_unwind(Box::new(()));
                    }
                })
            }));
            tries += 1;
            assert!(tries < 50, "it does not get on");
            if let Ok(told) = tried {
                break told.unwrap();
            }
            assert!(place.is_unfinished());
        };
        assert!(tries > 5, "{tries}");
        let places = ["server.properties.edited", "world.edited", "b.txt.edited"];
        assert_eq!(
            told,
            (
                Recovered::TakenBack(Purpose::Restore),
                places.map(String::from).to_vec()
            )
        );
        let kept = [
            pair("b.txt.edited", "b played"),
            pair("server.properties.edited", "mine"),
            pair("world.edited", "<folder>"),
            pair("world.edited/level.dat", "level"),
            pair("world.edited/r.mca", "built"),
        ];
        let mut expected = [before, kept.to_vec()].concat();
        expected.sort();
        let mut now = all_in(&place.root);
        now.sort();
        assert_eq!(now, expected);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn a_name_for_what_is_kept_beside_is_one_a_file_can_have() {
        assert_eq!(beside("world", 1), "world.edited");
        assert_eq!(beside("a/b.txt", 3), "a/b.txt.edited-3");
        let units = |name: &str| last(name).encode_utf16().count();
        // Cut at the name itself, not at the folders or at its ending, and
        // never in the middle of a letter that takes two units.
        let long = format!("worlds/{}", "x".repeat(255));
        assert_eq!(
            beside(&long, 1),
            format!("worlds/{}.edited", "x".repeat(248))
        );
        assert_eq!(
            beside(&long, 12),
            format!("worlds/{}.edited-12", "x".repeat(245))
        );
        let wide = "\u{1f600}".repeat(127);
        let cut = beside(&wide, 2);
        assert_eq!(cut, format!("{}.edited-2", "\u{1f600}".repeat(123)));
        assert!(units(&cut) <= MAX_FILE_NAME && is_stored_name(&cut));
    }

    #[test]
    fn what_is_made_in_what_came_while_it_waits_to_be_moved_is_kept_beside() {
        let place = Place::new();
        let before = all_in(&place.root);
        let swap = place.swap();
        let begun = swap.new_folder().unwrap();
        std::fs::create_dir(begun.folder().join("world")).unwrap();
        std::fs::write(begun.folder().join("world/level.dat"), "level").unwrap();
        ended_before_done(begun, vec![Unit::new("world", false, Some("world"))]);

        // Another program writes a region into it after it was looked at
        // for the last time where it is.
        let written = Cell::new(false);
        let told = swap.recover(|| Ok(()), &|step| {
            if step == SwapStep::Moving && !written.replace(true) {
                std::fs::write(place.root.join("world/r.mca"), "built").unwrap();
            }
        });
        assert_eq!(told.unwrap(), Recovered::TakenBack(Purpose::Restore));
        let kept = [
            pair("world.edited", "<folder>"),
            pair("world.edited/level.dat", "level"),
            pair("world.edited/r.mca", "built"),
        ];
        let mut expected = [before, kept.to_vec()].concat();
        expected.sort();
        assert_eq!(all_in(&place.root), expected);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn what_is_kept_beside_under_a_long_name_gets_one_that_fits() {
        let place = Place::new();
        let swap = place.swap();
        // With `.edited` it would be longer than a name can be.
        let long = format!("{}.txt", "\u{ac00}".repeat(245));
        std::fs::write(place.root.join(&long), "old").unwrap();
        let begun = swap.new_folder().unwrap();
        std::fs::write(begun.folder().join(&long), "new").unwrap();
        ended_before_done(begun, vec![Unit::new(long.as_str(), true, Some(&long))]);
        std::fs::write(place.root.join(&long), "played").unwrap();

        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Restore));
        let now = place.holds();
        assert!(now.contains(&pair(&long, "old")), "{now:?}");
        let kept = now.iter().find(|(name, _)| name.ends_with(".edited"));
        let (name, text) = kept.unwrap();
        assert_eq!(text, "played");
        assert_eq!(name.encode_utf16().count(), 255);
        assert!(long.starts_with(name.strip_suffix(".edited").unwrap()));
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn a_folder_on_the_way_that_is_gone_or_no_folder_is_one_again() {
        for theirs in [None, Some("theirs")] {
            let place = Place::new();
            std::fs::create_dir(place.root.join("libs")).unwrap();
            std::fs::write(place.root.join("libs/x.jar"), "old x").unwrap();
            let before = all_in(&place.root);
            let swap = place.swap();
            let begun = swap.new_folder().unwrap();
            std::fs::write(begun.folder().join("x.jar"), "new x").unwrap();
            ended_before_done(begun, vec![Unit::new("libs/x.jar", true, Some("x.jar"))]);
            // The folder that it is in is deleted, and a file has its name.
            std::fs::remove_dir_all(place.root.join("libs")).unwrap();
            if let Some(theirs) = theirs {
                std::fs::write(place.root.join("libs"), theirs).unwrap();
            }

            let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
            assert_eq!(told, Recovered::TakenBack(Purpose::Restore));
            let kept = theirs.map(|theirs| pair("libs.edited", theirs));
            let mut expected: Vec<_> = before.into_iter().chain(kept).collect();
            expected.sort();
            let mut now = all_in(&place.root);
            now.sort();
            assert_eq!(now, expected);
            assert!(!place.is_unfinished() && !place.has_rest());
        }
    }

    /// Exchanges `server.properties.edited`, which goes, and writes the settings
    /// anew, and ends the program before that is noted as done. Then someone
    /// writes `edit` to the settings.
    fn settings_edited_after(place: &Place, edit: &str) {
        std::fs::write(place.root.join(PROPERTIES_FILE), "a=b").unwrap();
        let kept = format!("{PROPERTIES_FILE}.edited");
        std::fs::write(place.root.join(&kept), "earlier").unwrap();
        let begun = place.swap().new_folder().unwrap();
        let units = vec![Unit::new(kept, true, None)];
        let files = vec![Rewritten {
            name: PROPERTIES_FILE.to_string(),
            before: Some(b"a=b".to_vec()),
            after: b"c=d".to_vec(),
        }];
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(Purpose::Core, units, files, &free, &|step| {
                if step == SwapStep::Tidying {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        std::fs::write(place.root.join(PROPERTIES_FILE), edit).unwrap();
    }

    #[test]
    fn settings_are_not_kept_beside_under_a_name_that_something_goes_back_to() {
        let place = Place::new();
        settings_edited_after(&place, "mine");
        let told = place.swap().recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        let expected = [
            pair("a.txt", "old a"),
            pair("b.txt", "old b"),
            pair(PROPERTIES_FILE, "a=b"),
            pair("server.properties.edited", "earlier"),
            pair("server.properties.edited-2", "mine"),
        ];
        assert_eq!(place.holds(), expected);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn settings_that_are_no_file_any_more_are_kept_beside_as_they_are() {
        let place = Place::new();
        settings_edited_after(&place, "mine");
        // A folder has their name by now.
        let settings = place.root.join(PROPERTIES_FILE);
        std::fs::remove_file(&settings).unwrap();
        std::fs::create_dir(&settings).unwrap();
        std::fs::write(settings.join("x"), "theirs").unwrap();

        let told = place.swap().recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        let expected = [
            pair("a.txt", "old a"),
            pair("b.txt", "old b"),
            pair(PROPERTIES_FILE, "a=b"),
            pair("server.properties.edited", "earlier"),
            pair("server.properties.edited-2", "<folder>"),
            pair("server.properties.edited-2/x", "theirs"),
        ];
        assert_eq!(all_in(&place.root), expected);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn what_is_written_while_the_settings_cannot_be_replaced_is_kept_too() {
        let place = Place::new();
        settings_edited_after(&place, "mine");
        // An editor has them open, so that they cannot be replaced, and writes
        // once more before it lets go.
        let mut editor = OpenOptions::new();
        let editor = editor.write(true).share_mode(3);
        let mut editor = editor.open(place.root.join(PROPERTIES_FILE)).unwrap();
        let writing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            editor.write_all(b"mine too").unwrap();
        });
        let told = place.swap().recover(|| Ok(()), &|_| {}).unwrap();
        writing.join().unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        let expected = [
            pair(PROPERTIES_FILE, "a=b"),
            pair("server.properties.edited", "earlier"),
            pair("server.properties.edited-2", "mine"),
            pair("server.properties.edited-3", "mine too"),
        ];
        assert_eq!(place.holds()[2..], expected);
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
                held: None,
            }],
            files: vec![Rewritten {
                name: PROPERTIES_FILE.to_string(),
                before: Some(vec![255; before]),
                after: Vec::new(),
            }],
            kept: Vec::new(),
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
    fn a_record_of_an_earlier_build_does_not_grow_when_it_is_written_again() {
        // As it was written before it was noted what came, what that held and
        // what the exchange was for.
        let mark = Uuid::new_v4();
        let old = format!(
            r#"{{"schema":1,"id":"{mark}","done":false,"units":[{{"at":"world","was_there":true,"comes":"world"}},{{"at":"b.txt","was_there":true,"comes":null}}],"files":[]}}"#
        );
        let mut record = Record::of(old.as_bytes()).unwrap();
        record.done = true;
        let again = record.to_bytes(Path::new("a.json")).unwrap();
        let done = old.replace(r#""done":false"#, r#""done":true"#);
        assert_eq!(String::from_utf8(again).unwrap(), done);

        // What a record does have is written.
        let place = Place::new();
        record.purpose = Purpose::Core;
        record.units[0].came = Some(thing_at(&place.root).unwrap());
        record.units[0].held = Some(holds(&place.root).unwrap());
        let again = record.to_bytes(Path::new("a.json")).unwrap();
        let read = Record::of(&again).unwrap();
        assert_eq!(read.purpose, Purpose::Core);
        assert_eq!(read.units, record.units);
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
            kept: Vec::new(),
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
