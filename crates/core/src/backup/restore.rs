//! Bringing a backup back into the folder of a server.
//!
//! That takes away what is there. So the backup is first unpacked beside it, in
//! `.mcsm-restore\new`, and read to its end, and what is there is backed up. Only
//! then the one is exchanged for the other, see [`crate::exchange`]: here it is
//! told what goes and what comes, and that nothing goes but what a backup holds.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::auto::to_ticks;
use super::full::Marked;
use super::live::POLL;
use super::moment::{Moment, reached};
use super::place::Home;
use super::service::{Backups, Job, Stage, Step, Tab};
use super::world::{
    LEVEL_FILES, LOCK_FILE, Seen, Walked, is_below, loads_programs, path_of, resolved, walk,
};
use super::{Auto, Cause, Contents, Entry, EntryKind};
use crate::catalog::Catalog;
use crate::config::{Properties, basic_entries, level_name, world_path};
use crate::content::{CARRIED, MAX_CARRIED};
use crate::core_change::worlds::{dimension_places, is_plain_old, never_tried, taken_into};
use crate::core_change::{Move, Verdict, Why, world_moves};
use crate::error::Instead;
use crate::exchange::{
    MAX_SETTINGS, PROPERTIES_FILE, Purpose, Recovered, Rewritten, Spot, Swap, SwapStep, Unit,
    again_while, in_place, is_own, is_there, last, name_of, patiently, purpose_of, read_whole,
    recorded, spot, unwritten,
};
use crate::files::handles::{Marks, failed, hold, is_link, marks_of_any, stamp_for_rename};
use crate::files::{RESTORE_DIR, runs_elsewhere};
use crate::install::launch_files;
use crate::model::{Server, ServerConfig, ServerKind};
use crate::packs::Leave;
use crate::paths::{is_file_name, is_stored_name};
use crate::run::record;
use crate::run::{RunState, can_start_in};
use crate::store::{Changing, MAX_CONFIG, SERVER_FILE, config_bytes};
use crate::{Error, Result};

const LEVEL_NAME: &str = "level-name";
const LEVEL_FILE: &str = "level.dat";
/// How often a server is told to stop before it is given up.
const STOPS: u32 = 5;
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

/// What was being done in the folder of a server when the app ended, and was
/// taken back at its next start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakenBack {
    /// A backup was being put back.
    Restore,
    /// The server was getting another core.
    CoreChange,
    /// The modpack of the server was being updated, or that was being taken
    /// back.
    PackChange,
}

/// Whether a backup of the game version `backup_game` is from a later one than
/// `now_game`, so that its world may not open. `false` if that cannot be told.
pub fn is_newer(backup_game: &str, now_game: &str, catalog: &Catalog) -> bool {
    // The newest first.
    let versions = catalog.versions(ServerKind::Vanilla, None).items;
    let place = |game: &str| versions.iter().position(|version| version.id == game);
    matches!((place(backup_game), place(now_game)), (Some(backup), Some(now)) if backup < now)
}

/// Whether a server that is on may be stopped for a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MayStop {
    No,
    /// Whichever run it has when its turn comes.
    Any,
    /// Only this run, which the user was shown: with another one the job is
    /// [`Error::RunSince`], and nothing is stopped.
    Run(u64),
}

impl From<bool> for MayStop {
    fn from(may: bool) -> MayStop {
        if may { MayStop::Any } else { MayStop::No }
    }
}

