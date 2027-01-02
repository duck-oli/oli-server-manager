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

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read as _, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

use crate::backup::moment::{Moment, reached};
use crate::backup::world::path_of;
use crate::files::RESTORE_DIR;
use crate::files::handles::{
    Identity, erase, failed, hold, is_link, locate, long_name, move_new, open_plain,
    open_to_delete, remove as remove_held, stamp_for_rename, stamp_of, thing,
};
use crate::http::long_path;
use crate::paths::{MAX_FILE_NAME, is_file_name, is_stored_name};
use crate::store::{
    Expected, SERVER_FILE, flush, is_unread, read_up_to, stage, write_atomic_if, write_through,
};
use crate::{Error, Result};

/// The folder among the app's records in which it is written down what is being
/// exchanged, for each server in a file of its id.
const RECORDS: &str = "restoring";
/// The folder among the app's records with what is noted of the contents of
/// each server, and what waits for them.
const CONTENT: &str = "content";
const SCHEMA: u32 = 1;
/// What a record says that moves something within the server folder. An app
/// from before there were such moves does not read it, and so leaves the
/// folder alone: it would take back all but them.
const SCHEMA_MOVES: u32 = 2;
/// What a record says that moves aside what waits for the contents of the
/// server, too, until it says that the folder is whole. An app from before
/// there was that does not read it, and so leaves the folder alone and the
/// server off: it would take back all but that.
const SCHEMA_LIST: u32 = 3;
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
/// The same for what is put together to change the contents of a server. It
/// says nothing else, ever.
const FOR_CONTENT: &str = ".content";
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
pub enum Purpose {
    /// A backup is put back. Also what a record says that names nothing: it was
    /// written when nothing else was exchanged.
    #[default]
    Restore,
    /// The server gets another core.
    Core,
    /// Mods, plugins or data packs of the server are changed.
    Content,
    /// The modpack of the server is exchanged for another version of it, with
    /// the core if that names another, or that is taken back. What comes of it
    /// is written down as for another core.
    Pack,
}

impl Purpose {
    fn is_restore(&self) -> bool {
        *self == Purpose::Restore
    }

    /// Whether it is written down what came of it, see [`concluded`]: of
    /// all but a change of contents, which notes its own steps.
    fn is_concluded(&self) -> bool {
        *self != Purpose::Content
    }
}

