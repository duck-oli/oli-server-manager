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

use std::collections::HashSet;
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
/// What a record says that moves something within the server folder. An app
/// from before there were such moves does not read it, and so leaves the
/// folder alone: it would take back all but them.
const SCHEMA_MOVES: u32 = 2;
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
/// How the name of a file among the records ends that says that what is put
/// together in the folder of a server is for another core, from before
/// `.mcsm-restore` is made until a record says it or all of it is gone.
/// Without it, what is found there was for a backup.
const FOR_CORE: &str = ".core";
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

/// What was done for a server whose folder may not have been whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Recovered {
    /// Nothing was left, or the folder was whole and its record said so.
    Nothing,
    /// Only what was put together for an exchange that never began was
    /// removed. Nothing of the server had been moved.
    Tidied(Purpose),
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
    purpose: Purpose,
    new: PathBuf,
    /// What was written into `.mcsm-restore` to say which exchange it is of.
    /// Only a folder that still says so is this one's.
    mark: String,
    /// Asked once all is in its place, see [`Begun::checking`].
    check: Option<Box<dyn Fn() -> Result<()> + 'a>>,
}

impl<'a> Swap<'a> {
    /// Makes `.mcsm-restore`, which says from then on that it is the app's, and
    /// in it the folder for what is to come, which says what that is for.
    ///
    /// While an exchange of this server is not finished it touches nothing and
    /// is [`Error::RestoreUnfinished`]: a record is open or cannot be read, or
    /// something is put aside of which no record says that it is done. Only
    /// [`Swap::recover`] leads out of that. If something else of that name is
    /// there, also what an earlier one left that is only in the way, it is
    /// [`Error::Exists`] and that stays, for `recover` to remove if it is the
    /// app's.
    pub(crate) fn new_folder(&self, purpose: Purpose) -> Result<Begun<'a>> {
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
        // Before the folder is there: whoever finds it knows what it was for.
        intend(self.state, id, purpose)?;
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
            purpose,
            new,
            mark,
            check: None,
        })
    }

    /// Makes the folder whole again, by the record and by what `.mcsm-restore`
    /// says of itself, and tells what that took.
    ///
    /// `may_move` is asked before anything is moved back, and what it gives is
    /// kept until all is: by it the caller keeps the server from being started
    /// or removed meanwhile, or refuses one that runs.
    pub(crate) fn recover<G>(
        &self,
        may_move: impl FnOnce() -> Result<G>,
        on_step: &dyn Fn(SwapStep),
    ) -> Result<Recovered> {
        let (id, root, limit) = (self.id, self.root, self.held_limit);
        let Some(file) = record_file(self.state, id) else {
            return Ok(Recovered::Nothing);
        };
        let unfinished = || Error::RestoreUnfinished(id.to_string());
        match standing(&file, id, root) {
            Standing::Clear => Ok(Recovered::Nothing),
            // Nothing is moved or removed.
            Standing::Unknown => Err(unfinished()),
            // Told this once. Keeping the server from starting would gain nothing.
            Standing::Lost => {
                // Before the record goes that says so: whoever asked for
                // another core knows that its folder may be between the two.
                conclude_lost(self.state, id, &file)?;
                std::fs::remove_file(&file).map_err(|error| failed(&file, error))?;
                Err(unfinished())
            }
            Standing::Whole(None) => {
                let purpose = intended(self.state, id);
                let cleared = clear(root, None, limit)?;
                forget_intent(self.state, id);
                Ok(match cleared {
                    true => Recovered::Tidied(purpose),
                    false => Recovered::Nothing,
                })
            }
            Standing::Whole(Some(record)) => {
                finish(root, &file, record, limit)?;
                Ok(Recovered::Nothing)
            }
            Standing::Open(record) => {
                // Neither started nor removed while its folder is put together.
                let _kept = may_move()?;
                let purpose = record.purpose;
                // Nobody knows how far it got: all of it.
                take_back(root, &record, record.units.len(), id, limit, on_step)?;
                conclude(self.state, id, &record, Outcome::TakenBack)?;
                finish(root, &file, record, limit)?;
                Ok(Recovered::TakenBack(purpose))
            }
        }
    }
}

impl<'a> Begun<'a> {
    /// Which exchange this is, as its record and `.mcsm-restore` say, and as
    /// [`concluded`] tells of it afterwards.
    pub(crate) fn mark(&self) -> &str {
        &self.mark
    }