/// Puts a backup back, see [`Backups::restore`]. The caller has the turn of the
/// server and that of copying.
pub(crate) fn restore(
    this: &Backups,
    job: &Job,
    id: &str,
    asked: Asked,
    leave: &Leave,
) -> Result<()> {
    let Asked {
        tab, backup, what, ..
    } = asked;
    if (tab, what) == (Tab::Auto, What::Whole) {
        return Err(Error::BadValue {
            key: "what".to_string(),
            reason: "an automatic backup holds only worlds",
        });
    }
    // Without a name for its record nothing is exchanged.
    if !is_file_name(id) {
        return Err(Error::BadName(id.to_string()));
    }
    // A server without a backup folder has no backup, and none is made for this.
    if this.ctx.plans.get(id)?.backup.dir.is_none() {
        return Err(Error::UnknownBackup(backup.to_string()));
    }
    // Before the server is stopped for it: for one that is not there none is.
    // What it holds is read when it is unpacked.
    let home = this.home(id)?;
    let contents = match tab {
        Tab::Auto => home.auto_contents(backup)?,
        Tab::Manual => home.full_contents(backup)?,
    };
    asked.is_the_one(&*contents)?;
    // Nor is it stopped for worlds that the kind it has now never takes.
    if what == What::World {
        let now = this
            .ctx
            .store
            .with_server(id, |server| Ok(server.config.kind))?;
        if kinds_refuse(&*contents, now) {
            return Err(other_kind(this, id, tab));
        }
    }
    drop(contents);
    // Nor is it stopped if what waits for the next start was asked of the files
    // that go, unless the user gave that up. Whoever takes an update of the
    // modpack back has seen to that.
    let contents = &this.ctx.contents;
    let of_pack = asked.of_core.as_ref().is_some_and(|of_core| of_core.pack);
    let (_unchanged, list_goes) = match of_pack {
        true => (None, true),
        false => {
            let (alone, goes) =
                contents.hold_for_restore(id, what == What::World, leave.gives_up.as_ref())?;
            (Some(alone), goes)
        }
    };
    // All of the folder is another's once this is done, and so is what is
    // noted of its contents, which the backup holds. A change that is taken
    // back sees to that itself.
    let whole = (tab, what) == (Tab::Manual, What::Whole) && asked.of_core.is_none();
    // Before the server is stopped: a backup is put back whatever is noted
    // of the core, but not past a note that would offer an older way back.
    crate::core_change::settle_or_drop(this, id, whole)?;
    // The way back that was chosen may have gone with what was settled.
    if let Some(of_core) = &asked.of_core {
        (of_core.chosen)()?;
    }
    let _kept = stopped(this, job, id, leave.may_stop)?;
    job.stage(Stage::Waiting);
    // From before it is looked at what goes until all is over nobody writes
    // into the folder for the user: what is written then would be in neither
    // backup, or would keep this from being taken back.
    let _alone = this.ctx.store.reserve_exchange(id, || job.check())?;
    // Nor does the app, for a run that is over.
    this.supervisor.settle_record(id)?;
    // What was asked of its contents before was asked of other files.
    if !of_pack {
        contents.is_exchanged(id);
    }
    let unfinished = || Error::RestoreUnfinished(id.to_string());
    // Not over one that was broken off: what that put aside would be lost.
    let (_, kept) = recover_one(this, id).map_err(|error| {
        tracing::warn!(server = %id, kind = error.kind(), "cannot take back what was broken off");
        unfinished()
    })?;
    // Nobody is told here: whoever asked for this one hears of this one.
    if !kept.is_empty() {
        let kept_beside = kept.len();
        tracing::info!(server = %id, kept_beside, "took back what was broken off before another is put back");
    }
    // Once more for what was taken back just now: the next exchange takes
    // away what tells how that ended.
    crate::core_change::settle_or_drop(this, id, whole)?;
    // Not over what is done of it and cannot be noted.
    if list_goes {
        contents.end_begun(this, id)?;
    }
    this.ctx.store.with_server(id, |server| {
        refuse_running(this, server)?;
        let root = resolved(&server.dir)?;
        let swap = swap_in(this, id, &root);
        let begun = swap.new_folder(asked.purpose())?;
        let prepared = prepared(this, job, &home, server, &root, begun.folder(), &asked);
        let prepared = prepared.and_then(|(units, files, held, carried)| {
            match &asked.of_core {
                Some(of_core) => (of_core.begun)(begun.mark())?,
                // What the backup says of the contents, to be noted once
                // it has come: on the disk before the first file is moved.
                None if whole => {
                    contents.note_restored(id, begun.mark(), carried.as_deref())?;
                }
                None => {}
            }
            reached(Moment::Unrecorded);
            Ok((units, files, held))
        });
        let (units, files, held) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                // Nothing of the server was touched.
                begun.discard();
                return Err(error);
            }
        };
        // Nothing goes that is not as the backup of just now has it.
        let limit = this.options.held_limit;
        let may_go = |from: &Path, at: &str| unchanged(from, &root, at, &held, limit);
        let on_step = |step| match step {
            SwapStep::Tidying => job.stage(Stage::Tidying),
            step => told(this, step),
        };
        // What waits was asked of what goes.
        let begun = match list_goes {
            true => begun.with_list(),
            false => begun,
        };
        let begun = begun.unless(|| job.last_look());
        let done = begun.run(units, files, &may_go, &on_step);
        if list_goes {
            contents.look_anew(id);
        }
        if done.is_ok() && asked.what == What::Whole {
            this.supervisor.forget_record(id);
        }
        done
    })
}

/// What is exchanged in the folder `root` of the server `id`.
pub(crate) fn swap_in<'a>(this: &'a Backups, id: &'a str, root: &'a Path) -> Swap<'a> {
    Swap {
        state: &this.ctx.paths.state,
        id,
        root,
        held_limit: this.options.held_limit,
    }
}

/// Tells whoever watches the steps of the backups of one of an exchange.
pub(crate) fn told(this: &Backups, step: SwapStep) {
    match step {
        SwapStep::Unit => (this.options.on_step)(Step::Swapping),
        SwapStep::Moving => (this.options.on_step)(Step::Moving),
        SwapStep::Swapping | SwapStep::Tidying => {}
    }
}