/// How far an exchange is, told to whoever asked for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapStep {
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
pub enum Recovered {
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
pub struct Swap<'a> {
    pub state: &'a Path,
    pub id: &'a str,
    /// The folder of the server, with no link on the way to it.
    pub root: &'a Path,
    /// How long it is tried again to move or remove what something holds.
    pub held_limit: Duration,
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
pub struct Begun<'a> {
    swap: Swap<'a>,
    purpose: Purpose,
    new: PathBuf,
    /// What was written into `.mcsm-restore` to say which exchange it is of.
    /// Only a folder that still says so is this one's.
    mark: String,
    /// Asked once all is in its place, see [`Begun::checking`].
    check: Option<Box<dyn Fn() -> Result<()> + 'a>>,
    /// Asked before anything is written down, see [`Begun::unless`].
    last_look: Option<Box<dyn Fn() -> Result<()> + 'a>>,
    /// See [`Begun::with_list`].
    with_list: bool,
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
    pub fn new_folder(&self, purpose: Purpose) -> Result<Begun<'a>> {
        let (id, root) = (self.id, self.root);
        // Without a name for its record nothing is exchanged.
        let file = record_file(self.state, id);
        let file = file.ok_or_else(|| Error::BadName(id.to_string()))?;
        // Not over one that was broken off: what that put aside would be lost.
        if !matches!(
            standing(&file, id, root),
            Standing::Clear | Standing::Whole(_)
        ) || is_open(self.state, id)
        {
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
            last_look: None,
            with_list: false,
        })
    }

    /// Makes the folder whole again, by the record and by what `.mcsm-restore`
    /// says of itself, and tells what that took.
    ///
    /// `may_move` is asked before anything is moved back, and what it gives is
    /// kept until all is: by it the caller keeps the server from being started
    /// or removed meanwhile, or refuses one that runs.
    pub fn recover<G>(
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
                nothing(match cleared {
                    true => Recovered::Tidied(purpose),
                    false => Recovered::Nothing,
                })
            }
            Standing::Whole(Some(record)) => {
                // It may have failed to get to the disk, and nothing goes before
                // it is there.
                done_flushed(&file, limit).map_err(|error| {
                    tracing::warn!(server = %id, kind = error.kind(), "what an exchange left stays for now");
                    unfinished()
                })?;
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
                list_found(self.state, id, &record, limit)?;
                list_back(self.state, id, &record, limit)?;
                conclude(self.state, id, &record, Outcome::TakenBack)?;
                kept.extend(finish(root, &file, record, limit)?);
                Ok((Recovered::TakenBack(purpose), kept))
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
    pub fn checking(mut self, check: impl Fn() -> Result<()> + 'a) -> Begun<'a> {
        self.check = Some(Box::new(check));
        self
    }

    /// Has `last_look` asked right before it is written down what is exchanged,
    /// when nothing is left to be looked at: if it fails, as when the user has
    /// stopped it, nothing is exchanged. From then on it goes to its end or
    /// back, whoever asks for it to stop.
    pub(crate) fn unless(mut self, last_look: impl Fn() -> Result<()> + 'a) -> Begun<'a> {
        self.last_look = Some(Box::new(last_look));
        self
    }

    /// Has what waits for the contents of the server, if anything does, go with
    /// what it was asked of: it is moved aside first, is back last if all is
    /// taken back, and is removed once all has come.
    pub(crate) fn with_list(mut self) -> Begun<'a> {
        self.with_list = true;
        self
    }

    /// Where what is to come is put, each thing at the place that its unit
    /// names as `comes`. What is there when the exchange ends without it, or is
    /// given up, is removed: nothing may be moved there that is to be kept.
    pub fn folder(&self) -> &Path {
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
    pub fn run(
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
            let list = match self.with_list {
                true => is_there(&list_file(state, id)?)?,
                false => false,
            };
            let mut record = Record {
                schema: schema_of(&units, list),
                id: mark,
                purpose: self.purpose,
                done: false,
                list,
                made: missing_for(root, &units)?,
                units,
                files,
                kept: Vec::new(),
            };
            record.refuse_untakable(root)?;
            // Which thing each of them is that comes, now that nothing is written
            // to it any more.
            for unit in &mut record.units {
                let comes = unit.comes.as_ref().map(|comes| path_of(&self.new, comes));
                let moved = unit.from_root.as_ref().map(|from| path_of(root, from));
                // What is moved within the folder is never deleted, so what it
                // holds is not asked.
                unit.held = comes.as_ref().map(|comes| holds(comes)).transpose()?;
                unit.came = comes.or(moved).map(|comes| thing_at(&comes)).transpose()?;
            }
            // Also as it is once all is moved: it is read again then as well.
            record.done = true;
            record.to_bytes(&file)?;
            record.done = false;
            Ok((file, record))
        };
        let recorded = recorded(self.mark.clone()).and_then(|recorded| {
            reached(Moment::LastLook);
            self.last_look.as_ref().map_or(Ok(()), |look| look())?;
            Ok(recorded)
        });
        let (file, mut record) = match recorded {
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

        on_step(SwapStep::Swapping);
        let exchanged = list_aside(state, id, &record, limit)
            .and_then(|()| exchange(root, &record, limit, may_go, on_step))
            .and_then(|()| self.check.as_ref().map_or(Ok(()), |check| check()));
        let Err(error) = exchanged else {
            on_step(SwapStep::Tidying);
            let came = conclude(state, id, &record, Outcome::Came);
            return came.and_then(|()| finish(root, &file, record, limit).map(drop)).map_err(|error| {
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
            list_back(state, id, &record, limit)?;
            conclude(state, id, &record, Outcome::TakenBack)?;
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
    pub fn discard(self) {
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
    let content = content_note(state, id);
    let noted = |file: &Path| {
        let folder = state.join(RECORDS);
        std::fs::create_dir_all(&folder).map_err(|error| failed(&folder, error))?;
        std::fs::write(file, b"").map_err(|error| failed(file, error))
    };
    match purpose {
        Purpose::Restore => {
            content.as_deref().map_or(Ok(()), remove_file)?;
            remove_file(&file)
        }
        // Of a modpack the same is noted: until its record says which it
        // is, what is put together is only removed.
        Purpose::Core | Purpose::Pack => {
            content.as_deref().map_or(Ok(()), remove_file)?;
            noted(&file)
        }
        Purpose::Content => {
            remove_file(&file)?;
            content.as_deref().map_or(Ok(()), noted)
        }
    }
}

/// Where it is noted that what is put together for the server `id` is to
/// change its contents.
fn content_note(state: &Path, id: &str) -> Option<PathBuf> {
    is_file_name(id).then(|| state.join(RECORDS).join(format!("{id}{FOR_CONTENT}")))
}

/// What the folder that was put together in the server `id` was for, of
/// which no record tells.
fn intended(state: &Path, id: &str) -> Purpose {
    let noted = |file: Option<PathBuf>| file.is_some_and(|file| is_there(&file).unwrap_or(false));
    match (
        noted(intent_file(state, id)),
        noted(content_note(state, id)),
    ) {
        (true, _) => Purpose::Core,
        (false, true) => Purpose::Content,
        (false, false) => Purpose::Restore,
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
    if let Some(file) = content_note(state, id) {
        let _ = std::fs::remove_file(file);
    }
}

/// What came of an exchange for another core or modpack, or of a backup
/// that was put back.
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
/// it is. In the note that says what an exchange is for: whoever asked for
/// it brings its own notes up to that, also at a later start of the app, and
/// takes it away then. Not of a change of contents.
fn conclude(state: &Path, id: &str, record: &Record, outcome: Outcome) -> Result<()> {
    let Some(file) = intent_file(state, id).filter(|_| record.purpose.is_concluded()) else {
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
/// lost, unless it was a change of contents as far as anything says. With its mark,
/// or [`UNKNOWN`] if the record cannot be read.
fn conclude_lost(state: &Path, id: &str, record: &Path) -> Result<()> {
    let record = read_record(record, id).ok().flatten();
    let purpose = record.as_ref().map(|record| record.purpose);
    let Some(file) = intent_file(state, id) else {
        return Ok(());
    };
    if !purpose
        .unwrap_or_else(|| intended(state, id))
        .is_concluded()
    {
        return Ok(());
    }
    let mark = record.map_or(UNKNOWN.to_string(), |record| record.id);
    say(state, &file, &format!("{mark} {LOST}"))
}

/// Puts `said` into the note at `file`, on the disk when this returns.
fn say(state: &Path, file: &Path, said: &str) -> Result<()> {
    let folder = state.join(RECORDS);
    std::fs::create_dir_all(&folder).map_err(|error| failed(&folder, error))?;
    write_through(file, said.as_bytes())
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

/// Whether the place `at` in a server folder is the place `other` or in it,
/// whatever the case of the letters: Windows takes both spellings for one.
fn is_at_or_in(at: &str, other: &str) -> bool {
    let (at, other) = (at.to_lowercase(), other.to_lowercase());
    let rest = at.strip_prefix(&other);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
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
    /// What waited for the contents of the server is moved aside too, see
    /// [`list_aside`]. Not where that is: its name follows from the server and
    /// from which exchange this is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    list: bool,
    /// The folders that were missing for what is moved within the server
    /// folder, and were made for it, one before those in it. They go again,
    /// if nothing else is in them, when that is taken back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    made: Vec<String>,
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
pub struct Unit {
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
    /// another kind of server looks for elsewhere. Nothing comes from `new`
    /// then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) from_root: Option<String>,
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
    /// name of where it comes from.
    fn came_at(&self) -> Option<String> {
        let comes = self.source()?;
        let (folder, _) = self.at.rsplit_once('/').unzip();
        let names: Vec<&str> = folder.into_iter().chain([last(comes)]).collect();
        Some(names.join("/"))
    }

    pub fn new(at: impl Into<String>, was_there: bool, comes: Option<&str>) -> Unit {
        Unit {
            at: at.into(),
            was_there,
            comes: comes.map(String::from),
            from_root: None,
            // Noted when it is written down, see `Begun::run`.
            came: None,
            held: None,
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

    /// As `moved`, over what is at `at`, which is moved aside as what goes
    /// for something from `new` is.
    pub(crate) fn moved_over(from: &str, at: &str) -> Unit {
        Unit {
            was_there: true,
            ..Unit::moved(from, at)
        }
    }

    /// Where that is which takes the place, beside or in the server folder.
    fn source(&self) -> Option<&String> {
        self.comes.as_ref().or(self.from_root.as_ref())
    }
}

/// A file that is not exchanged but written anew: the `server.json` when the whole
/// server goes back, and the settings when the world has another name.
#[derive(Clone, Serialize, Deserialize)]
pub struct Rewritten {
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
        for unit in &self.units {
            if let Some(from) = &unit.from_root
                && !spot(root, from)?.is_there
            {
                return Err(Error::ChangedOnDisk(path_of(root, from)));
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

    /// Whether the place `at` in the server folder is one that this record is
    /// about, or is in one or has one in it: where a unit is or was, where what
    /// came for it is or came from, or a file that is written anew. Such a place
    /// may be empty just now, with the thing aside, and is still not free.
    fn names(&self, at: &str) -> bool {
        let meet = |other: &str| is_at_or_in(at, other) || is_at_or_in(other, at);
        let of_unit = |unit: &Unit| {
            meet(&unit.at)
                || unit.came_at().is_some_and(|came| meet(&came))
                || unit.from_root.as_deref().is_some_and(meet)
        };
        self.units.iter().any(of_unit) || self.files.iter().any(|file| meet(&file.name))
    }

    /// What in it cannot be: a place that is not in the server folder or is the
    /// app's own there, a file that is never written anew, units and files that
    /// contradict each other, or that it is not of this version of the app.
    fn unsound(&self) -> Option<&str> {
        let is_place = |path: &str| path.split('/').all(is_stored_name);
        let is_ours = |path: &String| is_place(path) && !is_own(path);
        let is_known = match self.schema {
            SCHEMA | SCHEMA_MOVES => !self.list,
            SCHEMA_LIST => self.list && is_mark(&self.id),
            _ => false,
        };
        if !is_known || Uuid::parse_str(&self.id).is_err() {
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
        let never = names.find(|name| ![SERVER_FILE, PROPERTIES_FILE].contains(name));
        never.or_else(|| self.contradicts())
    }

    /// Where its units and files contradict each other, whatever is on the disk.
    fn contradicts(&self) -> Option<&str> {
        // Those of the server folder, and those of what is put beside it.
        let (mut places, mut coming) = (Apart::default(), Apart::default());
        for unit in &self.units {
            // What is in another goes aside with it, and is not found again.
            if !places.add(&unit.at) {
                return Some(&unit.at);
            }
            if let Some(from) = &unit.from_root {
                // One thing comes to the place, and goes back from there.
                if unit.comes.is_some() {
                    return Some(&unit.at);
                }
                if !places.add(from) {
                    return Some(from);
                }
            }
            // One thing cannot come to two places, nor with another in it.
            if let Some(comes) = &unit.comes
                && !coming.add(comes)
            {
                return Some(comes);
            }
            // It lands under its own name: under another it would be beside
            // the place, where nothing looks for it.
            if let Some(source) = unit.source()
                && last(source).to_lowercase() != last(&unit.at).to_lowercase()
            {
                return Some(source);
            }
        }
        // Written anew it is another file than the one that came.
        let mut names = self.files.iter().map(|file| file.name.as_str());
        names.find(|name| !places.add(name))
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
    write_through(file, &bytes)?;
    if record.done {
        CAME_THROUGH.is(file, &bytes);
    }
    Ok(())
}

/// The records that say done and are on the disk for certain, by what this run of
/// the app wrote or flushed: by their file, which says of which server they are,
/// the hash of all that was in it.
static CAME_THROUGH: LazyLock<CameThrough> = LazyLock::new(CameThrough::default);

#[derive(Default)]
struct CameThrough(Mutex<HashMap<PathBuf, [u8; 32]>>);

impl CameThrough {
    fn is(&self, file: &Path, bytes: &[u8]) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.insert(file.to_path_buf(), Sha256::digest(bytes).into());
    }

    fn has(&self, file: &Path, bytes: &[u8]) -> bool {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let hash: [u8; 32] = Sha256::digest(bytes).into();
        all.get(file) == Some(&hash)
    }
}

/// Has the record at `file`, which says done, on the disk for certain. Once that
/// came through the file is only read for it, as long as it is that very record:
/// another program that keeps it from being written opens nothing again.
fn done_flushed(file: &Path, limit: Duration) -> Result<()> {
    let unread = |error| failed(file, error);
    let bytes = read_up_to(file, MAX_RECORD).map_err(unread)?;
    if CAME_THROUGH.has(file, &bytes) {
        return Ok(());
    }
    patiently(limit, || {
        let open = OpenOptions::new().read(true).write(true).open(file);
        let open = open.map_err(unread)?;
        // What is flushed is what is remembered, and says done itself.
        let mut bytes = Vec::new();
        let mut all = (&open).take(MAX_RECORD + 1);
        all.read_to_end(&mut bytes).map_err(unread)?;
        if !Record::of(&bytes).is_some_and(|record| record.done) {
            return Err(Error::ChangedOnDisk(file.to_path_buf()));
        }
        flush(&open, file)?;
        CAME_THROUGH.is(file, &bytes);
        Ok(())
    })
}

/// Has what an earlier try wrote or moved to `file` on the disk for certain: that
/// it can be read says only that it has its name for now.
fn flushed(file: &Path, limit: Duration) -> Result<()> {
    patiently(limit, || {
        let open = OpenOptions::new().read(true).write(true).open(file);
        flush(&open.map_err(|error| failed(file, error))?, file)
    })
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
        Ok(true) => {
            !matches!(
                standing(&file, id, dir),
                Standing::Clear | Standing::Whole(_)
            ) || is_open(state, id)
        }
        // Nothing is done in a folder that cannot be looked at, and whoever tries
        // is told why. Only a record says that an exchange is unfinished in it.
        Err(_) => !matches!(read_record(&file, id), Ok(None)),
    }
}

/// What the record of an exchange says of itself that moves these units, and
/// what waits for the contents if there is a `list`.
fn schema_of(units: &[Unit], list: bool) -> u32 {
    let moves = units.iter().any(|unit| unit.from_root.is_some());
    match (list, moves) {
        (true, _) => SCHEMA_LIST,
        (false, true) => SCHEMA_MOVES,
        (false, false) => SCHEMA,
    }
}

/// How the name of what waited for the contents of a server ends while it is
/// moved aside.
const ASIDE: &str = ".aside";

/// Whether this is the mark of an exchange as it is made, and so a part of the
/// name of a file.
fn is_mark(mark: &str) -> bool {
    Uuid::parse_str(mark).is_ok_and(|id| id.to_string() == mark)
}

/// Where it is written down what waits for the contents of the server `id`.
fn list_file(state: &Path, id: &str) -> Result<PathBuf> {
    let name = format!("{id}.next.json");
    let file = is_file_name(&name).then(|| state.join(CONTENT).join(name));
    file.ok_or_else(|| Error::BadName(id.to_string()))
}

/// Where that is while the exchange `mark` is open, beside its place.
fn aside_file(state: &Path, id: &str, mark: &str) -> Result<PathBuf> {
    let name = format!("{id}.{mark}{ASIDE}");
    let file = (is_mark(mark) && is_file_name(&name)).then(|| state.join(CONTENT).join(name));
    file.ok_or_else(|| Error::BadName(id.to_string()))
}

/// Moves what waits for the contents aside, if the record says so: nothing finds
/// it from then on but [`open_list`].
fn list_aside(state: &Path, id: &str, record: &Record, limit: Duration) -> Result<()> {
    if record.list {
        let aside = aside_file(state, id, &record.id)?;
        list_moved(&list_file(state, id)?, &aside, limit)?;
        reached(Moment::ListAside);
    }
    Ok(())
}

/// Puts it back, if it is aside: after all else is back, and before the record
/// says so.
fn list_back(state: &Path, id: &str, record: &Record, limit: Duration) -> Result<()> {
    if !record.list {
        return Ok(());
    }
    let (aside, file) = (aside_file(state, id, &record.id)?, list_file(state, id)?);
    if !is_there(&aside)? {
        return Ok(());
    }
    // Nothing of the app writes one while the record is open. What is there all the
    // same is set aside as a list that cannot be read is.
    if is_there(&file)? {
        tracing::warn!(server = %id, "something is where what was aside goes back to");
        let unread = file.with_extension("unread");
        let _ = std::fs::remove_file(&unread);
        patiently(limit, || move_new(&full(&file)?, &full(&unread)?))?;
    }
    list_moved(&aside, &file, limit)?;
    reached(Moment::ListBack);
    Ok(())
}

/// Of an exchange that an earlier run of the app left: if the list is in its place,
/// that run may have put it back without getting that to the disk.
fn list_found(state: &Path, id: &str, record: &Record, limit: Duration) -> Result<()> {
    if !record.list || is_there(&aside_file(state, id, &record.id)?)? {
        return Ok(());
    }
    let file = list_file(state, id)?;
    match is_there(&file)? {
        true => flushed(&file, limit),
        false => Ok(()),
    }
}

/// Renames it, and has the new name on the disk when this returns: what is moved
/// or written next can be on another drive, which knows nothing of the order.
fn list_moved(from: &Path, to: &Path, limit: Duration) -> Result<()> {
    let open = || {
        let file = OpenOptions::new().read(true).write(true).open(from);
        file.map_err(|error| failed(from, error))
    };
    let (from_, to_) = (full(from)?, full(to)?);
    let file = patiently(limit, || {
        let file = open()?;
        move_new(&from_, &to_).map(|()| file)
    })?;
    flush(&file, to)
}

/// As `move_new` takes it.
fn full(path: &Path) -> Result<PathBuf> {
    long_path(path).map_err(|error| failed(path, error))
}

/// Where what waits for the contents of the server `id` may be found while it is
/// aside: only as long as the exchange that moved it is open, see [`is_open`].
pub(crate) fn open_list(state: &Path, id: &str) -> Result<Option<PathBuf>> {
    let Some(file) = record_file(state, id) else {
        return Ok(None);
    };
    match read_record(&file, id)? {
        Some(record) if record.list && !record.done => aside_file(state, id, &record.id).map(Some),
        // One that is done says of no list any more that it had one.
        Some(record) if record.done => {
            let aside = aside_file(state, id, &record.id).ok();
            let aside = aside.filter(|aside| is_there(aside).unwrap_or(true));
            Ok(aside.filter(|_| is_open(state, id)))
        }
        _ => Ok(None),
    }
}

/// The server of whose list this is the name while it is aside.
fn aside_of(name: &std::ffi::OsStr) -> Option<&str> {
    let of = name.to_str()?.strip_suffix(ASIDE)?;
    let (id, mark) = of.rsplit_once('.')?;
    is_mark(mark).then_some(id)
}

/// All that says how each exchange that is open is taken back, and what waits
/// with it, by its place below `state`. An error if not all of it can be listed.
pub(crate) fn left_open(state: &Path) -> Result<Vec<PathBuf>> {
    let mut ids = all_recorded(state)?;
    ids.retain(|id| is_open(state, id));
    let mut left = Vec::new();
    for id in &ids {
        left.push(Path::new(RECORDS).join(format!("{id}.json")));
        left.push(Path::new(CONTENT).join(format!("{id}.next.json")));
    }
    let content = state.join(CONTENT);
    let unlisted = |error| failed(&content, error);
    let entries = match std::fs::read_dir(&content) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(left),
        entries => entries.map_err(unlisted)?,
    };
    for entry in entries {
        let name = entry.map_err(unlisted)?.file_name();
        if aside_of(&name).is_some_and(|of| ids.iter().any(|id| id == of)) {
            left.push(Path::new(CONTENT).join(name));
        }
    }
    Ok(left)
}

/// Removes each list that lies aside and whose exchange is over: that has come,
/// or was given up, and nobody was to be asked about the list again. Not one of
/// a server whose record is open. What cannot be removed now says nothing to
/// anyone, and goes the next time.
pub(crate) fn forget_lists(state: &Path) {
    let entries = std::fs::read_dir(state.join(CONTENT));
    for entry in entries.into_iter().flatten().flatten() {
        let name = entry.file_name();
        if let Some(id) = aside_of(&name)
            && !is_open(state, id)
            && let Err(error) = std::fs::remove_file(entry.path())
        {
            tracing::warn!(server = %id, kind = %error.kind(), "what waited is not removed yet");
        }
    }
}

/// Whether a record says that something is being exchanged in the folder of the
/// server `id`, or one that cannot be read may say so. What was there may be only
/// in its backups then, wherever its folder is by now.
///
/// One that says done is flushed for whoever asks, and is open until that has come
/// through once in this run of the app: that it can be read says only that it has its name for now, and after
/// the PC goes off the one before it could be there again. Nothing that goes by
/// the end of an exchange may be done, or thrown away, before that.
pub(crate) fn is_open(state: &Path, id: &str) -> bool {
    let Some(file) = record_file(state, id) else {
        return false;
    };
    match read_record(&file, id) {
        Ok(None) => false,
        Ok(Some(record)) if record.done => {
            let is_gone = || is_there(&file).is_ok_and(|is_there| !is_there);
            done_flushed(&file, Duration::ZERO).is_err() && !is_gone()
        }
        _ => true,
    }
}

/// Whether an exchange is open for the server `id` that is not of the folder `dir`,
/// by what `.mcsm-restore` says there: the folder is a copy then, and what is kept
/// is for the one that is away. Of a record that is broken nobody knows which
/// exchange it is of. An error if it cannot be told just now. The record is read once,
/// so that nothing that holds it later on makes it look broken.
pub(crate) fn is_of_another(state: &Path, id: &str, dir: &Path) -> Result<bool> {
    let Some(file) = record_file(state, id) else {
        return Ok(false);
    };
    let record = match read_up_to(&file, MAX_RECORD) {
        Ok(bytes) => Record::of(&bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            let error = failed(&file, error);
            if matches!(error, Error::InUse { .. }) || is_unread(&error) {
                return Err(error);
            }
            None
        }
    };
    // As `is_open` takes one that says done.
    if record.as_ref().is_some_and(|record| record.done) {
        return match done_flushed(&file, Duration::ZERO) {
            Err(error) if is_there(&file).unwrap_or(true) => Err(error),
            _ => Ok(false),
        };
    }
    let (is_scratch, _, mark) = look(&dir.join(RESTORE_DIR))?;
    Ok(match record {
        Some(record) => mark != Some(record.id),
        None => !is_scratch,
    })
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
    #[cfg(test)]
    tests::AT_LOOK.take().into_iter().for_each(|then| then());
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
pub struct Spot {
    /// Spelled as it is on the disk. If nothing is there, it ends with the first
    /// name that is missing, as it was asked for.
    pub at: String,
    pub is_there: bool,
}

/// Looks for the place `at` in `folder`. A link on the way there is not followed,
/// and neither is a file one: both are in the way.
pub fn spot(folder: &Path, at: &str) -> Result<Spot> {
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
/// alone: see [`thing`].
///
/// If the volume does not say which of the two it is, that is an error: taken
/// for the other kind, the same thing would be another one the next time.
fn thing_at(path: &Path) -> Result<Identity> {
    Ok(thing(stamp_for_rename(path)?))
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
pub(crate) fn patiently<T>(limit: Duration, work: impl FnMut() -> Result<T>) -> Result<T> {
    again_while(is_held, limit, work)
}

/// Tries `work` again for a while as long as its error is one that `can_pass`.
pub(crate) fn again_while<T>(
    can_pass: impl Fn(&Error) -> bool,
    limit: Duration,
    mut work: impl FnMut() -> Result<T>,
) -> Result<T> {
    let end = Instant::now() + limit;
    loop {
        match work() {
            Err(error) if can_pass(&error) && Instant::now() < end => {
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
    for folder in &record.made {
        let _way = way(root, folder)?;
        make_folder(&path_of(root, folder))?;
        reached(Moment::Moved);
    }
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
        if let Some(from) = &unit.from_root {
            let _way = (way(root, &unit.at)?, way(root, from)?);
            on_step(SwapStep::Moving);
            reached(Moment::Moving);
            let to = place.with_file_name(last(from));
            moved(&path_of(root, from), &to, limit)?;
            reached(Moment::Moved);
        }
    }
    for file in &record.files {
        let path = root.join(&file.name);
        // Not over what someone wrote there meanwhile: asked before each
        // try, as a program that has the file open may save while this waits
        // for it to let go.
        let is_same = || match read_whole(&path, MAX_SETTINGS)? == file.before {
            true => Ok(()),
            false => Err(Error::ChangedOnDisk(path.clone())),
        };
        write_atomic_if(&path, Expected::of(&file.before), &file.after, is_same)?;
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
///
/// What was moved within the server folder goes back to where it came from,
/// or beside if something is there by now, and is never deleted. The folders
/// that were made for it go again, unless something is in them.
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
    let made = record.made.clone();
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
    // Only one that is empty: what someone put there since is not the app's.
    for folder in made.iter().rev() {
        let path = path_of(root, folder);
        // As patiently as all else is moved: whoever looks into what has
        // just appeared must not leave the server broken off.
        let removed = patiently(limit, || match std::fs::remove_dir(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) if error.kind() == ErrorKind::DirectoryNotEmpty => Ok(false),
            Err(error) => Err(failed(&path, error)),
        })?;
        if removed {
            reached(Moment::MovedBack);
        }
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
        if let Some(from) = &unit.from_root {
            return self.moved_within(unit, from);
        }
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

    /// Takes back a unit that was moved within the server folder from `from`,
    /// and what was put aside for it.
    fn moved_within(&mut self, unit: &Unit, from: &str) -> Result<()> {
        let aside = path_of(&self.old, &unit.at);
        let is_aside = unit.was_there && is_there(&aside)?;
        // As it was before: what lies at the place is what was there.
        if unit.was_there && !is_aside {
            return Ok(());
        }
        self.back_within(unit, from)?;
        if is_aside {
            let _way = (self.way_to(&unit.at, true)?, way(&self.old, &unit.at)?);
            (self.on_step)(SwapStep::Moving);
            moved(&aside, &path_of(self.root, &unit.at), self.limit)?;
            reached(Moment::MovedBack);
        }
        Ok(())
    }

    /// What lies at the place of a unit that was moved within the server
    /// folder goes back to `from` if nothing is there, as when its turn came
    /// and nothing was done since. Otherwise it is where it was and what lies
    /// at the place is someone's own, which is kept beside. Nothing of it is
    /// deleted, so nobody asks which thing it is.
    fn back_within(&mut self, unit: &Unit, from: &str) -> Result<()> {
        let at = unit.came_at().unwrap_or_else(|| unit.at.clone());
        let place = path_of(self.root, &at);
        let Some(_way) = self.way_to(&unit.at, false)? else {
            return Ok(());
        };
        if !is_there(&place)? {
            return Ok(());
        }
        let back = path_of(self.root, from);
        let _back = self.way_to(from, true)?;
        if is_there(&back)? {
            return self.set_beside(&place, &at);
        }
        (self.on_step)(SwapStep::Moving);
        moved(&place, &back, self.limit)?;
        reached(Moment::MovedBack);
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
                Some(before) => write_atomic_if(&path, Expected::of(&now), before, is_same),
                None => patiently(self.limit, || remove_unchanged(&path, is_same)),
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

/// Removes a file that `check` still finds as it was. Nobody can write to it
/// between that look and its going.
fn remove_unchanged(path: &Path, check: impl Fn() -> Result<()>) -> Result<()> {
    #[cfg(test)]
    use crate::store::at_save::{At, tell};
    let held = match open_to_delete(path) {
        // It went meanwhile, or is held by another: `check` may know more.
        Err(error) => {
            check()?;
            #[cfg(test)]
            tell(At::Blocked, path);
            return Err(error);
        }
        Ok(held) => held,
    };
    check()?;
    #[cfg(test)]
    tell(At::Compared, path);
    remove_held(held, path)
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
        // Nothing is left to do that an app from before could not.
        let had_list = std::mem::take(&mut record.list);
        record.schema = schema_of(&record.units, false);
        write_record(file, &record)?;
        reached(Moment::Marked);
        if had_list && let Some(state) = file.parent().and_then(Path::parent) {
            forget_lists(state);
            reached(Moment::ListGone);
        }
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
    // What it was for is said by nothing any more, and need not be.
    let id = name_of(file);
    if let (Some(state), Some(id)) = (
        file.parent().and_then(Path::parent),
        id.strip_suffix(".json"),
    ) {
        forget_intent(state, id);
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
    use std::rc::Rc;

    use tempfile::TempDir;

    use super::*;
    use crate::store::at_save::{self, At};

    thread_local! {
        /// Done once, when it is looked what `.mcsm-restore` says.
        pub(super) static AT_LOOK: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    }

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
        unpacked_for(swap, Purpose::Core)
    }

    fn unpacked_for<'a>(swap: &Swap<'a>, purpose: Purpose) -> (Begun<'a>, Vec<Unit>) {
        let begun = swap.new_folder(purpose).unwrap();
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
            list: false,
            made: Vec::new(),
            units: Vec::new(),
            files: Vec::new(),
            kept: Vec::new(),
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
            list: false,
            made: Vec::new(),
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
        let begun = swap.new_folder(Purpose::Restore).unwrap();
        std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
        std::fs::create_dir(begun.folder().join("world")).unwrap();
        std::fs::write(begun.folder().join("world/level.dat"), "level").unwrap();
        let units = vec![
            Unit::new("a.txt", true, Some("a.txt")),
            Unit::new("a.txt.edited", true, None),
            Unit::new("world", false, Some("world")),
        ];
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(units, Vec::new(), &free, &|step| {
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
        let begun = place.swap().new_folder(Purpose::Restore).unwrap();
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
            begun.run(units, Vec::new(), &free, &|step| {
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
        let (begun, units) = unpacked_for(&swap, Purpose::Restore);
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
        let (begun, units) = unpacked_for(&swap, Purpose::Restore);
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

    /// Has `editor`, which has the settings open so that nothing takes their
    /// place, save `text` and let go the first time that they cannot be replaced.
    /// Before that it does `first`.
    fn saves_when_blocked(
        settings: &Path,
        mut editor: File,
        text: &'static str,
        first: impl FnOnce() + 'static,
    ) -> (at_save::Doing, std::rc::Rc<Cell<bool>>) {
        use std::io::{Seek, SeekFrom, Write};
        at_save::once(At::Blocked, settings, move || {
            first();
            editor.set_len(0).unwrap();
            editor.seek(SeekFrom::Start(0)).unwrap();
            editor.write_all(text.as_bytes()).unwrap();
        })
    }

    #[test]
    fn what_is_saved_while_a_file_waits_to_be_written_anew_is_not_written_over() {
        let place = Place::new();
        let path = place.root.join(PROPERTIES_FILE);
        std::fs::write(&path, "a=b").unwrap();
        let swap = place.swap();
        let (begun, units) = unpacked_for(&swap, Purpose::Restore);
        let files = vec![Rewritten {
            name: PROPERTIES_FILE.to_string(),
            before: Some(b"a=b".to_vec()),
            after: b"c=d".to_vec(),
        }];
        // An editor has the file open, so that nothing takes its place, and
        // saves while the exchange waits for it to let go.
        let mut editor = OpenOptions::new();
        let editor = editor.read(true).write(true).share_mode(3);
        let editor = editor.open(&path).unwrap();
        let (_doing, done) = saves_when_blocked(&path, editor, "mine", || {});
        let failed = begun.run(units, files, &free, &|_| {});
        assert!(done.get());
        assert!(matches!(failed, Err(Error::ChangedOnDisk(_))), "{failed:?}");
        let expected = [
            pair("a.txt", "old a"),
            pair("b.txt", "old b"),
            pair(PROPERTIES_FILE, "a=b"),
            pair("server.properties.edited", "mine"),
        ];
        assert_eq!(all_in(&place.root), expected);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    /// Has someone try to write the settings right after each last look at them,
    /// and tells how often that was so. It must never work.
    fn never_written_after_the_look(settings: &Path) -> (at_save::Doing, std::rc::Rc<Cell<u32>>) {
        let tried = std::rc::Rc::new(Cell::new(0));
        let (settings, count) = (settings.to_path_buf(), tried.clone());
        let doing = at_save::act(move |at, path| {
            if at == At::Compared && path == settings {
                let written = std::fs::write(path, "theirs");
                assert!(written.is_err(), "it was written and is lost");
                count.set(count.get() + 1);
            }
        });
        (doing, tried)
    }

    #[test]
    fn nobody_writes_between_the_last_look_and_what_is_written_anew_or_put_back() {
        let place = Place::new();
        let settings = place.root.join(PROPERTIES_FILE);
        let (_doing, tried) = never_written_after_the_look(&settings);
        settings_edited_after(&place, "mine");
        assert_eq!(tried.get(), 1);
        let told = place.swap().recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        assert_eq!(tried.get(), 2);
        assert!(place.holds().contains(&pair(PROPERTIES_FILE, "a=b")));
    }

    #[test]
    fn settings_that_may_be_deleted_but_not_marked_go_again() {
        let place = Place::new();
        let settings = place.root.join(PROPERTIES_FILE);
        let begun = place.swap().new_folder(Purpose::Core).unwrap();
        let files = vec![Rewritten {
            name: PROPERTIES_FILE.to_string(),
            before: None,
            after: b"c=d".to_vec(),
        }];
        ended_with_files(begun, files);
        // Everyone is kept from writing its attributes, and from no more.
        let denied = std::process::Command::new("icacls")
            .arg(crate::paths::simplified(settings.clone()))
            .args(["/deny", "*S-1-1-0:(WA)"])
            .output()
            .unwrap();
        assert!(denied.status.success(), "{denied:?}");
        let told = place.swap().recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        assert!(!settings.exists());
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    /// Writes `files` anew, and ends the program before that is noted as done.
    fn ended_with_files(begun: Begun<'_>, files: Vec<Rewritten>) {
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(Vec::new(), files, &free, &|step| {
                if step == SwapStep::Tidying {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
    }

    #[test]
    fn settings_that_were_not_there_go_again_and_never_with_a_later_edit() {
        // Someone writes after the last look, or has them open and writes before
        // letting go.
        for at in [At::Compared, At::Blocked] {
            let place = Place::new();
            let settings = place.root.join(PROPERTIES_FILE);
            let begun = place.swap().new_folder(Purpose::Core).unwrap();
            let files = vec![Rewritten {
                name: PROPERTIES_FILE.to_string(),
                before: None,
                after: b"c=d".to_vec(),
            }];
            ended_with_files(begun, files);
            assert_eq!(std::fs::read(&settings).unwrap(), b"c=d");

            let swap = Swap {
                held_limit: Duration::from_secs(5),
                ..place.swap()
            };
            let mut expected = vec![pair("a.txt", "old a"), pair("b.txt", "old b")];
            if at == At::Compared {
                let (_doing, tried) = never_written_after_the_look(&settings);
                swap.recover(|| Ok(()), &|_| {}).unwrap();
                assert_eq!(tried.get(), 1);
            } else {
                let mut editor = OpenOptions::new();
                let editor = editor.write(true).share_mode(3).open(&settings).unwrap();
                let (_doing, done) = saves_when_blocked(&settings, editor, "mine", || {});
                swap.recover(|| Ok(()), &|_| {}).unwrap();
                assert!(done.get());
                expected.push(pair("server.properties.edited", "mine"));
            }
            assert_eq!(all_in(&place.root), expected);
            assert!(!place.is_unfinished() && !place.has_rest());
        }
    }

    #[test]
    fn taking_back_that_ends_after_each_move_goes_on_at_the_next_try() {
        let place = Place::new();
        std::fs::write(place.root.join(PROPERTIES_FILE), "a=b").unwrap();
        let before = all_in(&place.root);
        let swap = place.swap();
        let (begun, mut units) = unpacked_for(&swap, Purpose::Restore);
        std::fs::create_dir(begun.folder().join("world")).unwrap();
        std::fs::write(begun.folder().join("world/level.dat"), "level").unwrap();
        units.push(Unit::new("world", false, Some("world")));
        let files = vec![Rewritten {
            name: PROPERTIES_FILE.to_string(),
            before: Some(b"a=b".to_vec()),
            after: b"c=d".to_vec(),
        }];
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(units, files, &free, &|step| {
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
        let begun = swap.new_folder(Purpose::Restore).unwrap();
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
        let begun = swap.new_folder(Purpose::Restore).unwrap();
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
            let begun = swap.new_folder(Purpose::Restore).unwrap();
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
        let begun = place.swap().new_folder(Purpose::Core).unwrap();
        let units = vec![Unit::new(kept, true, None)];
        let files = vec![Rewritten {
            name: PROPERTIES_FILE.to_string(),
            before: Some(b"a=b".to_vec()),
            after: b"c=d".to_vec(),
        }];
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(units, files, &free, &|step| {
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
        let settings = place.root.join(PROPERTIES_FILE);
        let mut editor = OpenOptions::new();
        let editor = editor.write(true).share_mode(3).open(&settings).unwrap();
        let kept = place.root.join("server.properties.edited-2");
        let (_doing, done) = saves_when_blocked(&settings, editor, "mine too", move || {
            assert_eq!(std::fs::read(kept).unwrap(), b"mine");
        });
        let told = place.swap().recover(|| Ok(()), &|_| {}).unwrap();
        assert!(done.get());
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
            list: false,
            made: Vec::new(),
            units: vec![Unit::new(at, true, None)],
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
    fn by_a_record_that_could_not_have_been_made_nothing_is_moved_or_removed() {
        type Damage = fn(&mut Record);
        let damages: [Damage; 6] = [
            // Two units of one place, and one in another.
            |record| record.units[1].at = "A.txt".to_string(),
            |record| record.units[1].at = "a.txt/b.txt".to_string(),
            // One thing for two places.
            |record| record.units[1].comes = Some("a.txt".to_string()),
            // What comes would land beside its place.
            |record| record.units[0].comes = Some("b.txt".to_string()),
            // Two things for one place.
            |record| record.units[0].from_root = Some("libs/a.txt".to_string()),
            // A file that is written anew is a unit too.
            |record| {
                record.units[1].at = PROPERTIES_FILE.to_string();
                record.units[1].comes = None;
                record.files.push(Rewritten {
                    name: PROPERTIES_FILE.to_string(),
                    before: None,
                    after: Vec::new(),
                });
            },
        ];
        for (nth, damage) in damages.into_iter().enumerate() {
            let place = Place::new();
            let before = place.holds();
            broken_off(&place);
            let file = place.state.join(RECORDS).join("a.json");
            let sound = std::fs::read(&file).unwrap();
            let mut record = Record::of(&sound).unwrap();
            damage(&mut record);
            let damaged = serde_json::to_vec(&record).unwrap();
            std::fs::write(&file, &damaged).unwrap();
            let there = all_in(&place.root);

            let told = place.swap().recover(|| Ok(()), &|_| {});
            let is_refused = matches!(&told, Err(Error::RestoreUnfinished(id)) if id == "a");
            assert!(is_refused, "{nth}: {told:?}");
            assert_eq!(all_in(&place.root), there, "{nth}");
            assert_eq!(std::fs::read(&file).unwrap(), damaged, "{nth}");
            assert!(place.is_unfinished(), "{nth}");

            // As it was written it is still taken back.
            std::fs::write(&file, &sound).unwrap();
            let told = place.swap().recover(|| Ok(()), &|_| {}).unwrap();
            assert_eq!(told, Recovered::TakenBack(Purpose::Core));
            assert_eq!(place.holds(), before);
        }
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
            list: false,
            made: Vec::new(),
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

    /// As `moves`, with one of the files going over one that the server made
    /// anew at its place.
    fn moves_over<'a>(place: &Place, swap: &Swap<'a>) -> (Begun<'a>, Vec<Unit>) {
        let anew = place.root.join("world/data/minecraft/rules.dat");
        std::fs::create_dir_all(anew.parent().unwrap()).unwrap();
        std::fs::write(anew, "made anew").unwrap();
        let (begun, mut units) = moves(swap);
        units[2] = Unit::moved_over(
            "world/dimensions/overworld/data/rules.dat",
            "world/data/minecraft/rules.dat",
        );
        (begun, units)
    }

    #[test]
    fn what_is_moved_over_something_puts_that_aside_and_gives_it_back() {
        let place = with_world();
        let swap = place.swap();
        let (begun, units) = moves_over(&place, &swap);
        begun.run(units, Vec::new(), &free, &|_| {}).unwrap();
        let now = server_of(&place);
        assert!(now.contains(&pair("world/data/minecraft/rules.dat", "rules")));
        assert!(now.contains(&pair("world/data/minecraft/weather.dat", "weather")));
        // What was there went with all else that was put aside.
        assert!(
            !now.iter().any(|(_, holds)| holds == "made anew"),
            "{now:?}"
        );
        assert!(!place.is_unfinished() && !place.has_rest());

        // At every step of the exchange, and of taking it back.
        for (ends_at, back_ends_at) in (1..=14).flat_map(|at| [(at, 0), (at, 1), (at, 2), (at, 3)])
        {
            let place = with_world();
            let swap = place.swap();
            let (begun, units) = moves_over(&place, &swap);
            let before = server_of(&place);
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
                continue;
            }
            let name = format!("ended at {ends_at}, then at {back_ends_at}");
            assert!(ended.is_err(), "{name}");
            if back_ends_at > 0 {
                let on_step = ending(back_ends_at);
                let _ = catch_unwind(AssertUnwindSafe(|| swap.recover(|| Ok(()), &on_step)));
            }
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
    fn what_is_where_something_that_was_moved_came_from_is_left_and_that_is_kept_beside() {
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
        std::fs::write(place.root.join("world_nether/DIM-1/mine.txt"), "mine").unwrap();

        let (told, kept) = swap.recover_naming(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        // Neither is moved over the other, and nothing of either is gone.
        assert_eq!(kept, ["world/DIM-1.edited"]);
        let now = server_of(&place);
        assert!(now.contains(&pair("world_nether/DIM-1/mine.txt", "mine")));
        assert!(now.contains(&pair("world/DIM-1.edited/region/r.mca", "nether")));
        assert!(!now.iter().any(|(at, _)| at.starts_with("world/DIM-1/")));
        // The others are back where they were.
        assert!(now.contains(&pair("world/dimensions/overworld/data/rules.dat", "rules")));
        assert!(now.contains(&pair("a.txt", "old a")));
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn what_someone_put_where_something_was_moved_to_is_kept_beside() {
        let place = with_world();
        let before = server_of(&place);
        let swap = place.swap();
        let (begun, units) = moves(&swap);
        // It ends when the folders are made and nothing is moved yet.
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(units, Vec::new(), &free, &|step| {
                if step == SwapStep::Moving {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        // Someone puts their own file where one was to go.
        let own = place.root.join("world/data/minecraft/rules.dat");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(own, "mine").unwrap();

        let (told, kept) = swap.recover_naming(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        assert_eq!(kept, ["world/data/minecraft/rules.dat.edited"]);
        // The folders that were made stay, as they are not empty.
        let mut expected = before;
        expected.push(pair("world/data", "<folder>"));
        expected.push(pair("world/data/minecraft", "<folder>"));
        expected.push(pair("world/data/minecraft/rules.dat.edited", "mine"));
        expected.sort();
        assert_eq!(server_of(&place), expected);
        assert!(!place.is_unfinished() && !place.has_rest());
    }

    #[test]
    fn a_folder_that_was_made_and_is_held_for_a_moment_is_waited_for() {
        use std::os::windows::fs::OpenOptionsExt;
        let place = with_world();
        let before = server_of(&place);
        let swap = place.swap();
        let (begun, units) = moves(&swap);
        // It ends when the folders are made and nothing is moved yet.
        let ended = catch_unwind(AssertUnwindSafe(|| {
            begun.run(units, Vec::new(), &free, &|step| {
                if step == SwapStep::Moving {
                    resume_unwind(Box::new(()));
                }
            })
        }));
        assert!(ended.is_err());
        // Another program looks into one of them, as a virus scanner does
        // with what has just appeared, and lets nobody remove it meanwhile.
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let mut held = OpenOptions::new();
        let held = held.read(true).share_mode(3).custom_flags(BACKUP_SEMANTICS);
        let held = held.open(place.root.join("world/data/minecraft")).unwrap();
        let looking = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });

        let patient = Swap {
            // Beside test programs that take all processors the one that holds it can get no
            // turn for seconds.
            held_limit: Duration::from_secs(90),
            ..place.swap()
        };
        let (told, kept) = patient.recover_naming(|| Ok(()), &|_| {}).unwrap();
        looking.join().unwrap();
        assert_eq!(told, Recovered::TakenBack(Purpose::Core));
        assert_eq!(kept, Vec::<String>::new());
        assert_eq!(server_of(&place), before);
        assert!(!place.is_unfinished() && !place.has_rest());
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
        // Nor over something that is not there.
        let onto = Unit::moved_over("world/level.dat", "world_nether/level.dat");
        assert!(matches!(refused(vec![onto]), Error::ChangedOnDisk(_)));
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
        // Which is what a record says that names no purpose.
        assert!(record.get("purpose").is_none(), "{record}");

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
    fn what_is_stopped_at_the_last_look_leaves_all_as_it_was() {
        let place = Place::new();
        let before = place.holds();
        let swap = place.swap();
        let begun = swap.new_folder(Purpose::Pack).unwrap();
        std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
        let units = vec![Unit::new("a.txt", true, Some("a.txt"))];
        let looks = std::cell::Cell::new(0);
        let begun = begun.unless(|| {
            looks.set(looks.get() + 1);
            // Nothing says yet that anything is exchanged.
            assert!(!is_open(&place.state, "a"));
            Err(Error::Cancelled)
        });
        let steps = std::cell::Cell::new(0);
        let step = |_| steps.set(steps.get() + 1);
        let stopped = begun.run(units, Vec::new(), &free, &step);
        assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
        assert_eq!((looks.get(), steps.get()), (1, 0));
        assert_eq!(place.holds(), before);
        assert_eq!(concluded(&place.state, "a").unwrap(), None);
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
    fn of_a_backup_that_is_put_back_only_what_came_of_it_is_written_more_than_before() {
        let place = Place::new();
        let swap = place.swap();
        let begun = swap.new_folder(Purpose::Restore).unwrap();
        let mark = begun.mark().to_string();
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
        assert_eq!(keys, ["done", "files", "id", "schema", "units"]);
        // What came of it is left for whoever notes what the backup said,
        // until the next exchange begins.
        assert_eq!(names_of(&place.state.join(RECORDS)), ["a.core"]);
        let said = concluded(&place.state, "a").unwrap();
        assert_eq!(said, Some((mark, Outcome::Came)));
        swap.new_folder(Purpose::Restore).unwrap().discard();
        assert!(names_of(&place.state.join(RECORDS)).is_empty());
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

    /// Something waits for the contents of the server.
    fn waiting(place: &Place) -> PathBuf {
        let content = place.state.join(CONTENT);
        std::fs::create_dir_all(&content).unwrap();
        std::fs::write(content.join("a.next.json"), "what waits").unwrap();
        content
    }

    /// One that goes with what waits, and ends once all has come.
    fn with_list_ended(place: &Place) -> serde_json::Value {
        let begun = place.swap().new_folder(Purpose::Pack).unwrap().with_list();
        std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
        let units = vec![Unit::new("a.txt", true, Some("a.txt"))];
        let ending = begun.checking(|| resume_unwind(Box::new(())));
        let ended = catch_unwind(AssertUnwindSafe(|| {
            ending.run(units, Vec::new(), &free, &|_| {})
        }));
        assert!(ended.is_err());
        let record = std::fs::read(place.state.join(RECORDS).join("a.json")).unwrap();
        serde_json::from_slice(&record).unwrap()
    }

    #[test]
    fn what_waits_is_aside_while_an_exchange_is_open_and_then_back() {
        let place = Place::new();
        let (before, content) = (place.holds(), waiting(&place));
        let record = with_list_ended(&place);
        // An app from before there was that takes no such record.
        assert_eq!(record["schema"], 3);
        assert_eq!(record["list"], true);
        // Where the list is it does not say.
        let mark = record["id"].as_str().unwrap();
        let text = record.to_string();
        assert!(
            !text.contains("next.json") && !text.contains(ASIDE),
            "{text}"
        );
        let aside = format!("a.{mark}{ASIDE}");
        assert_eq!(names_of(&content), std::slice::from_ref(&aside));
        assert_eq!(
            open_list(&place.state, "a").unwrap(),
            Some(content.join(&aside))
        );
        // It stays while that is open.
        forget_lists(&place.state);
        assert_eq!(names_of(&content), [aside]);

        place.swap().recover(|| Ok(()), &|_| {}).unwrap();
        assert_eq!(place.holds(), before);
        assert_eq!(names_of(&content), ["a.next.json"]);
        let list = std::fs::read_to_string(content.join("a.next.json")).unwrap();
        assert_eq!(list, "what waits");
        assert_eq!(open_list(&place.state, "a").unwrap(), None);
    }

    #[test]
    fn what_waits_goes_with_an_exchange_that_comes() {
        for held in [false, true] {
            let place = Place::new();
            let content = waiting(&place);
            let begun = place.swap().new_folder(Purpose::Pack).unwrap().with_list();
            std::fs::write(begun.folder().join("a.txt"), "a new").unwrap();
            let units = vec![Unit::new("a.txt", true, Some("a.txt"))];
            let open = Cell::new(None);
            let check = || {
                if held {
                    let aside = content.join(&names_of(&content)[0]);
                    let mut options = OpenOptions::new();
                    open.set(Some(options.read(true).share_mode(1).open(aside).unwrap()));
                }
                Ok(())
            };
            let begun = begun.checking(check);
            begun.run(units, Vec::new(), &free, &|_| {}).unwrap();
            assert!(place.holds().contains(&pair("a.txt", "a new")));
            // One that cannot be removed yet says nothing any more.
            assert_eq!(names_of(&content).len(), usize::from(held));
            assert!(!content.join("a.next.json").exists());
            assert_eq!(open_list(&place.state, "a").unwrap(), None);
            drop(open.take());
            forget_lists(&place.state);
            assert_eq!(names_of(&content), [""; 0]);
        }
    }

    /// The name of a file is there, and nobody knows whether it is on the disk:
    /// the PC can go off, and what was before is there again.
    #[test]
    fn nothing_goes_by_a_record_that_may_not_be_on_the_disk() {
        for is_done in [false, true] {
            let place = Place::new();
            let (before, content) = (place.holds(), waiting(&place));
            let record = with_list_ended(&place);
            let file = place.state.join(RECORDS).join("a.json");
            let old = place.root.join(RESTORE_DIR).join(OLD).join("a.txt");
            at_save::NO_FLUSH.set(Some("a.json"));
            if is_done {
                // It gets its name, and that is all that is known.
                let read = Record::of(record.to_string().as_bytes()).unwrap();
                assert!(finish(&place.root, &file, read, Duration::ZERO).is_err());
                let read = read_record(&file, "a").unwrap().unwrap();
                assert!(read.done);
            }
            let aside = names_of(&content);
            // The app is started again.
            forget_lists(&place.state);
            assert_eq!(names_of(&content), aside);
            if is_done {
                // It is open to everybody, and the list waits still.
                assert!(place.is_unfinished() && is_open(&place.state, "a"));
                assert!(open_list(&place.state, "a").unwrap().is_some());
                assert!(place.swap().new_folder(Purpose::Core).is_err());
                assert!(place.swap().recover(|| Ok(()), &|_| {}).is_err());
                assert_eq!(names_of(&content), aside);
                assert!(old.is_file() && file.is_file());
            }
            at_save::NO_FLUSH.set(None);
            assert_eq!(is_open(&place.state, "a"), !is_done);
            forget_lists(&place.state);
            place.swap().recover(|| Ok(()), &|_| {}).unwrap();
            assert!(!place.has_rest());
            match is_done {
                true => assert_eq!(names_of(&content), [""; 0]),
                false => {
                    assert_eq!(names_of(&content), ["a.next.json"]);
                    assert_eq!(place.holds(), before);
                }
            }
        }
    }

    /// It is asked of the disk once: whoever keeps the file from being written
    /// later on opens nothing again. Another record is asked for anew.
    #[test]
    fn a_done_record_that_came_through_is_not_flushed_again() {
        for is_written_here in [true, false] {
            let place = Place::new();
            with_list_ended(&place);
            let file = place.state.join(RECORDS).join("a.json");
            let mut record = read_record(&file, "a").unwrap().unwrap();
            record.done = true;
            if is_written_here {
                write_record(&file, &record).unwrap();
            } else {
                // By an earlier run of the app.
                std::fs::write(&file, record.to_bytes(&file).unwrap()).unwrap();
                assert!(!is_open(&place.state, "a"));
            }
            at_save::NO_FLUSH.set(Some("a.json"));
            let mut reading = OpenOptions::new();
            let reading = reading.read(true).share_mode(1);
            let held = reading.open(&file).unwrap();
            assert!(!is_open(&place.state, "a") && !place.is_unfinished());
            drop(held);

            record.kept.push("a.txt".to_string());
            std::fs::write(&file, record.to_bytes(&file).unwrap()).unwrap();
            assert!(is_open(&place.state, "a"));
            assert!(is_of_another(&place.state, "a", &place.root).is_err());
            at_save::NO_FLUSH.set(None);
            assert!(!is_open(&place.state, "a"));
            at_save::NO_FLUSH.set(Some("a.json"));
            place.swap().recover(|| Ok(()), &|_| {}).unwrap();
            assert!(!place.has_rest() && !file.exists());
            at_save::NO_FLUSH.set(None);
        }
    }

    #[test]
    fn an_open_exchange_is_told_from_that_of_another_folder() {
        let place = Place::new();
        let other = place.root.with_file_name("copy");
        std::fs::create_dir(&other).unwrap();
        let is_of_another = |dir: &Path| is_of_another(&place.state, "a", dir).unwrap();
        assert!(!is_of_another(&other));
        with_list_ended(&place);
        assert!(!is_of_another(&place.root));
        assert!(is_of_another(&other), "nothing of it is there");
        let scratch = other.join(RESTORE_DIR);
        std::fs::create_dir(&scratch).unwrap();
        std::fs::write(scratch.join(MARK), Uuid::new_v4().to_string()).unwrap();
        assert!(is_of_another(&other), "it is of another exchange");
        // Something holds the record once it was read.
        let file = place.state.join(RECORDS).join("a.json");
        let held = Rc::new(Cell::new(None));
        let (of, holds) = (file.clone(), held.clone());
        AT_LOOK.set(Some(Box::new(move || {
            let alone = OpenOptions::new().read(true).share_mode(0).open(of);
            holds.set(Some(alone.unwrap()));
        })));
        assert!(is_of_another(&other), "it was read");
        assert!(held.take().is_some());
        place.swap().recover(|| Ok(()), &|_| {}).unwrap();
        assert!(!is_of_another(&other), "it is over");
    }

    #[test]
    fn a_list_that_may_not_be_back_on_the_disk_keeps_the_record_open() {
        let place = Place::new();
        let content = waiting(&place);
        with_list_ended(&place);
        at_save::NO_FLUSH.set(Some("a.next.json"));
        // Moved back at the first look, and only found so at the next.
        for _ in 0..2 {
            assert!(place.swap().recover(|| Ok(()), &|_| {}).is_err());
            assert_eq!(names_of(&content), ["a.next.json"]);
            assert!(is_open(&place.state, "a"));
        }
        at_save::NO_FLUSH.set(None);
        place.swap().recover(|| Ok(()), &|_| {}).unwrap();
        assert!(!place.has_rest());
        assert_eq!(names_of(&content), ["a.next.json"]);
    }

    #[test]
    fn a_record_says_that_a_list_is_moved_only_if_one_waits() {
        let place = Place::new();
        let record = with_list_ended(&place);
        assert_eq!(record["schema"], 1);
        assert!(record.get("list").is_none(), "{record}");
        place.swap().recover(|| Ok(()), &|_| {}).unwrap();
    }

    #[test]
    fn a_record_that_is_done_can_be_read_by_an_app_from_before() {
        let place = Place::new();
        waiting(&place);
        let mut record = with_list_ended(&place);
        let file = place.state.join(RECORDS).join("a.json");
        // Something of the exchange cannot be removed: the record stays.
        let stays = std::fs::File::options();
        let old = place.root.join(RESTORE_DIR).join(OLD).join("a.txt");
        let open = stays.clone().read(true).share_mode(1).open(old).unwrap();
        let read = Record::of(record.to_string().as_bytes()).unwrap();
        finish(&place.root, &file, read, Duration::ZERO).unwrap();
        record = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            (&record["schema"], &record["done"]),
            (&1.into(), &true.into())
        );
        assert!(record.get("list").is_none(), "{record}");
        drop(open);
    }

    #[test]
    fn a_list_whose_exchange_nobody_knows_is_removed_and_nothing_else() {
        let place = Place::new();
        let content = waiting(&place);
        let mark = Uuid::new_v4();
        let gone = [format!("a.{mark}{ASIDE}"), format!("b.c.{mark}{ASIDE}")];
        let stays = [
            "a.aside".to_string(),
            format!("a.{}{ASIDE}", mark.simple()),
            format!("a.{mark}.json"),
        ];
        for name in gone.iter().chain(&stays) {
            std::fs::write(content.join(name), "").unwrap();
        }
        // Nobody can read the record of this one.
        let unread = format!("d.{mark}{ASIDE}");
        std::fs::write(content.join(&unread), "").unwrap();
        std::fs::create_dir_all(place.state.join(RECORDS)).unwrap();
        std::fs::write(place.state.join(RECORDS).join("d.json"), "?").unwrap();
        forget_lists(&place.state);
        let mut left: Vec<String> = stays.into_iter().chain([unread]).collect();
        left.push("a.next.json".to_string());
        left.sort();
        assert_eq!(names_of(&content), left);
    }

    #[test]
    fn a_record_with_a_list_and_a_mark_that_is_no_name_is_not_read() {
        let place = Place::new();
        waiting(&place);
        let mut record = with_list_ended(&place);
        assert!(Record::of(record.to_string().as_bytes()).is_some());
        let mark = record["id"].as_str().unwrap().to_string();
        for bad in [
            format!("urn:uuid:{mark}"),
            mark.to_uppercase(),
            "../a".into(),
        ] {
            record["id"] = bad.into();
            assert!(Record::of(record.to_string().as_bytes()).is_none());
        }
        record["id"] = mark.into();
        record["schema"] = 2.into();
        assert!(Record::of(record.to_string().as_bytes()).is_none());
    }
}