    /// Has `check` asked once all is in its place and before anything says
    /// that it is: if it fails, all is taken back as after any other failure.
    pub(crate) fn checking(mut self, check: impl Fn() -> Result<()> + 'a) -> Begun<'a> {
        self.check = Some(Box::new(check));
        self
    }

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
    /// in another, whatever the case of the letters, and so what comes for
    /// them, from beside or from the folder itself; something that comes
    /// under another name than that of its place; a file that is a unit or in
    /// one; a `was_there` or a `before` that is not what the disk has; and a
    /// unit in a folder that the server does not have. For what comes into
    /// such a folder the unit is the first folder that is missing, with all
    /// that comes in it: so `spot` cuts a place, and so putting a backup back
    /// names its units. Only for what is moved within the server folder such
    /// folders are made here, written down, and taken away again when it goes
    /// back.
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
            let moves = units.iter().any(|unit| unit.from_root.is_some());
            let mut record = Record {
                schema: if moves { SCHEMA_MOVES } else { SCHEMA },
                id: mark,
                purpose: self.purpose,
                done: false,
                made: missing_for(root, &units)?,
                units,
                files,
            };
            record.refuse_untakable(root)?;
            // Which thing each of them is that comes, now that nothing is written
            // to it any more.
            for unit in &mut record.units {
                let comes = unit.comes.as_ref().map(|comes| path_of(&self.new, comes));
                let moved = unit.from_root.as_ref().map(|from| path_of(root, from));
                unit.came = comes.or(moved).map(|comes| thing_at(&comes)).transpose()?;
            }
            // Also as it is once all is moved: it is read again then as well.
            record.done = true;
            record.to_bytes(&file)?;
            record.done = false;
            Ok((file, record))
        };
        let (file, record) = match recorded(self.mark.clone()) {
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
        let mut begun = 0;
        let exchanged = exchange(root, &record, limit, may_go, on_step, &mut begun)
            .and_then(|()| self.check.as_ref().map_or(Ok(()), |check| check()));
        let Err(error) = exchanged else {
            on_step(SwapStep::Tidying);
            let came = conclude(state, id, &record, Outcome::Came);
            return came.and_then(|()| finish(root, &file, record, limit)).map_err(|error| {
                tracing::warn!(server = %id, kind = error.kind(), "cannot note that all is in its place");
                unfinished()
            });
        };
        // Only what was begun: what vanished before its turn holds up nothing.
        let back = take_back(root, &record, begun, id, limit, on_step).and_then(|()| {
            on_step(SwapStep::Tidying);
            conclude(state, id, &record, Outcome::TakenBack)?;
            finish(root, &file, record, limit)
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
        forget_intent(state, id);
    }
}

/// Where it is noted that what is put together for the server `id` is for
/// another core, if that can be the name of a file.
fn intent_file(state: &Path, id: &str) -> Option<PathBuf> {
    is_file_name(id).then(|| state.join(RECORDS).join(format!("{id}{FOR_CORE}")))
}

/// Notes what the folder that is about to be made in the server `id` is for.
/// For a backup nothing says so: so it was before there was anything else.
fn intend(state: &Path, id: &str, purpose: Purpose) -> Result<()> {
    let Some(file) = intent_file(state, id) else {
        return Ok(());
    };
    match purpose {
        Purpose::Restore => remove_file(&file),
        Purpose::Core => {
            let folder = state.join(RECORDS);
            std::fs::create_dir_all(&folder).map_err(|error| failed(&folder, error))?;
            std::fs::write(&file, b"").map_err(|error| failed(&file, error))
        }
    }
}

/// What the folder that was put together in the server `id` was for, of
/// which no record tells.
fn intended(state: &Path, id: &str) -> Purpose {
    let noted = intent_file(state, id).is_some_and(|file| is_there(&file).unwrap_or(false));
    match noted {
        true => Purpose::Core,
        false => Purpose::Restore,
    }
}

/// What is being exchanged in the folder of the server `id`, or was put
/// together for it, as far as anything says.
pub(crate) fn purpose_of(state: &Path, id: &str) -> Purpose {
    let record = record_file(state, id).and_then(|file| read_record(&file, id).ok()?);
    match record {
        Some(record) => record.purpose,
        None => intended(state, id),
    }
}

/// Removes that note, once nothing is left that it could tell of. If it stays
/// it tells nothing wrong: the next exchange notes what it is for. One that
/// says what came of an exchange stays for whoever asked for that one.
fn forget_intent(state: &Path, id: &str) {
    if let Some(file) = intent_file(state, id)
        && std::fs::metadata(&file).is_ok_and(|note| note.len() == 0)
    {
        let _ = std::fs::remove_file(file);
    }
}

/// What came of an exchange for another core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// All of it is in its place.
    Came,
    /// The folder is as it was before.
    TakenBack,
    /// Nobody knows: what was put aside is gone, and the record was given
    /// up. The folder may hold some of both.
    Lost,
}

const CAME: &str = "came";
const BACK: &str = "back";
const LOST: &str = "lost";
/// In the place of the mark of an exchange whose record cannot be read.
const UNKNOWN: &str = "?";

/// Writes down what came of the exchange of `record`, before the record says
/// that the folder is whole: from then on nothing else tells which of the two
/// it is. Only of one for another core, in the note that said so: whoever
/// asked for it brings its own notes up to that, also at a later start of the
/// app, and takes it away then. Of a backup that is put back nothing is
/// written.
fn conclude(state: &Path, id: &str, record: &Record, outcome: Outcome) -> Result<()> {
    let Some(file) = intent_file(state, id).filter(|_| record.purpose == Purpose::Core) else {
        return Ok(());
    };
    let word = match outcome {
        Outcome::Came => CAME,
        Outcome::TakenBack => BACK,
        Outcome::Lost => LOST,
    };
    say(state, &file, &format!("{} {word}", record.id))?;
    reached(Moment::Concluded);
    Ok(())
}

/// Writes down that the exchange of the record at `record` is given up as
/// lost, if it was for another core as far as anything says. With its mark,
/// or [`UNKNOWN`] if the record cannot be read.
fn conclude_lost(state: &Path, id: &str, record: &Path) -> Result<()> {
    let record = read_record(record, id).ok().flatten();
    let purpose = record.as_ref().map(|record| record.purpose);
    let Some(file) = intent_file(state, id) else {
        return Ok(());
    };
    if purpose.unwrap_or_else(|| intended(state, id)) != Purpose::Core {
        return Ok(());
    }
    let mark = record.map_or(UNKNOWN.to_string(), |record| record.id);
    say(state, &file, &format!("{mark} {LOST}"))
}

/// Puts `said` into the note at `file`, on the disk when this returns.
fn say(state: &Path, file: &Path, said: &str) -> Result<()> {
    let folder = state.join(RECORDS);
    std::fs::create_dir_all(&folder).map_err(|error| failed(&folder, error))?;
    let io = |source| Error::Io {
        path: file.to_path_buf(),
        source,
    };
    let staged = stage(file, said.as_bytes())?;
    let written = staged.as_file().try_clone().map_err(io)?;
    persist(staged, file).map_err(io)?;
    written.sync_all().map_err(io)
}

/// What came of the last exchange for another core in the folder of the
/// server `id`, with the mark of that exchange, see [`Begun::mark`]. `None`
/// if none got that far, or what it left was taken away. While a record of
/// the server is open this does not hold yet.
///
/// A note that cannot be read, or says what nothing writes, is an error: it
/// may say what nobody may guess. The second, which no later try mends, is
/// one of "invalid data". The mark of an exchange that was given up with a
/// record nobody could read is [`is_unknown`].
pub(crate) fn concluded(state: &Path, id: &str) -> Result<Option<(String, Outcome)>> {
    let Some(file) = intent_file(state, id) else {
        return Ok(None);
    };
    let said = match read_up_to(&file, 2 * MAX_MARK) {
        Ok(said) => said,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(&file, error)),
    };
    // What only says what the folder is for.
    if said.is_empty() {
        return Ok(None);
    }
    let unsound = || failed(&file, ErrorKind::InvalidData.into());
    let said = String::from_utf8(said).map_err(|_| unsound())?;
    let (mark, word) = said.split_once(' ').ok_or_else(unsound)?;
    let outcome = match word {
        CAME => Outcome::Came,
        BACK => Outcome::TakenBack,
        LOST => Outcome::Lost,
        _ => return Err(unsound()),
    };
    Ok(Some((mark.to_string(), outcome)))
}