/// Takes back what an earlier run of the app was exchanging when it ended, see
/// [`Backups::recover_telling`].
pub(super) fn recover(this: &Backups) -> Vec<(String, TakenBack, Result<Vec<String>>)> {
    let mut ids = recorded(&this.ctx.paths.state);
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
    // Of an exchange that is over, whoever ended it.
    crate::exchange::forget_lists(&this.ctx.paths.state);
    let mut told = Vec::new();
    for id in ids {
        // The folder of one that is not listed any more is not known.
        if this.ctx.store.dir(&id).is_none() {
            continue;
        }
        // Asked first: what tells it may be gone once it is taken back.
        let what = match purpose_of(&this.ctx.paths.state, &id) {
            // A change of contents that cannot be taken back is told as a
            // backup is: the folder is between two states in the same way.
            Purpose::Restore | Purpose::Content => TakenBack::Restore,
            Purpose::Core => TakenBack::CoreChange,
            Purpose::Pack => TakenBack::PackChange,
        };
        match recover_one(this, &id) {
            // Also if only what was unpacked was left, as it was told before.
            Ok((
                Recovered::Tidied(Purpose::Restore) | Recovered::TakenBack(Purpose::Restore),
                kept,
            )) => {
                let kept_beside = kept.len();
                tracing::info!(server = %id, kept_beside, "took back a backup that was put back in part");
                told.push((id, TakenBack::Restore, Ok(kept)));
            }
            Ok((Recovered::TakenBack(Purpose::Core), kept)) => {
                let kept_beside = kept.len();
                tracing::info!(server = %id, kept_beside, "took back a change of the core that was not finished");
                told.push((id, TakenBack::CoreChange, Ok(kept)));
            }
            Ok((Recovered::TakenBack(Purpose::Pack), kept)) => {
                tracing::info!(server = %id, "took back a change of the modpack that was not finished");
                told.push((id, TakenBack::PackChange, Ok(kept)));
            }
            // Nothing of the server had been touched for it, and the user was
            // told then that it failed, if the app lived to tell.
            Ok((Recovered::Tidied(Purpose::Core | Purpose::Pack), _)) => {
                tracing::info!(server = %id, "removed what was put together for another core");
            }
            // What was to change waits as it did, and is changed before the
            // next start of the server: nobody need be told.
            Ok((
                Recovered::Tidied(Purpose::Content) | Recovered::TakenBack(Purpose::Content),
                _,
            )) => {
                tracing::info!(server = %id, "took back a change of contents that was not finished");
            }
            Ok((Recovered::Nothing, _)) => {}
            Err(error) => {
                tracing::warn!(server = %id, kind = error.kind(), "cannot take back what was broken off");
                told.push((id, what, Err(error)));
            }
        }
    }
    // What is noted of the cores says what came of it, also where nothing
    // was left to take back.
    crate::core_change::settle_all(this);
    told
}

/// Makes the folder of a server whole again, by the record and by what
/// `.mcsm-restore` says of itself, and tells what that took and what it kept
/// beside.
pub(crate) fn recover_one(this: &Backups, id: &str) -> Result<(Recovered, Vec<String>)> {
    // What cannot be the name of a record has none.
    if !is_file_name(id) {
        return Ok((Recovered::Nothing, Vec::new()));
    }
    this.ctx.store.with_server(id, |server| {
        let root = resolved(&server.dir)?;
        let may_move = || {
            // Neither started nor removed while its folder is put together.
            let kept = this.ctx.store.reserve_mending(id)?;
            if kept.running {
                return Err(Error::AlreadyRunning(id.to_string()));
            }
            refuse_running(this, server)?;
            Ok(kept)
        };
        swap_in(this, id, &root).recover_naming(may_move, &|step| told(this, step))
    })
}

/// Nothing is moved in the folder of a server that runs, whoever started it.
pub(crate) fn refuse_running(this: &Backups, server: &Server) -> Result<()> {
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
/// from being started. With leave for one run only, another is [`Error::RunSince`].
pub(crate) fn stopped<'a>(
    this: &'a Backups,
    job: &Job,
    id: &str,
    may_stop: MayStop,
) -> Result<Changing<'a>> {
    for _ in 0..STOPS {
        job.check()?;
        let now = this.supervisor.state(id).borrow().clone();
        match now.state {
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
        if may_stop == MayStop::No {
            break;
        }
        // Another run than the user was shown is not stopped.
        let another = || Error::RunSince(id.to_string());
        if let MayStop::Run(may) = may_stop
            && now.run.is_some_and(|run| run != may)
        {
            return Err(another());
        }
        job.stage(Stage::Stopping);
        let run = now
            .run
            .filter(|_| !matches!(now.state, RunState::Stopping { .. }));
        // One that someone else stops is theirs.
        if let Some(run) = run {
            job.stops(this.stops_for_itself(id, run));
        }
        // It can have changed since it was looked at, also to being off.
        let of = match may_stop {
            MayStop::Run(run) => Some(run),
            _ => None,
        };
        let stop = this.supervisor.stop_of(id, of, || job.told_to_stop());
        let stop = job.cancel.run_until_cancelled(stop);
        let stop = tokio::runtime::Handle::current().block_on(stop);
        if !stop.ok_or(Error::Cancelled)? {
            return Err(another());
        }
        std::thread::sleep(POLL);
    }
    Err(Error::AlreadyRunning(id.to_string()))
}

/// Which backup is asked for, and how much of it.
pub(crate) struct Asked<'a> {
    pub(crate) tab: Tab,
    pub(crate) backup: &'a str,
    /// [`Chosen::stamp`](super::Chosen::stamp).
    pub(crate) stamp: Option<&'a str>,
    pub(crate) what: What,
    /// It is put back to take a change of the core back.
    pub(crate) of_core: Option<OfCore<'a>>,
}

/// What putting a backup back does when it takes back a change of the core.
pub(crate) struct OfCore<'a> {
    /// Which backup it has to be, see [`mark_of`]: another one under its name
    /// is [`Error::UnknownBackup`], and nothing is put back.
    pub(crate) mark: &'a str,
    /// Told which exchange it is right before that begins, when nothing of
    /// the server is moved yet. If it fails nothing is.
    pub(crate) begun: &'a dyn Fn(&str) -> Result<()>,
    /// The change that is taken back is an update of the modpack.
    pub(crate) pack: bool,
    /// Asked before anything is stopped: fails if the way back is not the
    /// one that was chosen any more.
    pub(crate) chosen: &'a dyn Fn() -> Result<()>,
}