/// Whether this is in the place of the mark of an exchange that nobody could
/// read the record of: it may be any.
pub(crate) fn is_unknown(mark: &str) -> bool {
    mark == UNKNOWN
}

/// Takes away what [`concluded`] tells, once it is of no use any more.
pub(crate) fn forget_outcome(state: &Path, id: &str) {
    if let Some(file) = intent_file(state, id) {
        let _ = std::fs::remove_file(file);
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

/// Places of one folder, none of which is another or in another, whatever the
/// case of the letters: Windows takes both spellings for one.
#[derive(Default)]
struct Apart {
    taken: HashSet<String>,
    /// The folders that those are in.
    above: HashSet<String>,
}

impl Apart {
    /// Takes `at` in, unless it meets one that is: then it tells `false`. Each
    /// is asked once, however many there are.
    fn add(&mut self, at: &str) -> bool {
        let at = at.to_lowercase();
        if self.taken.contains(&at) || self.above.contains(&at) {
            return false;
        }
        let mut rest = at.as_str();
        while let Some((folder, _)) = rest.rsplit_once('/') {
            if self.taken.contains(folder) {
                return false;
            }
            if !self.above.contains(folder) {
                self.above.insert(folder.to_string());
            }
            rest = folder;
        }
        self.taken.insert(at);
        true
    }
}

/// The folders that `units` move something into from elsewhere in the server
/// folder `root` and that are not there, one before those in it.
fn missing_for(root: &Path, units: &[Unit]) -> Result<Vec<String>> {
    let mut missing: Vec<String> = Vec::new();
    let mut known = HashSet::new();
    for unit in units.iter().filter(|unit| unit.from_root.is_some()) {
        let Some((folder, _)) = unit.at.rsplit_once('/') else {
            continue;
        };
        let found = spot(root, folder)?;
        if found.is_there {
            continue;
        }
        // As far as it is there it is spelled as on the disk, and from the
        // first name that is missing as it was asked for.
        let there = found.at.split('/').count();
        let mut at = found.at;
        for (index, name) in folder.split('/').enumerate().skip(there - 1) {
            if index >= there {
                at = format!("{at}/{name}");
            }
            if known.insert(at.to_lowercase()) {
                missing.push(at.clone());
            }
        }
    }
    Ok(missing)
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
    /// The folders that were missing for what is moved within the server
    /// folder, and were made for it, one before those in it. They go again,
    /// if nothing else is in them, when that is taken back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    made: Vec<String>,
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
    /// the last of these names, which is that of the place but for the case of
    /// its letters.
    pub(crate) comes: Option<String>,
    /// Where what takes its place is in the server folder itself, from where
    /// it is moved there and to where it goes back: a part of a world that
    /// another kind of server looks for elsewhere. Nothing was at the place
    /// then, and nothing comes from `new`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) from_root: Option<String>,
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
            from_root: None,
            // Noted when it is written down, see `Begun::run`.
            came: None,
        }
    }

    /// What is at `from` in the server folder goes to `at` in it, where
    /// nothing is.
    pub(crate) fn moved(from: &str, at: &str) -> Unit {
        Unit {
            from_root: Some(from.to_string()),
            ..Unit::new(at, false, None)
        }
    }

    /// Where that is which takes the place, beside or in the server folder.
    fn source(&self) -> Option<&String> {
        self.comes.as_ref().or(self.from_root.as_ref())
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
    /// Fails if its units and files contradict each other or what is in the
    /// folder `root` of the server: what is exchanged by such a record could
    /// not be taken back by it.
    fn refuse_untakable(&self, root: &Path) -> Result<()> {
        // Nothing is looked for at a place that cannot be one.
        if let Some(name) = self.unsound() {
            return Err(Error::BadName(name.to_string()));
        }
        let bad = |name: &str| Err(Error::BadName(name.to_string()));
        // Those of the server folder, and those of what is put beside it.
        let (mut places, mut coming) = (Apart::default(), Apart::default());
        for unit in &self.units {
            // What is in another goes aside with it, and is not found again.
            if !places.add(&unit.at) {
                return bad(&unit.at);
            }
            if let Some(from) = &unit.from_root {
                // It is moved to where nothing is, and back from there.
                if unit.was_there || unit.comes.is_some() {
                    return bad(&unit.at);
                }
                if !places.add(from) {
                    return bad(from);
                }
                if !spot(root, from)?.is_there {
                    return Err(Error::ChangedOnDisk(path_of(root, from)));
                }
            }
            // One thing cannot come to two places, nor with another in it.
            if let Some(comes) = &unit.comes
                && !coming.add(comes)
            {
                return bad(comes);
            }
            // It lands under its own name: under another it would be beside
            // the place, where nothing looks for it.
            if let Some(source) = unit.source()
                && last(source).to_lowercase() != last(&unit.at).to_lowercase()
            {
                return bad(source);
            }
            // The folders on the way to it are held while it is moved.
            if let Some((folder, _)) = unit.at.rsplit_once('/')
                && !spot(root, folder)?.is_there
                && !(unit.from_root.is_some() && self.makes(folder))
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
            if !places.add(&file.name) {
                return bad(&file.name);
            }
            // What is taken back to is what was there.
            let path = root.join(&file.name);
            if read_whole(&path, MAX_SETTINGS)? != file.before {
                return Err(Error::ChangedOnDisk(path));
            }
        }
        Ok(())
    }

    /// Whether the folder at `at` is one that is made for this.
    fn makes(&self, at: &str) -> bool {
        let at = at.to_lowercase();
        self.made.iter().any(|made| made.to_lowercase() == at)
    }

    /// What in it cannot be: a place that is not in the server folder or is the
    /// app's own there, a file that is never written anew, or that it is not of
    /// this version of the app.
    fn unsound(&self) -> Option<&str> {
        let is_place = |path: &str| path.split('/').all(is_file_name);
        let is_ours = |path: &String| is_place(path) && !is_own(path);
        if ![SCHEMA, SCHEMA_MOVES].contains(&self.schema) || Uuid::parse_str(&self.id).is_err() {
            return Some(&self.id);
        }
        for unit in &self.units {
            if !is_ours(&unit.at) {
                return Some(&unit.at);
            }
            if let Some(comes) = unit.comes.as_ref().filter(|comes| !is_place(comes)) {
                return Some(comes);
            }
            if let Some(from) = unit.from_root.as_ref().filter(|from| !is_ours(from)) {
                return Some(from);
            }
        }
        if let Some(made) = self.made.iter().find(|made| !is_ours(made)) {
            return Some(made);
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
    let Some(source) = unit.source() else {
        return Ok(false);
    };
    let came = path_of(root, &unit.at).with_file_name(last(source));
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

/// Moves what is there aside and what is to come into its place, name by name,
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
    for folder in &record.made {
        let _way = way(root, folder)?;
        make_folder(&path_of(root, folder))?;
        reached(Moment::Moved);
    }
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
        if let Some(from) = &unit.from_root {
            let _way = (way(root, &unit.at)?, way(root, from)?);
            on_step(SwapStep::Moving);
            reached(Moment::Moving);
            let to = place.with_file_name(last(from));
            let came = moved(&path_of(root, from), &to, limit);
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
/// still where it was put for it. If it is neither, which no step of this leaves,
/// nobody knows what the folder holds: nothing is moved then, and it is
/// [`Error::RestoreUnfinished`]. So is nothing through a link on the way. And so
/// it is if something else is where what came was moved to: that is someone's
/// own, and is neither moved out of the way nor deleted.
///
/// What was moved within the server folder is where it was or where it went,
/// and goes back to where it was. The folders that were made for it go again,
/// unless something else is in them by now.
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
        if let Some(from) = &unit.from_root {
            // It is at one of the two. At both, what is in the place is
            // someone's own and stays, unless it is what came: then something
            // else is where that has to go back to.
            let is_back = spot(root, from)?.is_there;
            let moved = in_place && is_what_came(root, unit)?;
            if is_back == moved {
                return Err(unfinished());
            }
            continue;
        }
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
        if let Some(from) = &unit.from_root {
            let came = place.with_file_name(last(from));
            let back = path_of(root, from);
            if is_there(&came)? && !is_there(&back)? {
                let _way = (way(root, &unit.at)?, way(root, from)?);
                if !is_what_came(root, unit)? {
                    return Err(unfinished());
                }
                on_step(SwapStep::Moving);
                moved(&came, &back, limit)?;
                reached(Moment::MovedBack);
            }
            continue;
        }
        let aside = path_of(&old, &unit.at);
        let is_aside = is_there(&aside)?;
        // What is there while the old one is aside, or where none was, is what
        // came, and goes back to where it was put for it.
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
    // Only one that is empty: what someone put there since is not the app's.
    for folder in record.made.iter().rev() {
        let path = path_of(root, folder);
        match std::fs::remove_dir(&path) {
            Ok(()) => reached(Moment::MovedBack),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) if error.kind() == ErrorKind::DirectoryNotEmpty => {}
            Err(error) => return Err(failed(&path, error)),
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
        tracing::warn!(kind = error.kind(), "cannot remove what an exchange left");
        return Ok(());
    }
    reached(Moment::Cleared);
    if let Err(error) = std::fs::remove_file(file) {
        tracing::warn!(kind = %error.kind(), "cannot remove the record of an exchange");
    }
    // What it was for is said by nothing any more, and need not be.
    let id = name_of(file);
    if let (Some(state), Some(id)) = (
        file.parent().and_then(Path::parent),
        id.strip_suffix(".json"),
    ) {
        forget_intent(state, id);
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
        let begun = swap.new_folder(Purpose::Core).unwrap();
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
            begun.run(units, Vec::new(), &free, &|step| {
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
        assert_eq!(names_of(&place.root), ["a.txt", "b.txt", "world"]);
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
        let failed = begun.run(units, Vec::new(), &free, &|step| {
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

        let refused = swap.new_folder(Purpose::Core).map(drop);
        assert!(matches!(refused, Err(Error::RestoreUnfinished(id)) if id == "a"));
        assert_eq!((all_in(&scratch), std::fs::read(&record).unwrap()), left);

        // Nor where something is put aside and no record says of what.
        std::fs::remove_file(&record).unwrap();
        let refused = swap.new_folder(Purpose::Core).map(drop);
        assert!(matches!(refused, Err(Error::RestoreUnfinished(_))));
        assert_eq!(all_in(&scratch), left.0);
        // Nor where the record is all that is left of one.
        std::fs::write(&record, &left.1).unwrap();
        let away = place.root.join("away");
        std::fs::rename(&scratch, &away).unwrap();
        let refused = swap.new_folder(Purpose::Core).map(drop);
        assert!(matches!(refused, Err(Error::RestoreUnfinished(_))));
        assert!(!scratch.exists() && record.exists());
        std::fs::rename(&away, &scratch).unwrap();

        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        swap.new_folder(Purpose::Core).unwrap().discard();
        assert!(!place.has_rest());
    }

    #[test]
    fn a_record_that_says_done_holds_up_nothing() {
        let place = Place::new();
        let swap = place.swap();
        // One went to its end, and its record could not be removed.
        let (begun, units) = unpacked(&swap);
        begun.run(units, Vec::new(), &free, &|_| {}).unwrap();
        let record = Record {
            schema: SCHEMA,
            id: Uuid::new_v4().to_string(),
            purpose: Purpose::Core,
            done: true,
            made: Vec::new(),
            units: Vec::new(),
            files: Vec::new(),
        };
        let file = place.state.join(RECORDS).join("a.json");
        write_record(&file, &record).unwrap();

        let begun = swap.new_folder(Purpose::Core).unwrap();
        std::fs::write(begun.folder().join("a.txt"), "third a").unwrap();
        let units = vec![Unit::new("a.txt", true, Some("a.txt"))];
        begun.run(units, Vec::new(), &free, &|_| {}).unwrap();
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
        let second = swap.new_folder(Purpose::Core).map(drop);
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
        let again = swap.new_folder(Purpose::Core).map(drop);
        assert!(matches!(again, Err(Error::Exists { .. })));

        // Nothing was taken back, so nothing says what for.
        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::Tidied(Purpose::Core));
        assert!(!place.has_rest());
        swap.new_folder(Purpose::Core).unwrap().discard();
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
            let refused = begun.run(units, Vec::new(), &free, &|_| {});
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
        let begun = swap.new_folder(Purpose::Core).unwrap();
        // Something comes for each of them, under its name and apart from
        // the others.
        let unit = |(index, (at, was_there)): (usize, &(&str, bool))| {
            let comes = format!("{index}/{}", last(at));
            std::fs::create_dir(begun.folder().join(index.to_string())).unwrap();
            std::fs::write(path_of(begun.folder(), &comes), "new").unwrap();
            Unit::new(*at, *was_there, Some(&comes))
        };
        let units = units.iter().enumerate().map(unit).collect();
        let file = |(name, before): &(&str, Option<&str>)| Rewritten {
            name: name.to_string(),
            before: before.map(|before| before.as_bytes().to_vec()),
            after: b"c=d".to_vec(),
        };
        let files = files.iter().map(file).collect();
        let refused = begun.run(units, files, &free, &|_| {});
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
            made: Vec::new(),
            units: Vec::new(),
            files: Vec::new(),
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
    fn a_record_that_would_not_be_read_again_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.json");
        let record = |at: &str, before: usize| Record {
            schema: SCHEMA,
            id: Uuid::new_v4().to_string(),
            purpose: Purpose::Restore,
            done: false,
            made: Vec::new(),
            units: vec![Unit::new(at, true, None)],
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
            made: Vec::new(),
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

    /// The folder of a server with a world as Paper keeps it, and nothing of
    /// `world/data`.
    fn with_world() -> Place {
        let place = Place::new();
        for (at, text) in [
            ("world/level.dat", "level"),
            ("world/dimensions/overworld/data/rules.dat", "rules"),
            ("world/dimensions/overworld/data/weather.dat", "weather"),
            ("world_nether/DIM-1/region/r.mca", "nether"),
        ] {
            let path = path_of(&place.root, at);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        place
    }

    /// The Nether goes into the world, and two files into a folder of it that
    /// is not there, beside a file that comes for one that is.
    fn moves<'a>(swap: &Swap<'a>) -> (Begun<'a>, Vec<Unit>) {
        let begun = swap.new_folder(Purpose::Core).unwrap();
        std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
        let units = vec![
            Unit::new("a.txt", true, Some("a.txt")),
            Unit::moved("world_nether/DIM-1", "world/DIM-1"),
            Unit::moved(
                "world/dimensions/overworld/data/rules.dat",
                "world/data/minecraft/rules.dat",
            ),
            Unit::moved(
                "world/dimensions/overworld/data/weather.dat",
                "world/data/minecraft/weather.dat",
            ),
        ];
        (begun, units)
    }

    fn server_of(place: &Place) -> Vec<(String, String)> {
        let mut all = all_in(&place.root);
        all.retain(|(at, _)| !at.starts_with(RESTORE_DIR));
        all
    }

    #[test]
    fn what_is_moved_within_the_folder_lands_in_folders_that_are_made_for_it() {
        let place = with_world();
        let swap = place.swap();
        let (begun, units) = moves(&swap);
        begun.run(units, Vec::new(), &free, &|_| {}).unwrap();
        let now = server_of(&place);
        for there in [
            pair("a.txt", "a new"),
            pair("world/DIM-1/region/r.mca", "nether"),
            pair("world/data/minecraft/rules.dat", "rules"),
            pair("world/data/minecraft/weather.dat", "weather"),
            // What is empty now stays.
            pair("world_nether", "<folder>"),
            pair("world/dimensions/overworld/data", "<folder>"),
        ] {
            assert!(now.contains(&there), "{there:?} in {now:?}");
        }
        assert!(!now.iter().any(|(at, _)| at.starts_with("world_nether/")));
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn whenever_it_ends_what_was_moved_within_the_folder_is_back_where_it_was() {
        // At every step of the exchange, and of taking it back.
        for (ends_at, back_ends_at) in (1..=12).flat_map(|at| [(at, 0), (at, 1), (at, 2)]) {
            let place = with_world();
            let before = server_of(&place);
            let swap = place.swap();
            let (begun, units) = moves(&swap);
            let ending = |ends_at: usize| {
                let steps = Cell::new(0);
                move |_: SwapStep| {
                    steps.set(steps.get() + 1);
                    if steps.get() == ends_at {
                        resume_unwind(Box::new(()));
                    }
                }
            };
            let on_step = ending(ends_at);
            let ended = catch_unwind(AssertUnwindSafe(|| {
                begun.run(units, Vec::new(), &free, &on_step)
            }));
            if matches!(ended, Ok(Ok(()))) {
                // It got to its end before that step.
                continue;
            }
            let name = format!("ended at {ends_at}, then at {back_ends_at}");
            assert!(ended.is_err(), "{name}");
            if back_ends_at > 0 {
                let on_step = ending(back_ends_at);
                let _ = catch_unwind(AssertUnwindSafe(|| swap.recover(|| Ok(()), &on_step)));
            }
            // Nothing more to take back if the first try got to its end.
            swap.recover(|| Ok(()), &|_| {}).unwrap();
            assert_eq!(server_of(&place), before, "{name}");
            assert!(!place.is_unfinished() && !place.has_rest(), "{name}");
        }
    }

    #[test]
    fn a_move_that_fails_takes_the_others_and_the_folders_back() {
        let place = with_world();
        let before = server_of(&place);
        let swap = place.swap();
        let (begun, units) = moves(&swap);
        // Another program has the last one open.
        let mut held = OpenOptions::new();
        let held = held.read(true).share_mode(0);
        let weather = "world/dimensions/overworld/data/weather.dat";
        let held = held.open(path_of(&place.root, weather)).unwrap();

        let failed = begun.run(units, Vec::new(), &free, &|_| {});
        assert!(matches!(&failed, Err(Error::InUse { name }) if name == "weather.dat"));
        drop(held);
        assert_eq!(server_of(&place), before);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn a_folder_that_was_made_stays_with_what_someone_put_there() {
        let place = with_world();
        let swap = place.swap();
        let (begun, units) = moves(&swap);
        let steps = Cell::new(0);
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(units, Vec::new(), &free, &|step| {
                steps.set(steps.get() + usize::from(step == SwapStep::Tidying));
                if steps.get() == 1 {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        std::fs::write(place.root.join("world/data/minecraft/mine.txt"), "mine").unwrap();

        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        let now = server_of(&place);
        assert!(now.contains(&pair("world/data/minecraft/mine.txt", "mine")));
        assert!(now.contains(&pair("world/dimensions/overworld/data/rules.dat", "rules")));
        assert!(!now.contains(&pair("world/data/minecraft/rules.dat", "rules")));
        assert!(now.contains(&pair("world_nether/DIM-1/region/r.mca", "nether")));
    }

    #[test]
    fn what_is_in_the_place_of_something_that_was_moved_is_not_moved_for_it() {
        let place = with_world();
        let swap = place.swap();
        let (begun, units) = moves(&swap);
        let steps = Cell::new(0);
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(units, Vec::new(), &free, &|step| {
                steps.set(steps.get() + usize::from(step == SwapStep::Tidying));
                if steps.get() == 1 {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        // Someone made a Nether where the one that was moved has to go back to.
        std::fs::create_dir(place.root.join("world_nether/DIM-1")).unwrap();
        let left = server_of(&place);

        let refused = swap.recover(|| Ok(()), &|_| {});
        assert!(matches!(refused, Err(Error::RestoreUnfinished(_))));
        assert_eq!(server_of(&place), left);
        assert!(place.is_unfinished());
    }

    #[test]
    fn moves_that_could_not_be_taken_back_are_not_written_down() {
        let refused = |units: Vec<Unit>| {
            let place = with_world();
            let before = server_of(&place);
            let swap = place.swap();
            let begun = swap.new_folder(Purpose::Core).unwrap();
            std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
            std::fs::write(begun.folder().join("other.txt"), "other").unwrap();
            let refused = begun.run(units, Vec::new(), &free, &|_| {});
            assert_eq!(server_of(&place), before);
            assert!(!place.is_unfinished() && !place.has_rest());
            refused.unwrap_err()
        };
        let is_name = |error: Error, name: &str| matches!(error, Error::BadName(at) if at == name);
        let nether = || Unit::moved("world_nether/DIM-1", "world/DIM-1");
        // Under another name it would land beside its place.
        assert!(is_name(
            refused(vec![Unit::new("a.txt", true, Some("other.txt"))]),
            "other.txt"
        ));
        assert!(is_name(
            refused(vec![Unit::moved("world_nether/DIM-1", "world/DIM1")]),
            "world_nether/DIM-1"
        ));
        // One thing for two places, from beside or from the folder itself.
        let twice = vec![
            Unit::new("a.txt", true, Some("a.txt")),
            Unit::new("world/a.txt", false, Some("A.TXT")),
        ];
        assert!(is_name(refused(twice), "A.TXT"));
        let twice = vec![
            nether(),
            Unit::moved("WORLD_NETHER/dim-1", "world/dimensions/DIM-1"),
        ];
        assert!(is_name(refused(twice), "WORLD_NETHER/dim-1"));
        // What is moved is not also exchanged, nor is anything in it.
        let also = vec![nether(), Unit::new("world_nether/DIM-1/region", true, None)];
        assert!(is_name(refused(also), "world_nether/DIM-1/region"));
        // It comes to where nothing is, and from where something is.
        let over = vec![Unit::moved("world_nether/DIM-1", "world/level.dat")];
        assert!(is_name(refused(over), "world_nether/DIM-1"));
        let onto = Unit {
            was_there: true,
            ..Unit::moved("world/level.dat", "world_nether/level.dat")
        };
        assert!(is_name(refused(vec![onto]), "world_nether/level.dat"));
        let gone = vec![Unit::moved("world_the_end/DIM1", "world/DIM1")];
        assert!(matches!(refused(gone), Error::ChangedOnDisk(_)));
        // The app's own is not moved either.
        let own = vec![Unit::moved("eula.txt", "world/eula.txt")];
        assert!(is_name(refused(own), "eula.txt"));
    }

    #[test]
    fn only_a_record_with_moves_says_more_than_one_of_a_restoring() {
        let read = |place: &Place| -> serde_json::Value {
            let record = place.state.join(RECORDS).join("a.json");
            serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap()
        };
        let ending = |step| {
            if step == SwapStep::Swapping {
                resume_unwind(Box::new(()));
            }
        };
        // As an app reads it that knows of no moves.
        let place = Place::new();
        let swap = place.swap();
        let begun = swap.new_folder(Purpose::Restore).unwrap();
        std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
        let units = vec![Unit::new("a.txt", true, Some("a.txt"))];
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(units, Vec::new(), &free, &ending)
        }));
        assert!(ended.is_err());
        let record = read(&place);
        assert_eq!(record["schema"], 1);
        assert!(record.get("made").is_none(), "{record}");
        assert!(record["units"][0].get("from_root").is_none(), "{record}");
        assert_eq!(record["purpose"], "restore");

        // And one that such an app must not take back, which it does not read.
        let place = with_world();
        let swap = place.swap();
        let (begun, units) = moves(&swap);
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(units, Vec::new(), &free, &ending)
        }));
        assert!(ended.is_err());
        let record = read(&place);
        assert_eq!(record["schema"], 2);
        assert_eq!(
            record["made"],
            serde_json::json!(["world/data", "world/data/minecraft"])
        );
        assert_eq!(record["units"][1]["from_root"], "world_nether/DIM-1");
    }

    #[test]
    fn what_is_left_of_one_that_never_began_tells_what_it_was_for() {
        for purpose in [Purpose::Restore, Purpose::Core] {
            let place = Place::new();
            let before = place.holds();
            let swap = place.swap();
            let begun = swap.new_folder(purpose).unwrap();
            std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
            drop(begun);
            let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
            assert_eq!(told, Recovered::Tidied(purpose));
            assert_eq!(place.holds(), before);
            assert!(!place.has_rest());
        }
    }

    #[test]
    fn what_came_of_an_exchange_for_another_core_is_written_down() {
        let place = Place::new();
        let swap = place.swap();
        let said = || concluded(&place.state, "a").unwrap();
        let unit = || vec![Unit::new("a.txt", true, Some("a.txt"))];

        // One that gets to its end.
        let begun = swap.new_folder(Purpose::Core).unwrap();
        let mark = begun.mark().to_string();
        std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
        begun.run(unit(), Vec::new(), &free, &|_| {}).unwrap();
        assert_eq!(said(), Some((mark, Outcome::Came)));
        assert!(!place.has_rest());

        // The next one says nothing until it is over. Its last check fails:
        // all is taken back, and it says so.
        let begun = swap.new_folder(Purpose::Core).unwrap();
        assert_eq!(said(), None);
        let mark = begun.mark().to_string();
        std::fs::write(begun.folder().join("a.txt"), "a newer").unwrap();
        let before = place.holds();
        let checked = Cell::new(0);
        let check = || {
            // Asked once, when all is in its place.
            checked.set(checked.get() + 1);
            assert!(place.holds().contains(&pair("a.txt", "a newer")));
            Err(Error::Cancelled)
        };
        let failed = begun
            .checking(check)
            .run(unit(), Vec::new(), &free, &|_| {});
        assert!(matches!(failed, Err(Error::Cancelled)), "{failed:?}");
        assert_eq!(checked.get(), 1);
        assert_eq!(place.holds(), before);
        assert_eq!(said(), Some((mark, Outcome::TakenBack)));
        assert!(!place.is_unfinished() && !place.has_rest());

        // One that is taken back at a later start of the app says so as well.
        let begun = swap.new_folder(Purpose::Core).unwrap();
        let mark = begun.mark().to_string();
        std::fs::write(begun.folder().join("a.txt"), "the newest").unwrap();
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(unit(), Vec::new(), &free, &|step| {
                if step == SwapStep::Tidying {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        let told = swap.recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        assert_eq!(place.holds(), before);
        assert_eq!(said(), Some((mark, Outcome::TakenBack)));
        // What cannot be read, or says what nothing writes, is not "nothing".
        let file = place.state.join(RECORDS).join("a.core");
        let held = OpenOptions::new().read(true).share_mode(0).open(&file);
        assert!(concluded(&place.state, "a").is_err());
        drop(held);
        let written = std::fs::read(&file).unwrap();
        std::fs::write(&file, "half").unwrap();
        assert!(concluded(&place.state, "a").is_err());
        std::fs::write(&file, written).unwrap();
        // Until whoever asked for it has taken it away.
        forget_outcome(&place.state, "a");
        assert_eq!(said(), None);
    }

    #[test]
    fn of_a_backup_that_is_put_back_nothing_more_is_written_than_before() {
        let place = Place::new();
        let swap = place.swap();
        let begun = swap.new_folder(Purpose::Restore).unwrap();
        std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
        let units = vec![Unit::new("a.txt", true, Some("a.txt"))];
        // What its record says is what it said before there was another core.
        let seen = std::cell::RefCell::new(Vec::new());
        let record = place.state.join(RECORDS).join("a.json");
        let on_step = |step| {
            if step == SwapStep::Swapping {
                *seen.borrow_mut() = std::fs::read(&record).unwrap();
            }
        };
        begun.run(units, Vec::new(), &free, &on_step).unwrap();
        let seen: serde_json::Value = serde_json::from_slice(&seen.borrow()).unwrap();
        // In whatever order they are written.
        let mut keys: Vec<&String> = seen.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["done", "files", "id", "purpose", "schema", "units"]);
        // And nothing is left among the records, as nothing was added.
        assert!(names_of(&place.state.join(RECORDS)).is_empty());
        assert_eq!(concluded(&place.state, "a").unwrap(), None);
    }

    #[test]
    fn many_units_are_told_apart_at_once() {
        let mut places = Apart::default();
        for number in 0..20_000 {
            assert!(places.add(&format!("mods/{}/file-{number}.jar", number % 100)));
        }
        // The same in other letters, one that others are in, and one in another.
        assert!(!places.add("MODS/7/FILE-7.JAR"));
        assert!(!places.add("mods/7"));
        assert!(!places.add("Mods"));
        assert!(!places.add("mods/7/file-7.jar/within"));
        assert!(places.add("mods/7/file-7.jar.txt"));
    }
}