impl Asked<'_> {
    /// What the exchange is for, which whoever finds it broken off is told.
    fn purpose(&self) -> Purpose {
        match &self.of_core {
            Some(of_core) if of_core.pack => Purpose::Pack,
            Some(_) => Purpose::Core,
            None => Purpose::Restore,
        }
    }

    /// Fails unless the backup that was opened is the one that is meant.
    fn is_the_one(&self, contents: &dyn Contents) -> Result<()> {
        let is_other = self.stamp.is_some_and(|stamp| stamp != contents.stamp())
            || (self.of_core.as_ref()).is_some_and(|of_core| mark_of(contents) != of_core.mark);
        match is_other {
            true => Err(Error::UnknownBackup(self.backup.to_string())),
            false => Ok(()),
        }
    }
}

/// Tells one backup from another by what it holds: every file and folder with
/// its size and the time it was written, and where its worlds are. Two that
/// say the same of all of that are put back to the same.
pub(crate) fn mark_of(contents: &dyn Contents) -> String {
    let mut hash = Sha256::new();
    let mut add = |text: &str| {
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text.as_bytes());
    };
    add(contents.level_name());
    for world in contents.worlds() {
        add(world);
    }
    for entry in contents.entries() {
        add(&entry.path);
        let said = match entry.kind {
            EntryKind::File { size, modified } => {
                let since = modified.duration_since(SystemTime::UNIX_EPOCH);
                format!("{size} {}", since.unwrap_or_default().as_nanos())
            }
            EntryKind::Dir => String::new(),
        };
        add(&said);
    }
    let hash = hash.finalize();
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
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
    /// The kind of server it is of, if it says.
    kind: Option<ServerKind>,
    /// What it holds of what the app noted of the contents, when the whole
    /// server goes back: as anyone could have written it.
    carried: Option<Vec<u8>>,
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
/// its marks, as far as they are known, of a folder nothing.
pub(crate) type Held = HashMap<String, Option<Marks>>;

/// `marked` is what is known of the files beside `contents`, which may not say it.
pub(crate) fn held_in(contents: &dyn Contents, marked: &Marked) -> Held {
    let held = contents.entries().iter().enumerate().map(|(at, entry)| {
        let file = match entry.kind {
            EntryKind::File { size, modified } => {
                let read = marked.get(&entry.path);
                let noted = read.map(|read| (read.number, read.changed));
                let (number, changed) = noted.unwrap_or_else(|| contents.noted(at));
                Some(Marks {
                    size,
                    modified: to_ticks(modified),
                    number,
                    changed,
                })
            }
            EntryKind::Dir => None,
        };
        (entry.path.clone(), file)
    });
    held.collect()
}

/// Which marks of a file count beside its size and its time.
#[derive(Clone, Copy)]
struct Counts {
    number: bool,
    changed: bool,
}

/// Whether a file that is as `now` tells is what the backup `held`. Where the drive of
/// one of them says that it does not know all marks, its size and its time have to do.
fn is_held(held: Marks, now: Marks, counts: Counts) -> bool {
    let knows = |marks: Marks| marks.number != 0 && marks.changed != 0;
    (held.size, held.modified) == (now.size, now.modified)
        && (!knows(held)
            || !knows(now)
            || (!counts.number || held.number == now.number)
                && (!counts.changed || held.changed == now.changed))
}

/// Fails unless all that is at the place `at`, which is about to go, is what the
/// backup holds of it: nothing new, nothing gone, and every file with the marks it
/// has there. Only the lock of the game, which says nothing and is
/// right beside the `level.dat` of a world, may go without being in it. It is
/// looked at in `from`: the folder of the server `root`, or where it was put
/// aside. What cannot be looked at is tried again until `limit`.
pub(crate) fn unchanged(
    from: &Path,
    root: &Path,
    at: &str,
    held: &Held,
    limit: Duration,
) -> Result<()> {
    let changed = |at: &str| Error::ChangedOnDisk(path_of(root, at));
    let is_aside = from != root;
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
    // Some volumes give another number to what is moved.
    let keeps_number = match is_aside {
        true => again_while(|_| true, limit, || stamp_for_rename(&place))?.1,
        false => true,
    };
    for (path, _) in &walked.files {
        // A folder can have a file as it was before, so the file itself is asked.
        let file = path_of(root, path);
        // That it cannot be told now says nothing of the drive.
        let now = again_while(
            |_| true,
            limit,
            || match marks_of_any(&file) {
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                now => now.map_err(|error| failed(&file, error)),
            },
        )?;
        let kept = held.get(path).copied().flatten().zip(now);
        let counts = Counts {
            number: keeps_number,
            // The moving is a change of what is moved, and not of what is in that.
            changed: !(is_aside && path == at),
        };
        if !kept.is_some_and(|(kept, now)| is_held(kept, now, counts)) {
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
/// passed over: one that it does not hold, right beside a file `level.dat` or
/// `level.dat_old` that it holds. A folder of such a name is none.
fn is_game_lock(at: &str, held: &Held) -> bool {
    let (folder, name) = at.rsplit_once('/').unwrap_or(("", at));
    let is_level = |path: &String| {
        let (of, name) = path.rsplit_once('/').unwrap_or(("", path));
        of == folder
            && LEVEL_FILES
                .iter()
                .any(|level| name.eq_ignore_ascii_case(level))
    };
    let mut files = held.iter().filter(|(_, file)| file.is_some());
    name.eq_ignore_ascii_case(LOCK_FILE)
        && !held.contains_key(at)
        && files.any(|(path, _)| is_level(path))
}

/// What is exchanged, what the backup of what is there holds, and what the
/// backup that is put back holds of what the app noted of the contents.
type Prepared = (Vec<Unit>, Vec<Rewritten>, Held, Option<Vec<u8>>);

/// Unpacks the backup into `.mcsm-restore`, which was just made, backs up what is
/// there and tells what is to be exchanged, and what the backup of what is there
/// holds. Nothing of the server is changed.
fn prepared(
    this: &Backups,
    job: &Job,
    home: &Home,
    server: &Server,
    root: &Path,
    new: &Path,
    asked: &Asked,
) -> Result<Prepared> {
    let id = &server.config.id;
    let scratch = root.join(RESTORE_DIR);
    job.stage(Stage::Copying);
    let coming = {
        // So that they stay the folders that were made.
        let _held = (hold(&scratch)?, hold(new)?);
        let mut contents = match asked.tab {
            Tab::Auto => home.auto_contents(asked.backup)?,
            Tab::Manual => home.full_contents(asked.backup)?,
        };
        // On the one that is unpacked from: it is opened once.
        asked.is_the_one(&*contents)?;
        let coming = unpack(&mut *contents, asked.what, new, job)?;
        if asked.what == What::World && !moved_for_kind(this, server, new, &coming)? {
            return Err(other_kind(this, id, asked.tab));
        }
        coming
    };
    if let Some(config) = &coming.config {
        check_config(config, &server.dir, new)?;
    }
    let whole = || {
        let (made, marked) = this.whole_now(job, id, Cause::BeforeRestore, "")?;
        let contents = home.full_contents(&made.info.id)?;
        Ok((Kept::All, held_in(&*contents, &marked)))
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
                match this.auto_now(job, id, Cause::BeforeRestore, true) {
                    Ok(Auto::Made(made)) => {
                        let contents = home.auto_contents(&made.id)?;
                        // Only what was just read back tells what may go.
                        if contents.stamp() != made.stamp {
                            return Err(Error::UnknownBackup(made.id));
                        }
                        (
                            Kept::Worlds(contents.worlds().to_vec()),
                            held_in(&*contents, &Marked::new()),
                        )
                    }
                    Ok(Auto::Nobody) => return Err(Error::NoWorld),
                    // The world that the settings name is gone or empty, or is
                    // none, and the others are still not to be lost.
                    Err(Error::NoWorld | Error::WorldLoadsPrograms(_)) => whole()?,
                    Err(error) => return Err(error),
                }
            };
            (kept, held, now)
        }
    };
    let units = plan(root, new, asked.what, &coming, &going, &kept)?;
    if asked.what == What::World && side_stays(server, root, new, &coming, &units)? {
        return Err(other_kind(this, id, asked.tab));
    }
    // What goes is deleted in the end: all of it has to be in that backup as it is.
    for unit in units.iter().filter(|unit| unit.was_there) {
        unchanged(root, root, &unit.at, &held, this.options.held_limit)?;
    }
    let files = match asked.what {
        What::World => level_named(root, &coming.level_name, &server.config.game)?,
        What::Whole => merged(server, root, coming.config.as_ref())?,
    };
    Ok((units, files.into_iter().collect(), held, coming.carried))
}

/// Moves the worlds that were unpacked into `new` to where the kind of server
/// that is there now looks for them, if the backup is of another kind: without
/// its core the server would not find the Nether and the End of the backup and
/// would make them anew, which looks like a lost world. The one table of
/// [`world_moves`] says what goes where, by the version in the `level.dat`
/// that was unpacked.
///
/// `false` where it says that the kind cannot take such a world, or something
/// of the backup lies where something has to go: nothing of the server is
/// touched then. A backup that does not say its kind is put back as it is.
fn moved_for_kind(this: &Backups, server: &Server, new: &Path, coming: &Coming) -> Result<bool> {
    let now = server.config.kind;
    let Some(then) = coming.kind.filter(|then| *then != now) else {
        return Ok(true);
    };
    let versions = this.ctx.catalog.versions(ServerKind::Vanilla, None).items;
    let level = &coming.level_name;
    match world_moves(new, level, then, now, &versions)? {
        Verdict::Fine => Ok(true),
        Verdict::Moves(moves) => move_in_new(new, moves, this.options.held_limit),
        // Nothing to move is nothing to refuse, whoever tried the two kinds.
        Verdict::Refused(Why::NotTried) => is_plain_old(new, level, &versions),
        Verdict::Refused(_) => Ok(false),
    }
}

/// Makes `moves` in what was unpacked into `new`, each as patiently as
/// anything is moved in the folder of a server: a virus scanner looks into
/// what has just appeared. `false` if something lies where one has to go.
fn move_in_new(new: &Path, moves: Vec<Move>, limit: Duration) -> Result<bool> {
    let mut made = HashSet::new();
    for Move { from, to, over } in moves {
        if let Some((folder, _)) = to.rsplit_once('/') {
            make_folders(new, folder, &mut made)?;
        }
        let (from, to) = (path_of(new, &from), path_of(new, &to));
        // One that goes over another takes its place in one step. What it
        // replaces here is a copy: the backup holds it still.
        if !over && to.symlink_metadata().is_ok() {
            return Ok(false);
        }
        let renamed = || std::fs::rename(&from, &to).map_err(|error| failed(&from, error));
        patiently(limit, renamed)?;
        // Nothing is written down yet: an end here leaves what is tidied
        // away at the next start, as while it was unpacked.
        reached(Moment::Unpacked);
    }
    Ok(true)
}

/// Whether the kind of server that is there `now` never takes the worlds that
/// the backup holds, whatever they are: nobody tried the two kinds, and it has
/// a Nether or an End, which each kind keeps at its own place. Told by what
/// the backup lists, before anything is unpacked or the server is stopped.
fn kinds_refuse(contents: &dyn Contents, now: ServerKind) -> bool {
    let Some(then) = contents.kind().filter(|then| *then != now) else {
        return false;
    };
    let Some(world) = world_path(contents.level_name()) else {
        return false;
    };
    // In small letters, as Windows takes both spellings for one. Only a
    // folder is a Nether or an End, whatever a file is called. The list of
    // worlds is not asked: one that is behind its files would have the Nether
    // of now go with none in its place, and to refuse once too often loses
    // nothing.
    let places = dimension_places(&world);
    let holds = |entry: &Entry| {
        let path = entry.path.to_lowercase();
        let is_in = |place: &String| match path.strip_prefix(&place.to_lowercase()) {
            Some("") => entry.kind == EntryKind::Dir,
            Some(rest) => rest.starts_with('/'),
            None => false,
        };
        places.iter().any(is_in)
    };
    never_tried(then, now) && contents.entries().iter().any(holds)
}

/// Whether a folder beside the world stays in the server folder `root` once
/// `units` are exchanged, while what was unpacked into `new` has that
/// dimension in the world: a server that keeps the Nether and the End beside
/// the world takes them out of it only into folders that it can make, and
/// begins them anew otherwise, which looks like a lost world. Such a folder
/// stays where a link is in it, or where it is no world of the server.
fn side_stays(
    server: &Server,
    root: &Path,
    new: &Path,
    coming: &Coming,
    units: &[Unit],
) -> Result<bool> {
    let Some(world) = world_path(&coming.level_name) else {
        return Ok(false);
    };
    for (beside, in_world) in taken_into(server.config.kind, &world) {
        let comes = spot(new, &in_world)?.is_there && !spot(new, &beside)?.is_there;
        // It goes itself, or with a folder that it is in.
        let goes = |unit: &Unit| {
            unit.was_there && is_below(&beside.to_lowercase(), &unit.at.to_lowercase())
        };
        if comes && spot(root, &beside)?.is_there && !units.iter().any(goes) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// That the worlds of a backup do not go back alone, with what helps: all of
/// the server from a whole backup; for an automatic one, which holds only
/// worlds, taking back the change of the core since, or else exporting.
fn other_kind(this: &Backups, id: &str, tab: Tab) -> Error {
    Error::WorldOfOtherKind(match tab {
        Tab::Manual => Instead::Whole,
        // Only a way back whose backup is there.
        Tab::Auto if this.undo_of_core(id).is_some_and(|undo| undo.reachable) => Instead::UndoFirst,
        Tab::Auto => Instead::Export,
    })
}

/// Unpacks into `new` what is to be put back, each file read to its end, which
/// tells whether it is what was stored. Every file is on the disk when this
/// returns.
fn unpack(contents: &mut dyn Contents, what: What, new: &Path, job: &Job) -> Result<Coming> {
    let entries = contents.entries().to_vec();
    // A backup can come from anyone. A folder the server loads programs from is
    // left out: the worlds go back without it. Not so the world the server is to
    // open, without which there would be none.
    let is_world = |world: &&String| !loads_programs(world);
    let worlds: Vec<String> = contents.worlds().iter().filter(is_world).cloned().collect();
    if what == What::World && loads_programs(contents.level_name()) {
        return Err(Error::WorldLoadsPrograms(contents.level_name().to_string()));
    }
    // What the app noted of the contents is no file of the server, where
    // the backup says that it holds that.
    let carries = contents.carries();
    let is_wanted = |path: &str| match what {
        What::World => worlds.iter().any(|world| is_below(path, world)),
        What::Whole => !is_own(path) && !(carries && path == CARRIED),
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
    let mut carried = None;
    let mut folders = HashSet::new();
    for (number, entry) in entries.iter().enumerate() {
        job.check()?;
        // Neither is unpacked, and neither is read if it is too long.
        let mut read = |limit: u64| -> Result<Option<Vec<u8>>> {
            let mut bytes = Vec::new();
            let fits = what == What::Whole && size(entry) <= limit;
            let is_file = matches!(entry.kind, EntryKind::File { .. });
            if fits && is_file {
                contents.copy(number, &mut bytes)?;
            }
            Ok((fits && is_file).then_some(bytes))
        };
        if entry.path.eq_ignore_ascii_case(SERVER_FILE) {
            config = read(MAX_CONFIG)?.and_then(|bytes| serde_json::from_slice(&bytes).ok());
        }
        if carries && entry.path == CARRIED {
            carried = read(MAX_CARRIED)?;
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
        kind: contents.kind(),
        carried,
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
fn level_named(root: &Path, level: &str, game: &str) -> Result<Option<Rewritten>> {
    // Both from one reading: what is written anew is what was there but for
    // the name of the world.
    let before = read_whole(&root.join(PROPERTIES_FILE), MAX_SETTINGS)?;
    let mut settings = match &before {
        Some(bytes) => Properties::parse(bytes),
        None => Properties::parse(&basic_entries(Some(game))),
    };
    if world_path(level_name(&settings)).as_deref() == Some(level) {
        return Ok(None);
    }
    settings.set(LEVEL_NAME, level);
    Ok(Some(Rewritten {
        name: PROPERTIES_FILE.to_string(),
        before,
        after: settings.to_bytes(),
    }))
}

/// The names in a folder, each of which has to be one that can be written down.
fn names_in(folder: &Path) -> Result<Vec<String>> {
    let unread = |error| failed(folder, error);
    let mut names = Vec::new();
    for entry in std::fs::read_dir(folder).map_err(unread)? {
        let name = entry.map_err(unread)?.file_name();
        let name = name.into_string().ok().filter(|name| is_stored_name(name));
        names.push(name.ok_or_else(|| Error::NameUnkept(name_of(folder)))?);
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
                let place = spot(root, world).map_err(world_link)?;
                // By the name the folder has on the disk.
                if loads_programs(&place.at) {
                    return Err(Error::WorldLoadsPrograms(place.at));
                }
                places.push(place);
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

    // What no backup holds and none takes away: the links that are there now, the
    // record of the performance, and the files the backup went without.
    let folders = places.iter().filter(|place| place.is_there);
    let folders = folders.filter(|place| {
        let found = std::fs::symlink_metadata(path_of(root, &place.at));
        found.is_ok_and(|found| found.is_dir() && !is_link(&found))
    });
    let folders: Vec<String> = folders.map(|place| place.at.clone()).collect();
    let mut stays = walk(root, &folders)?.links;
    // The record of the performance is the app's, and in no backup.
    let records = record::there(root);
    stays.extend(records.iter().cloned());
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
        let comes = comes.is_there.then_some(comes.at);
        let unit = Unit::new(place.at, place.is_there, comes.as_deref());
        exchanged(root, new, unit, &stays, &records, &mut units)?;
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

/// Adds `unit` to `units` if nothing in it has to stay. Otherwise it stays itself,
/// and what else is in it is exchanged name by name.
fn exchanged(
    root: &Path,
    new: &Path,
    unit: Unit,
    stays: &[String],
    records: &[String],
    units: &mut Vec<Unit>,
) -> Result<()> {
    if !unit.was_there && unit.comes.is_none() {
        return Ok(());
    }
    // A record stays, whatever the backup has under its name.
    if records.contains(&unit.at) {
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
        let comes = comes.filter(|comes| comes.is_there).map(|comes| comes.at);
        let at = format!("{}/{name}", unit.at);
        within.push(Unit::new(at, true, comes.as_deref()));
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
                let comes = format!("{comes}/{name}");
                within.push(Unit::new(there.at, false, Some(&comes)));
            }
        }
    }
    within.sort_by(|a, b| a.at.cmp(&b.at));
    within
        .into_iter()
        .try_for_each(|unit| exchanged(root, new, unit, stays, records, units))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::handles::marks_at;
    use crate::files::handles::testing::{fail_marks, number_anew};

    #[test]
    fn what_was_unpacked_is_moved_as_patiently_as_all_else() {
        use std::os::windows::fs::OpenOptionsExt;
        let new = tempfile::tempdir().unwrap();
        let region = new.path().join("world_nether/DIM-1/region");
        std::fs::create_dir_all(&region).unwrap();
        std::fs::create_dir_all(new.path().join("world")).unwrap();
        std::fs::write(region.join("r.0.0.mca"), "nether").unwrap();
        let moves = || {
            vec![Move {
                from: "world_nether/DIM-1".to_string(),
                to: "world/DIM-1".to_string(),
                over: false,
            }]
        };
        // A virus scanner has a file of it open for a moment: Windows renames
        // no folder with an open file in it.
        let mut held = OpenOptions::new();
        let held = held.read(true).share_mode(0);
        let held = held.open(region.join("r.0.0.mca")).unwrap();
        let at_once = move_in_new(new.path(), moves(), Duration::ZERO);
        assert!(at_once.is_err(), "{at_once:?}");
        let looking = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        assert!(move_in_new(new.path(), moves(), Duration::from_secs(5)).unwrap());
        looking.join().unwrap();
        assert!(new.path().join("world/DIM-1/region/r.0.0.mca").is_file());
    }

    #[test]
    fn a_drive_that_does_not_know_all_marks_has_size_and_time_compared() {
        let marks = |modified, number, changed| Marks {
            size: 1,
            modified,
            number,
            changed,
        };
        let held = marks(1, 2, 3);
        let counts = |number, changed| Counts { number, changed };
        let all = counts(true, true);
        assert!(is_held(held, held, all));
        assert!(!is_held(held, marks(1, 2, 4), all) && !is_held(held, marks(1, 4, 3), all));
        // Moved itself: only the time of the last change is another then.
        let moved = counts(true, false);
        assert!(is_held(held, marks(1, 2, 4), moved) && !is_held(held, marks(1, 4, 3), moved));
        for unknown in [marks(1, 0, 0), marks(1, 4, 0), marks(1, 0, 4)] {
            assert!(is_held(held, unknown, all) && is_held(unknown, held, all));
        }
        assert!(!is_held(held, marks(2, 0, 0), all) && !is_held(marks(2, 0, 0), held, all));
    }

    /// The file `a.dat` in the folder, and its marks.
    fn one_file(root: &Path) -> (std::path::PathBuf, Marks) {
        let file = root.join("a.dat");
        std::fs::write(&file, "one").unwrap();
        let marks = marks_at(&file).unwrap().unwrap();
        (file, marks)
    }

    fn holding(marks: Marks) -> Held {
        Held::from([("a.dat".to_string(), Some(marks))])
    }

    /// That something cannot be asked says nothing of the drive.
    #[test]
    fn marks_that_cannot_be_asked_now_are_asked_again_and_then_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (file, marks) = one_file(root);
        // Another file, as far as is known, but with the same size and time.
        let other = holding(Marks {
            number: marks.number + 1,
            ..marks
        });
        let held = holding(marks);
        let limit = Duration::from_secs(5);
        let look = |held: &Held, limit| unchanged(root, root, "a.dat", held, limit);
        for code in [32, 5, 1117, 23] {
            fail_marks(&file, code, 2);
            look(&held, limit).unwrap();
            fail_marks(&file, code, 1);
            assert!(matches!(look(&other, limit), Err(Error::ChangedOnDisk(_))));
            fail_marks(&file, code, 1);
            let failed = look(&held, Duration::ZERO);
            let is_told = match &failed {
                Err(Error::InUse { .. }) => code == 32,
                Err(Error::Io { source, .. }) => source.raw_os_error() == Some(code),
                _ => false,
            };
            assert!(is_told, "{code}: {failed:?}");
        }
        look(&held, Duration::ZERO).unwrap();
        // It went between two looks.
        fail_marks(&file, 2, 1);
        let gone = look(&held, Duration::ZERO);
        assert!(matches!(gone, Err(Error::ChangedOnDisk(_))), "{gone:?}");
    }

    /// Whatever a link leads to, and also if that has the size and the time.
    #[test]
    fn a_link_or_a_folder_in_the_place_of_a_file_is_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("server");
        let target = dir.path().join("elsewhere");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&target).unwrap();
        let place = root.join("a.dat");
        let of = |path: &Path| {
            let meta = std::fs::metadata(path).unwrap();
            holding(Marks {
                size: meta.len(),
                modified: meta.last_write_time(),
                number: 1,
                changed: 1,
            })
        };
        let look = |held: &Held| unchanged(&root, &root, "a.dat", held, Duration::ZERO);
        std::fs::create_dir(&place).unwrap();
        let folder = look(&of(&place));
        assert!(matches!(folder, Err(Error::ChangedOnDisk(_))), "{folder:?}");
        std::fs::remove_dir(&place).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&place, &target])
            .output();
        assert!(made.unwrap().status.success());
        let link = look(&of(&target));
        assert!(matches!(link, Err(Error::ChangedOnDisk(_))), "{link:?}");
        std::fs::remove_dir(&place).unwrap();
        // Not everybody may make a link to a file.
        let file = target.join("file");
        std::fs::write(&file, "").unwrap();
        if std::os::windows::fs::symlink_file(&file, &place).is_ok() {
            let itself = std::fs::symlink_metadata(&place).unwrap();
            let unknown = holding(Marks {
                size: itself.len(),
                modified: itself.last_write_time(),
                number: 0,
                changed: 0,
            });
            let link = look(&unknown);
            assert!(matches!(link, Err(Error::ChangedOnDisk(_))), "{link:?}");
        }
    }

    /// As the exchange itself knows by what it can tell a thing that it moved.
    #[test]
    fn the_number_of_a_moved_file_counts_only_where_it_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (root, old) = (dir.path().join("server"), dir.path().join("old"));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&old).unwrap();
        let (file, marks) = one_file(&old);
        let numbered = holding(Marks {
            number: marks.number + 1,
            ..marks
        });
        let look = |held: &Held| unchanged(&old, &root, "a.dat", held, Duration::ZERO);
        let is_changed = |looked: Result<()>| matches!(looked, Err(Error::ChangedOnDisk(_)));
        assert!(is_changed(look(&numbered)));
        number_anew(&file);
        look(&numbered).unwrap();
        // Its size and its time count wherever it is.
        let written = holding(Marks {
            modified: marks.modified + 1,
            ..marks
        });
        assert!(is_changed(look(&written)));
        // Where it was, all of them do.
        let there = unchanged(&old, &old, "a.dat", &numbered, Duration::ZERO);
        assert!(is_changed(there));
    }

    #[test]
    fn a_lock_beside_a_folder_named_like_a_level_is_not_the_games() {
        let file = Some(Marks {
            size: 1,
            modified: 0,
            number: 0,
            changed: 0,
        });
        let held = |level: Option<Marks>| {
            Held::from([("a".to_string(), None), ("a/Level.dat".to_string(), level)])
        };
        assert!(is_game_lock("a/session.lock", &held(file)));
        assert!(!is_game_lock("a/session.lock", &held(None)));
    }
}
