//! The backups of all servers, for the screens and the schedules: one thing at a
//! time with each server, and one server at a time that is copied.
//!
//! What is begun runs on a thread of its own to its end, whatever becomes of the
//! call that asked for it: a server that was told not to save is told to again.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use tempfile::NamedTempFile;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::auto::{Known, Made, Newest, THREADS, ToMove, is_mark, list_to_move, locked};
use super::full::{self, FullMade, Marked, Packed, in_background, part_in};
use super::keep::{Doomed, Weight, next_after, oldest_first, over_all, too_old};
use super::live::{Follow, Marks, POLL};
use super::look::{Found as Looked, Looks, Notes, Seen, Unlooked, Way};
use super::past;
use super::pieces::{
    self, PieceFile, PieceId, UNFINISHED, hold_folder, remove_named, remove_seen, unwritten,
};
use super::place::{self, BadPlace, Home, RECORD};
use super::restore::{self, Asked, TakenBack, What};
use super::room::{Room, SPARE};
use super::world::{self, Worlds, resolved, walk};
use super::{Auto, BackupInfo, Cause, Chosen, Listing, Progress};
use crate::config::{level_name, load};
use crate::exchange::patiently;
use crate::files::handles::{Identity, id_of, identity, move_new, thing_of};
use crate::files::{Recycle, RelPath, runs_elsewhere};
use crate::http::long_path;
use crate::install::pings;
use crate::jobs::JobState;
use crate::model::Server;
use crate::packs::Leave;
use crate::paths::{BACKUPS_DIR, simplified};
use crate::plans::BackupPlan;
use crate::rights::{self, Use};
use crate::run::{FreeDisk, RunState, Supervisor};
use crate::store::{Changing, NewFolders, stage, write_atomic};
use crate::{CoreCtx, Error, Result, exchange, metrics};

/// How long a server may take to save its world, and to get to where it can.
const SAVED_LIMIT: Duration = Duration::from_secs(2 * 60);
/// How long a server that does not read its console is given to take `save-on`.
const RESUME_LIMIT: Duration = Duration::from_secs(10);
const GIGABYTE: u64 = 1 << 30;
/// How often a backup begins anew because the server ended meanwhile.
const TRIES: u32 = 5;
/// How often the watchers hear how far a job is.
const SHOW: Duration = Duration::from_millis(50);
/// How long a backup folder is waited for that is just being let go.
const HOME_LIMIT: Duration = Duration::from_secs(2);
/// How long a tidying is waited for that has the turn of a server, see
/// [`Backups::turn_soon`].
const PATIENT: Duration = Duration::from_secs(30);
/// How long it is waited for what something holds while a backup is put back.
/// Virus scanners do that for a while with what has just appeared.
const HELD_LIMIT: Duration = Duration::from_secs(5);
/// How long a copy of a server waits for what is done with its backups.
const TURN_LIMIT: Duration = Duration::from_secs(5);
const CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    Auto,
    Manual,
    Restore,
    Export,
    Move,
    /// The server gets another core.
    Core,
    /// The server is given another world to open.
    World,
    /// The modpack of the server is updated.
    Pack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Something else is done first, or the server is starting or stopping.
    Waiting,
    /// What is to come is downloaded or made, and nothing is done with the
    /// server yet.
    Fetching,
    /// The server is writing its world to the disk.
    Saving,
    Copying,
    Checking,
    Tidying,
    Stopping,
    Swapping,
}

/// Something that is done with the backups of a server. One that has ended is
/// listed until the next one of the server begins.
#[derive(Debug, Clone)]
pub struct BackupJob {
    pub id: u64,
    pub server_id: String,
    pub work: Work,
    pub stage: Stage,
    pub done: u64,
    /// `None` while no one can tell how much there is to do.
    pub total: Option<u64>,
    pub state: JobState,
}

/// Which of the backups of a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Auto,
    Manual,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overview {
    pub auto: Listing,
    pub manual: Listing,
    /// What the drive of the backups has left, `None` if that cannot be told.
    pub free: Option<u64>,
    /// What all of them may take, in bytes.
    pub limit: Option<u64>,
}

impl Overview {
    /// Whether they take more than they may. The automatic ones that can go for that
    /// go after the next backup.
    pub fn is_over(&self) -> bool {
        let taken = self.auto.bytes + self.manual.bytes;
        self.limit.is_some_and(|limit| taken > limit)
    }
}

/// Puts the list of an automatic backup on the disk, or a zip once it has its name.
type SettleAuto = dyn Fn(&File) -> io::Result<()> + Send + Sync;

/// What tests replace.
#[derive(Clone)]
pub struct Options {
    pub saved_limit: Duration,
    pub resume_limit: Duration,
    /// How many bytes the limit of a plan counts as one GB.
    pub gigabyte: u64,
    pub free_disk: Arc<FreeDisk>,
    pub settle_auto: Arc<SettleAuto>,
    /// After how long backups that could not be read are looked at again, one time after
    /// the other.
    pub look_after: Vec<Duration>,
    /// After how long a drive that said that it cannot read something is asked again.
    pub once_more: Duration,
    /// How long a backup that is put back waits for what something else holds.
    pub held_limit: Duration,
    /// How long a copy of a server waits for its turn.
    pub turn_limit: Duration,
    /// What takes what is trashed in the folder of a server, in the place of
    /// the Recycle Bin.
    pub bin: Option<Arc<Recycle>>,
    /// Called at each step, which goes on when this returns.
    pub on_step: Arc<dyn Fn(Step) + Send + Sync>,
}

/// Moments at which something else can come between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The server does not save or cannot be started, and nothing is copied yet.
    Copying,
    /// All is copied, and the server is not let go yet.
    Copied,
    /// All is in the new folder of the backups, and nothing of it is checked yet.
    Moved,
    /// Something in the folder of a server is about to make room for what a backup
    /// has in its place.
    Swapping,
    /// It was looked at for the last time where it is, and is moved now: aside,
    /// or back to where it was.
    Moving,
    /// A backup that is over the limit of all servers is about to be deleted.
    Deleting,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            saved_limit: SAVED_LIMIT,
            resume_limit: RESUME_LIMIT,
            gigabyte: GIGABYTE,
            free_disk: Arc::new(metrics::drive_free),
            settle_auto: Arc::new(File::sync_all),
            look_after: [1, 5, 30]
                .map(|after| Duration::from_secs(after * 60))
                .to_vec(),
            once_more: Duration::from_secs(60),
            held_limit: HELD_LIMIT,
            turn_limit: TURN_LIMIT,
            bin: None,
            on_step: Arc::new(|_| {}),
        }
    }
}

/// What is kept for one server.
#[derive(Default)]
struct Desk {
    /// Held by whoever does something with its backups.
    turn: Arc<tokio::sync::Mutex<()>>,
    /// Its backup folder, which can be open only once, while someone uses it. No disk is
    /// asked while this is held: all that is done with the backups goes by it.
    home: Mutex<Weak<Home>>,
    /// What is known in this run of the app of the automatic backups in its folder, and
    /// which folder that is.
    noted: Mutex<Option<(Identity, Arc<Mutex<Notes>>)>>,
    /// The folder that was tidied of what an earlier run of the app left.
    swept: Mutex<Option<PathBuf>>,
}

impl Desk {
    /// Gives `home`, which is the folder `folder`, what is known of that. Of another folder
    /// nothing is. Asks no disk.
    fn remember(&self, home: &mut Home, folder: Option<Identity>) {
        let mut noted = locked(&self.noted);
        match &*noted {
            Some((of, notes)) if Some(*of) == folder => home.notes = notes.clone(),
            _ => *noted = folder.map(|folder| (folder, home.notes.clone())),
        }
    }
}

pub struct Backups {
    pub(crate) ctx: CoreCtx,
    pub(crate) supervisor: Arc<Supervisor>,
    pub(crate) options: Options,
    desks: Mutex<HashMap<String, Arc<Desk>>>,
    /// Held while the world of a server is copied.
    copying: Arc<tokio::sync::Mutex<()>>,
    /// Held while a folder is chosen for a server, so that no two get the same.
    placing: Mutex<()>,
    /// Held while what is over the limit of all servers is deleted.
    tidying: Mutex<()>,
    marks: Marks,
    pub(super) looks: Looks,
    board: Arc<Board>,
    own_stops: Arc<OwnStops>,
    /// The servers that the last change of their core stopped.
    core_stopped: Mutex<HashSet<String>>,
    /// The servers that are read for a copy of them, which is no job of the board.
    read: Arc<watch::Sender<HashSet<String>>>,
    changed: watch::Sender<u64>,
    /// See [`Backups::end_waits`].
    ends_waits: AtomicBool,
    /// When this was made. Who was on a server before is not known.
    since: SystemTime,
}

impl Backups {
    pub fn new(ctx: CoreCtx, supervisor: Arc<Supervisor>) -> Arc<Backups> {
        Backups::with_options(ctx, supervisor, Options::default())
    }

    pub fn with_options(
        ctx: CoreCtx,
        supervisor: Arc<Supervisor>,
        options: Options,
    ) -> Arc<Backups> {
        Arc::new(Backups {
            marks: Marks::open(&ctx.paths),
            looks: Looks::default(),
            ctx,
            supervisor,
            options,
            desks: Mutex::default(),
            copying: Arc::default(),
            core_stopped: Mutex::default(),
            placing: Mutex::default(),
            tidying: Mutex::default(),
            board: Arc::default(),
            own_stops: Arc::default(),
            read: Arc::default(),
            changed: watch::Sender::new(0),
            ends_waits: AtomicBool::new(false),
            since: SystemTime::now(),
        })
    }

    pub fn jobs(&self) -> watch::Receiver<Vec<BackupJob>> {
        self.board.views.subscribe()
    }

    /// Whether the last [`Self::change_core`] of the server stopped it, however
    /// that change ended.
    pub fn was_stopped_for_core(&self, id: &str) -> bool {
        locked(&self.core_stopped).contains(id)
    }

    pub(crate) fn note_core_stop(&self, id: &str, stopped: bool) {
        let mut servers = locked(&self.core_stopped);
        if stopped {
            servers.insert(id.to_string());
        } else {
            servers.remove(id);
        }
    }

    /// The jobs that failed since this was asked last, each of them once: also those
    /// whose place in [`Self::jobs`] another one has taken since.
    pub fn take_failed(&self) -> Vec<BackupJob> {
        std::mem::take(&mut *locked(&self.board.failed))
    }

    /// Why the automatic backup was to be made that failed as the job `job`, so
    /// that it can be made anew for the same: `None` if that job was none. It is
    /// given once, to whoever tells of the failure.
    pub fn take_cause(&self, job: u64) -> Option<Cause> {
        locked(&self.board.causes).remove(&job)
    }

    /// Asks a job to stop. It counts as active until it has cleaned up. One
    /// that exchanges the folder of the server by now goes on.
    pub fn cancel(&self, job: u64) {
        if let Some(cancel) = locked(&self.board.cancels).get(&job) {
            cancel.cancel();
        }
    }

    /// Whether a job of this server goes on or waits for its turn, or the server
    /// is read for a copy of it, which [`Self::jobs`] does not show.
    pub fn busy(&self, id: &str) -> bool {
        is_busy(&self.board.views.borrow(), id) || self.read.borrow().contains(id)
    }

    /// Whether the server is read for a copy of it just now.
    pub(crate) fn is_copied(&self, id: &str) -> bool {
        self.read.borrow().contains(id)
    }

    /// Whether a job gives the server another core, or is about to: also while
    /// the core is still made ready, when nothing of the server is held yet.
    fn changes_core(&self, id: &str) -> bool {
        let jobs = self.board.views.borrow();
        let is_active = |job: &&BackupJob| matches!(job.state, JobState::Active);
        let mut jobs = jobs.iter().filter(is_active);
        jobs.any(|job| job.server_id == id && matches!(job.work, Work::Core | Work::Pack))
    }

    /// Whether what is in the folder of the server is about to be exchanged, or
    /// is just now: a file that is open in a folder keeps that from being moved.
    /// Not while another core or pack is only fetched, which can take long.
    pub fn moves_files(&self, id: &str) -> bool {
        let jobs = self.board.views.borrow();
        let exchanges = |job: &BackupJob| {
            matches!(job.work, Work::Restore | Work::Core | Work::Pack)
                && job.server_id == id
                && matches!(job.state, JobState::Active)
                && job.stage != Stage::Fetching
        };
        jobs.iter().any(exchanges)
    }

    /// Whether a backup is being put back into the server or it is getting
    /// another core, or is about to, or it is read for a copy: its contents
    /// are not changed then.
    pub(crate) fn exchanges(&self, id: &str) -> bool {
        let jobs = self.board.views.borrow();
        let is_one = |job: &BackupJob| {
            job.server_id == id
                && matches!(job.state, JobState::Active)
                && matches!(job.work, Work::Restore | Work::Core | Work::Pack)
        };
        jobs.iter().any(is_one) || self.is_copied(id)
    }

    /// Runs `work` once it is the turn of the server, as no job that is
    /// listed: whoever asked shows it. Nothing else is done with the backups
    /// of the server or exchanged in its folder meanwhile.
    pub(crate) async fn in_turn<T: Send + 'static>(
        self: &Arc<Self>,
        id: &str,
        work: impl FnOnce(&Backups) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let turn = self.desk(id).turn.clone().lock_owned().await;
        let this = self.clone();
        blocking(move || {
            let _turn = turn;
            let done = work(&this);
            this.has_changed();
            done
        })
        .await
    }

    /// Whether a restore has left the folder of this server between how it was
    /// and a backup, as it is now. This reads the disk.
    pub fn restore_unfinished(&self, id: &str) -> bool {
        let dir = self.ctx.store.dir(id);
        dir.is_some_and(|dir| crate::exchange::is_unfinished(&self.ctx.paths.state, id, &dir))
    }

    /// Returns once no job of this server goes on that holds it, and it is not
    /// read for a copy. If it is off it can be started then. A change of the
    /// core that is still getting the new core holds nothing of the server:
    /// that can take long, and the server is played on meanwhile.
    pub async fn until_free(&self, id: &str) {
        let (mut jobs, mut read) = (self.jobs(), self.read.subscribe());
        let is_held = || holds_starts(&self.board.views.borrow(), id) || self.is_copied(id);
        while is_held() {
            // Both are ours, so they do not go away.
            let _ = jobs.wait_for(|jobs| !holds_starts(jobs, id)).await;
            let _ = read.wait_for(|read| !read.contains(id)).await;
        }
    }

    /// Makes an automatic backup, of a running server as of one that is off. Behind
    /// this it is looked at once more, and then those go that are too old or too many.
    ///
    /// Letting go of this while it waits for its turn gives it up. Later it changes
    /// nothing, as with all that is asked for here.
    ///
    /// What the backups of all servers take over their limit goes then too, if there
    /// is one.
    pub async fn auto(self: &Arc<Self>, id: &str, cause: Cause) -> Result<Auto> {
        self.auto_of(id, cause, true).await
    }

    async fn auto_of(self: &Arc<Self>, id: &str, cause: Cause, clean: bool) -> Result<Auto> {
        let server = id.to_string();
        // One of the older ones is about to be put back then, so none may go now.
        let tidies = cause != Cause::BeforeRestore;
        let made = self
            .run(id, Work::Auto, move |this, job| {
                job.made_for(cause.clone());
                let made = this.auto_now(job, &server, cause, clean)?;
                if made == Auto::Nobody {
                    job.forget();
                }
                Ok(made)
            })
            .await;
        // What is in doubt is asked for behind this too if none was made as nobody was there
        // or for lack of room: it may be over, and then there may be room.
        let is_open = match &made {
            Ok(Auto::Made(_)) => true,
            Ok(Auto::Nobody) => self.is_to_look_again(id) || self.has_doubts(id),
            Err(Error::NoRoom { .. } | Error::DiskFull { .. }) => self.has_doubts(id),
            Err(_) => false,
        };
        if tidies && is_open {
            self.look_behind(id);
        }
        made
    }

    /// Whether one of the backups of this server is in doubt, as far as this run knows.
    pub(super) fn has_doubts(&self, id: &str) -> bool {
        let desk = self.desk(id);
        let noted = locked(&desk.noted);
        let notes = noted.as_ref().map(|(_, notes)| locked(notes));
        notes.is_some_and(|notes| notes.is_in_doubt())
    }

    /// `auto` of a server that did not end in order, which its list then says.
    pub async fn auto_unclean(self: &Arc<Self>, id: &str, cause: Cause) -> Result<Auto> {
        self.auto_of(id, cause, false).await
    }

    /// [`Self::ask_for_backup_folder`] before a server is stopped that is to be
    /// backed up while it is off. Fails only for lack of rights, which is told
    /// as the backup it stands for, and nothing is to be stopped then. What
    /// else is wrong the backup tells itself. `cause` is why it would be made.
    pub async fn check_before_stop(self: &Arc<Self>, id: &str, cause: Cause) -> Result<()> {
        match self.ask_ahead(id).await {
            Err(error @ (Error::NeedsRights { .. } | Error::NoRights(_))) => {
                let job = Job::begin(&self.board, id, Work::Auto);
                job.made_for(cause);
                job.end(Some(&error));
                Err(error)
            }
            _ => Ok(()),
        }
    }

    /// [`Self::ask_for_backup_folder`] for a task: what a screen asks before it
    /// has a backup made.
    pub async fn ask_ahead(self: &Arc<Self>, id: &str) -> Result<()> {
        let (this, id) = (self.clone(), id.to_string());
        blocking(move || this.ask_for_backup_folder(&id)).await
    }

    /// Makes a whole backup.
    pub async fn manual(self: &Arc<Self>, id: &str, note: &str) -> Result<FullMade> {
        let (server, note) = (id.to_string(), note.to_string());
        self.run(id, Work::Manual, move |this, job| {
            let made = this.whole_now(job, &server, Cause::Manual, &note)?;
            Ok(made.0)
        })
        .await
    }

    /// Where a whole backup that is listed is: the folder of the backups, written
    /// as other programs of Windows take it, and its place in it.
    pub async fn whole_place(
        self: &Arc<Self>,
        id: &str,
        backup: &str,
    ) -> Result<(PathBuf, RelPath)> {
        let (this, id, backup) = (self.clone(), id.to_string(), backup.to_string());
        blocking(move || {
            let unknown = || Error::UnknownBackup(backup.clone());
            let dir = this.ctx.plans.get(&id)?.backup.dir.ok_or_else(unknown)?;
            let home = this.open(&id, &dir)?;
            let listed = home.full_listing()?.backups;
            if !listed.iter().any(|one| one.id == backup) {
                return Err(unknown());
            }
            let at = RelPath::parse(&format!("manual/{backup}"))?;
            Ok((simplified(resolved(home.dir())?), at))
        })
        .await
    }

    /// Where the folder of the backups of a server is, written as other programs
    /// of Windows take it. One that is not there, or is a link, is told as such.
    pub async fn folder_place(self: &Arc<Self>, id: &str) -> Result<PathBuf> {
        let (this, id) = (self.clone(), id.to_string());
        blocking(move || {
            let dir = this.ctx.plans.get(&id)?.backup.dir;
            let dir = dir.ok_or(Error::BackupPlace(BadPlace::Missing))?;
            let home = this.open(&id, &dir)?;
            Ok(simplified(resolved(home.dir())?))
        })
        .await
    }

    /// What there is now, also while a backup is made. Nothing before the first one.
    pub async fn overview(self: &Arc<Self>, id: &str) -> Result<Overview> {
        let (this, id) = (self.clone(), id.to_string());
        blocking(move || {
            let plan = this.ctx.plans.get(&id)?.backup;
            let limit = this.limit_of(&plan);
            let Some(dir) = &plan.dir else {
                let servers = this.ctx.store.settings().servers_dir;
                let mut there = servers.ancestors().filter(|dir| dir.is_dir());
                return Ok(Overview {
                    free: there.next().and_then(|dir| (this.options.free_disk)(dir)),
                    limit,
                    ..Overview::default()
                });
            };
            let home = this.open(&id, dir)?;
            Ok(Overview {
                auto: home.auto_listing()?,
                manual: home.full_listing()?,
                free: (this.options.free_disk)(home.dir()),
                limit,
            })
        })
        .await
    }

    pub async fn delete(self: &Arc<Self>, id: &str, tab: Tab, backup: &str) -> Result<()> {
        let backup = backup.to_string();
        self.edit(id, move |home| match tab {
            Tab::Auto => home.delete_for_user(&backup),
            Tab::Manual => home.delete_full(&backup),
        })
        .await
    }

    /// Has an automatic backup stay whatever its age and the room it takes, or not
    /// any more.
    pub async fn keep(self: &Arc<Self>, id: &str, backup: &str, kept: bool) -> Result<()> {
        let backup = backup.to_string();
        self.edit(id, move |home| home.keep_auto(&backup, kept))
            .await
    }

    /// Changes the note of a whole backup.
    pub async fn set_note(self: &Arc<Self>, id: &str, backup: &str, note: &str) -> Result<()> {
        let (backup, note) = (backup.to_string(), note.to_string());
        self.edit(id, move |home| home.set_note(&backup, &note))
            .await
    }

    /// Writes an automatic backup as a zip to `to`, over what may be there.
    pub async fn export(self: &Arc<Self>, id: &str, backup: &str, to: &Path) -> Result<()> {
        let (server, backup, to) = (id.to_string(), backup.to_string(), to.to_path_buf());
        self.run(id, Work::Export, move |this, job| {
            let home = this.home(&server)?;
            let mut contents = home.auto_contents(&backup)?;
            job.stage(Stage::Copying);
            let on = |done, total| {
                job.show(done, total, true);
            };
            let progress = Progress {
                on: &on,
                cancel: &job.cancel,
            };
            full::export(&mut *contents, &to, &progress)
        })
        .await
    }

    /// How many automatic backups go after the next one if this is the plan and the
    /// next one has nothing new.
    pub async fn would_delete(self: &Arc<Self>, id: &str, plan: &BackupPlan) -> Result<usize> {
        Ok(self.would_delete_which(id, plan).await?.len())
    }

    /// Which automatic backups [`Backups::would_delete`] counts, the oldest
    /// first.
    pub async fn would_delete_which(
        self: &Arc<Self>,
        id: &str,
        plan: &BackupPlan,
    ) -> Result<Vec<Doomed>> {
        let (this, id, plan) = (self.clone(), id.to_string(), plan.clone());
        blocking(move || {
            let Some(dir) = this.ctx.plans.get(&id)?.backup.dir else {
                return Ok(Vec::new());
            };
            let home = this.open(&id, &dir)?;
            let mut known = home.know()?;
            if home.is_in_doubt() || known.misses_some() {
                return Ok(Vec::new());
            }
            let now = SystemTime::now();
            let mut all = home.weigh_readable_known(&mut known)?;
            let Some(next) = next_after(&all, now) else {
                return Ok(Vec::new());
            };
            all.push(next);
            let old: HashSet<String> = match plan.keep_days {
                Some(days) => too_old(&all, now, days).into_iter().collect(),
                None => HashSet::new(),
            };
            let too_much = match this.limit_of(&plan) {
                Some(limit) => match home.weight(&old, Some(now))? {
                    Some(weight) => weight.over(beside_pieces(&home)?, limit),
                    None => Vec::new(),
                },
                None => Vec::new(),
            };
            // The next one, which is only supposed here, never goes.
            let gone = all
                .iter()
                .filter(|one| old.contains(&one.id) || too_much.contains(&one.id));
            let mut doomed: Vec<Doomed> = gone
                .map(|one| Doomed {
                    server: id.clone(),
                    id: one.id.clone(),
                    at: one.at,
                })
                .collect();
            oldest_first(&mut doomed);
            Ok(doomed)
        })
        .await
    }

    /// Whether a whole backup is likely to take more than all may. That it gets
    /// smaller by packing is not counted on.
    pub async fn manual_would_exceed(self: &Arc<Self>, id: &str) -> Result<bool> {
        let now = self.overview(id).await?;
        let Some(limit) = now.limit else {
            return Ok(false);
        };
        let (this, id) = (self.clone(), id.to_string());
        let more = blocking(move || this.ctx.store.with_server(&id, whole_bytes)).await?;
        Ok(now.auto.bytes + now.manual.bytes + more > limit)
    }

    /// Changes how the backups of a server are kept. Without a folder the one there
    /// is stays. With another one the backups there are go along if `take_along` is
    /// set, all of them or none, or else stay where they are, unlisted.
    pub async fn set_plan(
        self: &Arc<Self>,
        id: &str,
        plan: BackupPlan,
        take_along: bool,
    ) -> Result<()> {
        let (this, server) = (self.clone(), id.to_string());
        let stays = blocking(move || {
            // While the folder is being changed, the plan does not tell which it is.
            let is_moving = this.board.views.borrow().iter().any(|job| {
                job.server_id == server
                    && job.work == Work::Move
                    && matches!(job.state, JobState::Active)
            });
            let now = this.ctx.plans.get(&server)?.backup.dir;
            let stays_in = |to: &Path| now.as_ref().is_some_and(|now| is_same_folder(to, now));
            match plan.dir.clone() {
                Some(to) if is_moving || !stays_in(&to) => {
                    // Asked here too, so that no job is begun for a folder that
                    // takes rights.
                    this.check_new_folder(&to)?;
                    Ok(Some((plan, to)))
                }
                _ => {
                    // This does not wait for a backup that is being made.
                    this.write_plan(&server, &plan, None)?;
                    Ok(None)
                }
            }
        })
        .await?;
        let Some((plan, to)) = stays else {
            return Ok(());
        };
        let server = id.to_string();
        let changed = self.run(id, Work::Move, move |this, job| {
            this.change_folder(job, &server, &plan, &to, take_along)
        });
        let changed = changed.await;
        // Also if that failed: the look at the folder that stays was stopped for it.
        self.look_behind(id);
        changed
    }

    /// Puts a backup back into the folder of the server: its worlds in the place of
    /// those there are, or all of the folder. An automatic one holds only worlds.
    ///
    /// A server that runs is stopped first, and is not started afterwards. What is
    /// there is backed up before anything is changed: worlds with the automatic
    /// backups, the whole folder with the whole ones. Whatever goes wrong, the folder
    /// is then as it was, or else [`Error::RestoreUnfinished`] says that it is not:
    /// the server is not started then, backed up, changed or removed until
    /// `recover`, or asking for this again, has made it so.
    ///
    /// While the server is stopped for this, [`Self::jobs`] shows it as
    /// [`Stage::Stopping`], and that stop is an [`OwnStop`]. Unless it
    /// `may_stop` the server, one that is on when its turn comes is left on:
    /// that is [`Error::AlreadyRunning`], and nothing is changed. With leave to
    /// stop one run, another one is left on too: that is [`Error::RunSince`].
    ///
    /// Another backup that has the name of the [`Chosen`] one by the time it is
    /// opened is none: that is [`Error::UnknownBackup`], and nothing is changed.
    ///
    /// What waits for the next start was asked of the files there are. It goes with
    /// them, also with worlds if data packs are of it, but only if the user said so
    /// of that very change, see [`Leave`]: else nothing is changed, and it is
    /// [`Error::ContentWaits`].
    pub async fn restore(
        self: &Arc<Self>,
        id: &str,
        tab: Tab,
        backup: impl Into<Chosen>,
        what: What,
        leave: impl Into<Leave>,
    ) -> Result<()> {
        let (leave, chosen) = (leave.into(), backup.into());
        let Chosen { id: backup, stamp } = chosen;
        // The backup from before the last update of the modpack is the way
        // back of that: what is noted of the contents goes back with it.
        if (tab, what) == (Tab::Manual, What::Whole) {
            let (this, server) = (self.clone(), id.to_string());
            let undo = blocking(move || Ok(this.undo_of_pack(&server))).await?;
            if let Some(undo) = undo.filter(|undo| undo.reachable && undo.backup == backup) {
                return self.undo_pack_by(id, &undo, stamp, leave).await;
            }
        }
        let server = id.to_string();
        self.run(id, Work::Restore, move |this, job| {
            let is_bad = tab == Tab::Auto && !this.is_clean(&server, &backup);
            restore::restore(
                this,
                job,
                &server,
                Asked {
                    tab,
                    backup: &backup,
                    stamp: stamp.as_deref(),
                    what,
                    of_core: None,
                },
                &leave,
            )?;
            this.supervisor.has_other_world(&server, is_bad);
            // What the backup said of the contents is noted before the turn
            // is given up. If it cannot be, that is told, and seen to before
            // anything else is done with the server.
            match crate::core_change::settle(this, &server) {
                Err(error @ Error::PackUnsettled(_)) => Err(error),
                _ => Ok(()),
            }
        })
        .await
    }

    /// Whether the server had ended in order, or ran, when an automatic backup was
    /// made of it.
    fn is_clean(&self, id: &str, backup: &str) -> bool {
        let all = || {
            let Some(dir) = self.ctx.plans.get(id)?.backup.dir else {
                return Ok(Vec::new());
            };
            self.open(id, &dir)?.weigh_readable()
        };
        let mut all = all().unwrap_or_default().into_iter();
        !all.any(|one| one.id == backup && !one.clean)
    }

    /// Says that this run of a server is about to be ended for work that backs the
    /// server up itself.
    pub fn stops_for_itself(&self, id: &str, run: u64) -> OwnStop {
        let ended = Ended {
            run,
            is_over: false,
            has_backup: false,
        };
        self.own_stops.send_modify(|all| {
            all.insert(id.to_string(), ended);
        });
        OwnStop {
            all: self.own_stops.clone(),
            id: id.to_string(),
            run,
        }
    }

    pub fn is_own_stop(&self, id: &str, run: u64) -> bool {
        let all = self.own_stops.borrow();
        all.get(id).is_some_and(|ended| ended.run == run)
    }

    /// Returns once the work is over that ended this run for itself, with whether the
    /// server was backed up for it.
    pub async fn own_stop_over(&self, id: &str, run: u64) -> bool {
        let mut all = self.own_stops.subscribe();
        let of = |all: &HashMap<String, Ended>| all.get(id).copied().filter(|one| one.run == run);
        // The sender is ours, so it does not go away.
        let over = all.wait_for(|all| of(all).is_none_or(|one| one.is_over || one.has_backup));
        let over = over.await.ok().and_then(|all| of(&all));
        over.is_some_and(|one| one.has_backup)
    }

    /// Once when the app starts, before anything is done with a server: makes every
    /// folder what it was in which a backup was being put back when the app ended.
    /// Returns the servers of which that is so now, and those of which it could not
    /// be done, which are not started until it is.
    pub fn recover(&self) -> Vec<(String, Result<()>)> {
        let recovered = self.recover_telling().into_iter();
        recovered
            .map(|(id, _, done)| (id, done.map(drop)))
            .collect()
    }

    /// [`Self::recover`], which names for each folder that it made what it was
    /// what it kept beside there, by its place in the folder: what someone
    /// made or wrote since the backup came, which is in no backup.
    pub fn recover_naming(&self) -> Vec<(String, Result<Vec<String>>)> {
        let recovered = self.recover_telling().into_iter();
        recovered.map(|(id, _, done)| (id, done)).collect()
    }

    /// As [`Self::recover_naming`], which this is with what was being done in
    /// each folder, as far as anything says: a backup was being put back, or
    /// the server was getting another core.
    pub fn recover_telling(&self) -> Vec<(String, TakenBack, Result<Vec<String>>)> {
        let recovered = restore::recover(self);
        self.has_changed();
        recovered
    }

    /// The servers that run and may not be saving their world, because a backup could
    /// not tell them to again.
    pub fn maybe_not_saving(&self) -> Vec<String> {
        self.marks.left(&self.supervisor)
    }

    /// Changes whenever what `overview` or `maybe_not_saving` gives may be different.
    pub fn changed(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Has `take` read the files of a server for a copy of it, while they do not
    /// change, as a whole backup reads them: a server that is off is kept so, and
    /// one that runs is told not to save, and to save again however this ends.
    /// `take` is told whether the server runs. It begins anew if the server ended
    /// meanwhile, and what it has made by then is its own to take away.
    ///
    /// Until this ends the server has its turn, so that no backup is put back into
    /// it, and is [`Self::busy`], so that whoever starts it waits as for a backup:
    /// a run that ends meanwhile is not started again until all is read. One that
    /// has something done with its backups is waited for a little while, as much
    /// of that is over at once, and then is [`Error::Changing`]. One that is
    /// getting another core is that at once. Once begun it runs to its end,
    /// whatever becomes of the call.
    pub(crate) async fn read_for_copy<T: Send + 'static>(
        self: &Arc<Self>,
        id: &str,
        cancel: &CancellationToken,
        take: impl Fn(&Server, &Worlds, bool, &Progress) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        // Not waited for, as it takes long: the copy would be of a server
        // between two cores, or of the one that is not wanted any more.
        if self.changes_core(id) {
            return Err(Error::Changing(id.to_string()));
        }
        let turns = async {
            let turn = self.desk(id).turn.clone().lock_owned();
            let turn = tokio::time::timeout(self.options.turn_limit, turn).await;
            let turn = turn.map_err(|_| Error::Changing(id.to_string()))?;
            // From before it waits for the others: who starts it now would have it
            // taken from under the copy.
            let read = Reading::begin(&self.read, id);
            // Let go in this order: whoever has the turn next may say the same of
            // the server, and is not to have that taken away.
            Ok((read, turn, self.copying.clone().lock_owned().await))
        };
        let turns = cancel.run_until_cancelled(turns).await;
        let turns = turns.unwrap_or(Err(Error::Cancelled))?;
        let job = Job::unlisted(cancel.clone());
        let (this, id) = (self.clone(), id.to_string());
        blocking(move || {
            let _turns = turns;
            // What is noted of the core says which files are the app's: as
            // the last change left it, not as it was before. If it cannot be
            // settled now the older note is read, by which only files stay
            // that could have gone.
            let _ = crate::core_change::settle(&this, &id);
            let copying = Copying {
                reads_back: false,
                ran: None,
                take: &|server, worlds, running, _, p| take(server, worlds, running, p),
                discard: &|_| Ok(()),
            };
            this.copy(&job, &id, &copying)
        })
        .await
    }

    /// What the drive of `dir` has left, `None` if that cannot be told.
    pub(crate) fn free_at(&self, dir: &Path) -> Option<u64> {
        (self.options.free_disk)(dir)
    }

    /// Makes an automatic backup now. The caller has the turn of the server and that
    /// of copying. If it is not `clean` the server did not end in order, which is known
    /// here of its last run.
    pub(crate) fn auto_now(&self, job: &Job, id: &str, cause: Cause, clean: bool) -> Result<Auto> {
        self.auto_of_world(job, id, cause, clean, None)
    }

    /// An automatic backup because one that is there is in doubt, for what the one
    /// made last was made.
    pub(super) fn auto_for_doubt(&self, job: &Job, id: &str) -> Result<Auto> {
        let newest = self.home(id)?.newest()?;
        let (cause, clean) = newest.map_or((Cause::Manual, true), |newest| newest.made_for());
        job.made_for(cause.clone());
        self.auto_with(job, id, cause, (clean, None))
    }

    /// Shows that the automatic backup of `cause` failed, though it was told as made.
    pub(super) fn tell_failed(&self, id: &str, cause: &Cause, error: &Error) {
        let job = Job::begin(&self.board, id, Work::Auto);
        job.made_for(cause.clone());
        job.end(Some(error));
        self.has_changed();
    }

    /// [`Backups::auto_now`] of the world `ran` that a server was started with,
    /// which the settings need not name any more once it is stopped.
    pub(crate) fn auto_of_world(
        &self,
        job: &Job,
        id: &str,
        cause: Cause,
        clean: bool,
        ran: Option<&str>,
    ) -> Result<Auto> {
        self.auto_with(job, id, cause, (clean, ran))
    }

    fn auto_with(
        &self,
        job: &Job,
        id: &str,
        cause: Cause,
        (clean, ran): (bool, Option<&str>),
    ) -> Result<Auto> {
        let home = self.home(id)?;
        // The newest backup there is, for both that ask for it: read once, where
        // the first of them asked before, and only that one of all the lists.
        let mut newest = match cause {
            Cause::Every { .. } => Some(home.newest()?),
            _ => None,
        };
        // While one is in doubt there may be none that is whole.
        if let Some(newest) = &newest
            && self.is_nobody_new(id, newest.as_ref())
            && !home.needs_another()?
        {
            return Ok(Auto::Nobody);
        }
        self.ctx.store.with_server(id, |server| {
            let worlds = self.worlds_for(server, ran)?;
            if world::loads_programs(&worlds.level_name) {
                return Err(Error::WorldLoadsPrograms(worlds.level_name));
            }
            if worlds.folders.is_empty() {
                return Err(Error::NoWorld);
            }
            let newest = match newest.take() {
                Some(newest) => newest,
                None => home.newest()?,
            };
            let changed = changed_bytes(newest.as_ref(), &home, server, &worlds)?;
            self.check_room(home.dir(), changed)
        })?;
        // What is on the server is about to go then, so this may be all that is left
        // of it.
        let is_relied_on = matches!(
            cause,
            Cause::BeforeRestore | Cause::BeforeCoreChange | Cause::BeforeWorld | Cause::BeforePack
        );
        // It is waited for, so what is looked at behind rests.
        let _first = is_relied_on.then(|| self.looks.first());
        let room = self.room_at(home.dir());
        let make = || {
            self.copy(
                job,
                id,
                &Copying {
                    reads_back: false,
                    ran,
                    take: &|server, worlds, running, at, p| {
                        let is_bad = self.supervisor.ended_badly(id);
                        home.back_up_with(
                            server,
                            worlds,
                            (cause.clone(), running || clean && !is_bad),
                            &room,
                            at,
                            p,
                            &*self.options.settle_auto,
                        )
                    },
                    discard: &|made| home.discard_auto(&made.info),
                },
            )
        };
        let mut made = make()?;
        // What is damaged of it is in doubt then, so the second one takes nothing over
        // that the drive does not have.
        if is_relied_on && !self.is_whole(job, &home, &made)? {
            made = make()?;
            if !self.is_whole(job, &home, &made)? {
                return Err(Error::BackupDamaged(made.info.id));
            }
        }
        self.supervisor.mark_backup(id, false);
        // Whatever it stopped the server for: it is backed up by this.
        if is_relied_on {
            job.has_backup();
        }
        // Otherwise the one that is put back could be among those that go. The others
        // are looked at first, behind this.
        if is_relied_on && cause != Cause::BeforeRestore {
            job.stage(Stage::Tidying);
            if let Err(error) = self.tidy(id, &home) {
                tracing::warn!(server = %id, kind = kind(&error), "cannot tidy the backups");
            }
        }
        Ok(Auto::Made(made.info))
    }

    /// What the drive of the backup folder `dir` has for a backup.
    fn room_at<'a>(&'a self, dir: &'a Path) -> Room<'a> {
        Room::of(|| (self.options.free_disk)(dir), metrics::drive_unit(dir))
    }

    /// Reads all of this backup back from the drive. Tells whether it is what was made.
    fn is_whole(&self, job: &Job, home: &Home, made: &Made) -> Result<bool> {
        job.stage(Stage::Checking);
        let on = |done, total| {
            job.show(done, total, false);
        };
        let way = Way {
            threads: THREADS,
            cancel: &job.cancel,
            on: &on,
            once_more: self.options.once_more,
            behind: None,
        };
        let one = Unlooked::just_made(&made.info.id, &made.hash);
        let mut seen = Seen::default();
        loop {
            match home.look_at(&one, &mut seen, &way)? {
                Looked::Whole => return Ok(true),
                Looked::Gone | Looked::Damaged => return Ok(false),
                Looked::Again => {}
                Looked::Doubtful => way.rest()?,
            }
        }
    }

    /// Makes a whole backup now, like `auto_now`, and tells the marks of what it read.
    pub(crate) fn whole_now(
        &self,
        job: &Job,
        id: &str,
        cause: Cause,
        note: &str,
    ) -> Result<(FullMade, Marked)> {
        let home = self.home(id)?;
        let bytes = self.ctx.store.with_server(id, whole_bytes)?;
        self.check_room(home.dir(), bytes)?;
        // What is noted of the contents is of this moment too, and comes
        // back with the backup. Not while something of the folder is still
        // to be noted: then nobody knows that it is of these files.
        let pends = crate::core_change::pends(&self.ctx, id);
        // Somebody waits for it, so what is looked at behind rests.
        let _first = self.looks.first();
        let room = self.room_at(home.dir());
        let carried = (!pends).then(|| self.ctx.contents.carried(id)).flatten();
        let (made, marked, _) = self.copy(
            job,
            id,
            &Copying {
                reads_back: true,
                ran: None,
                take: &|server, worlds, running, at, p| {
                    let carried = carried.as_deref();
                    let settle = &*self.options.settle_auto;
                    home.back_up_whole_with(
                        server,
                        worlds,
                        running,
                        cause.clone(),
                        note,
                        at,
                        carried,
                        p,
                        settle,
                        &room,
                    )
                },
                discard: &|(made, _, file): &Packed| home.discard_full(&made.info, *file),
            },
        )?;
        self.supervisor.mark_backup(id, true);
        if matches!(
            cause,
            Cause::BeforeRestore | Cause::BeforeCoreChange | Cause::BeforePack
        ) {
            job.has_backup();
        }
        Ok((made, marked))
    }

    /// Copies a server while it does not change: while it is off and kept so, or
    /// while it runs and does not save.
    fn copy<T>(&self, job: &Job, id: &str, copying: &Copying<T>) -> Result<T> {
        let mut ended = None;
        for _ in 0..TRIES {
            job.stage(Stage::Waiting);
            let (run, since) = match self.settled(job, id, ended)? {
                Found::Running(run, since) => (run, since),
                Found::Off(_kept) => return self.copy_off(job, id, copying),
            };
            if let Some(taken) = self.copy_running(job, id, run, since, copying)? {
                return Ok(taken);
            }
            ended = Some(run);
        }
        Err(Error::NotSaved(id.to_string()))
    }

    /// Waits until the server is off, and then keeps it so, or runs, other than as the
    /// run `ended`, which is about to end.
    fn settled(&self, job: &Job, id: &str, ended: Option<u64>) -> Result<Found<'_>> {
        let end = Instant::now() + self.options.saved_limit;
        loop {
            job.check()?;
            let now = self.supervisor.state(id).borrow().clone();
            match (now.state, now.run) {
                (RunState::Left { .. } | RunState::Unknown, _) => {
                    return Err(Error::CannotPauseSaving(id.to_string()));
                }
                (RunState::Stopped | RunState::Crashed { .. }, _) => {
                    let kept = self.ctx.store.reserve_change(id)?;
                    // Otherwise it is about to be started.
                    if !kept.running {
                        return Ok(Found::Off(kept));
                    }
                }
                (RunState::Running { since }, Some(run)) if ended != Some(run) => {
                    return Ok(Found::Running(run, since));
                }
                _ => {}
            }
            if Instant::now() >= end {
                return Err(Error::NotSaved(id.to_string()));
            }
            std::thread::sleep(POLL);
        }
    }

    /// The server is kept from being started.
    fn copy_off<T>(&self, job: &Job, id: &str, copying: &Copying<T>) -> Result<T> {
        let taken = self.ctx.store.with_server(id, |server| {
            if self.supervisor.in_use(server) || runs_elsewhere(&server.dir) {
                return Err(Error::CannotPauseSaving(id.to_string()));
            }
            let worlds = self.worlds_for(server, copying.ran)?;
            job.stage(Stage::Copying);
            (self.options.on_step)(Step::Copying);
            let reads_back = copying.reads_back;
            let on = |done, total| {
                job.show(done, total, reads_back);
            };
            let progress = Progress {
                on: &on,
                cancel: &job.cancel,
            };
            let taken = (copying.take)(server, &worlds, false, SystemTime::now(), &progress)?;
            // Another program may have started it meanwhile, which nothing here
            // prevents, and written to what was still to be read.
            if runs_elsewhere(&server.dir) {
                (copying.discard)(&taken)?;
                return Err(Error::CannotPauseSaving(id.to_string()));
            }
            Ok(taken)
        })?;
        (self.options.on_step)(Step::Copied);
        Ok(taken)
    }

    /// `None` if the run ended or began to end meanwhile, and wrote to its world by
    /// that. Nothing is left of the backup then, but after
    /// [`Error::BackupUnsettled`], which is given as it is.
    fn copy_running<T>(
        &self,
        job: &Job,
        id: &str,
        run: u64,
        since: SystemTime,
        copying: &Copying<T>,
    ) -> Result<Option<T>> {
        let limit = self.options.saved_limit;
        let mut follow = Follow::new(&self.supervisor, id, run, since, limit);
        if follow.is_over() {
            return Ok(None);
        }
        follow.is_resumed = false;
        // From before it saves: who leaves after that has done something new.
        let at = SystemTime::now();
        let resume_limit = self.options.resume_limit;
        let paused = self.marks.pause(&self.supervisor, id, run, resume_limit)?;
        let Some(paused) = paused else {
            return Ok(None);
        };
        let taken = self.copy_paused(job, id, &mut follow, at, copying);
        // Before the server is let go, which writes to its world again.
        let is_over = follow.is_over();
        // Someone had it save while it was copied, and what was made may be mixed.
        let is_spoiled = follow.is_resumed;
        let resumed = paused.resume();
        if resumed.is_err() {
            self.has_changed();
        }
        // Its list may be left: it is not made anew, and nothing is tidied.
        let is_unsettled = matches!(taken, Err(Error::BackupUnsettled(_)));
        if (is_over || is_spoiled) && !is_unsettled {
            if let Ok(Some(taken)) = &taken {
                (copying.discard)(taken)?;
            }
            job.check()?;
            if is_spoiled {
                resumed?;
                return Err(Error::NotSaved(id.to_string()));
            }
            return Ok(None);
        }
        resumed?;
        taken
    }

    /// The server was told not to save.
    fn copy_paused<T>(
        &self,
        job: &Job,
        id: &str,
        follow: &mut Follow,
        at: SystemTime,
        copying: &Copying<T>,
    ) -> Result<Option<T>> {
        job.stage(Stage::Saving);
        self.ctx.store.with_server(id, |server| {
            // `flush` came with the same version as the ping of today.
            let command = match pings(&server.config.game) {
                true => "save-all flush",
                false => "save-all",
            };
            if !follow.save(command, self.options.saved_limit, &job.cancel)? {
                return Ok(None);
            }
            let worlds = self.worlds_of(server)?;
            job.stage(Stage::Copying);
            (self.options.on_step)(Step::Copying);
            let stop = job.cancel.child_token();
            let follow = Mutex::new(follow);
            let reads_back = copying.reads_back;
            let on = |done, total| {
                // What it writes when it ends is not to be waited for.
                if job.show(done, total, reads_back) && locked(&follow).is_over() {
                    stop.cancel();
                }
            };
            let progress = Progress {
                on: &on,
                cancel: &stop,
            };
            let taken = (copying.take)(server, &worlds, true, at, &progress)?;
            (self.options.on_step)(Step::Copied);
            Ok(Some(taken))
        })
    }

    /// The worlds of a server, of one that runs those it was started with.
    pub(super) fn worlds_of(&self, server: &Server) -> Result<Worlds> {
        let level = match self.supervisor.world(&server.config.id) {
            Some(level) => level,
            None => level_name(&load(&server.dir)?).to_string(),
        };
        world::find(&server.dir, &level)
    }

    /// [`Backups::worlds_of`], or those of the world `ran` where that is known.
    fn worlds_for(&self, server: &Server, ran: Option<&str>) -> Result<Worlds> {
        match ran {
            Some(level) => world::find(&server.dir, level),
            None => self.worlds_of(server),
        }
    }

    /// Whether it is certain that nobody was on the server since its last automatic
    /// backup, which is `newest`.
    fn is_nobody_new(&self, id: &str, newest: Option<&Newest>) -> bool {
        #[cfg(test)]
        if tests::is_idle(&self.ctx.paths.servers) {
            return true;
        }
        let Some(last) = newest.map(Newest::at) else {
            return false;
        };
        // One from later than now says that the clock was wrong.
        let is_known = (self.since..=SystemTime::now()).contains(&last)
            && self.supervisor.tells_who_is_there(id);
        let seen = self.supervisor.seen_online(id);
        is_known && seen.is_none_or(|seen| seen < last)
    }

    pub(crate) fn check_room(&self, dir: &Path, bytes: u64) -> Result<()> {
        let need = bytes.saturating_add(SPARE);
        match (self.options.free_disk)(dir) {
            Some(free) if free < need => Err(Error::NoRoom { need, free }),
            _ => Ok(()),
        }
    }

    fn limit_of(&self, plan: &BackupPlan) -> Option<u64> {
        let limit = plan.limit_gb?;
        Some(u64::from(limit).saturating_mul(self.options.gigabyte))
    }

    /// Deletes what the plan, as it is now, does not keep.
    ///
    /// The lists are read once to decide by, by the first step that asks, and
    /// that is handed on. Nothing is deleted by it alone: a list goes only while all
    /// are the ones that were read, and before pieces go all lists are read afresh. A tidying that removes nothing reads no more: see [`Known`].
    pub(super) fn tidy(&self, id: &str, home: &Home) -> Result<()> {
        let plan = self.ctx.plans.get(id)?.backup;
        let mut known = Known::default();
        if home.settle()? {
            // Only what is of no backup goes.
            return home.sweep_known(&mut known).map(drop);
        }
        // One that cannot be deleted does not keep the others.
        let delete = |ids: Vec<String>, known: &mut Known| {
            for backup in ids {
                if let Err(error) = home.delete_auto_known(known, &backup) {
                    tracing::warn!(server = %id, kind = kind(&error), "cannot delete a backup");
                }
            }
        };
        if let Some(days) = plan.keep_days {
            let all = home.weigh_readable_known(&mut known)?;
            delete(too_old(&all, SystemTime::now(), days), &mut known);
        }
        home.sweep_known(&mut known)?;
        // The last one from before a restore stays, as with the limit of all
        // servers: the world as it was then is only in that one. While a list
        // cannot be read, deleting for the room frees nothing.
        if let Some(limit) = self.limit_of(&plan)
            && let Some(weight) = home.weight_known(&mut known)?
        {
            let too_much = weight.over(beside_pieces(home)?, limit);
            if !too_much.is_empty() {
                delete(too_much, &mut known);
                home.sweep_known(&mut known)?;
            }
        }
        Ok(())
    }

    /// The turn of a server, once nothing else has it.
    pub(crate) async fn turn(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.desk(id).turn.clone().lock_owned().await
    }

    /// The turn of a server, if nothing has it just now: nothing gets it
    /// until this is let go of.
    pub(crate) fn turn_now(&self, id: &str) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.desk(id).turn.clone().try_lock_owned().ok()
    }

    /// The turn of a server for whoever cannot wait for a job: [`Error::Changing`] while
    /// one has it. What only tidies behind a backup is none, and is waited for a while,
    /// but once the app [ends the waits](Self::end_waits) nobody gets it, which is
    /// [`Error::Cancelled`].
    pub(crate) fn turn_soon(&self, id: &str) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        let end = Instant::now() + PATIENT;
        let goes_on = || match self.ends_waits.load(Ordering::SeqCst) {
            true => Err(Error::Cancelled),
            false => Ok(()),
        };
        loop {
            goes_on()?;
            let turn = self.turn_now(id);
            // It may be let go of just because the app ends.
            goes_on()?;
            if let Some(turn) = turn {
                return Ok(turn);
            }
            if self.busy(id) || Instant::now() >= end {
                return Err(Error::Changing(id.to_string()));
            }
            std::thread::sleep(POLL);
        }
    }

    /// Whether nobody waits any more until a tidying lets go of a server: the app is to
    /// end, and nothing was done yet for whoever waits so.
    pub fn end_waits(&self, ends: bool) {
        self.ends_waits.store(ends, Ordering::SeqCst);
    }

    fn desk(&self, id: &str) -> Arc<Desk> {
        locked(&self.desks)
            .entry(id.to_string())
            .or_default()
            .clone()
    }

    /// The backup folder of a server for whoever has its turn. The first time there
    /// is none it is made, and the first time in this run of the app it is tidied.
    pub(crate) fn home(&self, id: &str) -> Result<Arc<Home>> {
        let home = match self.ctx.plans.get(id)?.backup.dir {
            Some(dir) => self.open(id, &dir)?,
            None => self.first_home(id)?,
        };
        let desk = self.desk(id);
        let mut swept = locked(&desk.swept);
        if swept.as_deref() != Some(home.dir()) {
            sweep(&home);
            *swept = Some(home.dir().to_path_buf());
        }
        Ok(home)
    }

    /// The backup folder `dir` of a server, which is there already.
    pub(crate) fn open(&self, id: &str, dir: &Path) -> Result<Arc<Home>> {
        place::check_used(&self.ctx.paths, &self.ctx.store.dirs(), dir)?;
        let desk = self.desk(id);
        let end = Instant::now() + HOME_LIMIT;
        loop {
            let now = locked(&desk.home).upgrade();
            if let Some(home) = now
                && home.dir() == dir
            {
                return Ok(home);
            }
            // The drive can take long, and somebody else may want to know the folder.
            match Home::open(dir, id) {
                // Whoever had it last may be just closing it, or has just opened it.
                Err(Error::InUse { .. }) if Instant::now() < end => std::thread::sleep(POLL),
                opened => return self.publish(id, &desk, opened?),
            }
        }
    }

    /// Has `home` be the one that all get who ask for the folder of the server, if that is
    /// its folder. Who asks by an older plan does not take the place of the folder that the
    /// server has by now, which may be in use.
    fn publish(&self, id: &str, desk: &Desk, mut home: Home) -> Result<Arc<Home>> {
        let folder = identity(home.dir()).ok();
        loop {
            let count = self.ctx.plans.count();
            let is_its = self.ctx.plans.get(id)?.backup.dir.as_deref() == Some(home.dir());
            #[cfg(test)]
            tests::asks(home.dir());
            if !is_its {
                return Ok(Arc::new(home));
            }
            let mut kept = locked(&desk.home);
            // A plan was written since: it is read again. One that is written from here on
            // is of somebody who comes after this, see `move_in`.
            if self.ctx.plans.count() != count {
                continue;
            }
            desk.remember(&mut home, folder);
            let home = Arc::new(home);
            *kept = Arc::downgrade(&home);
            return Ok(home);
        }
    }

    /// Asks for the folder the next backup of a server is made in, so that
    /// work which backs up on the way can say that it takes rights before it
    /// stops or fetches anything. Nothing is made. Of a server that has its
    /// folder nothing is asked: with backups in it that one is never given, and
    /// the backup fails as it would.
    pub(crate) fn ask_for_backup_folder(&self, id: &str) -> Result<()> {
        if self.ctx.plans.get(id)?.backup.dir.is_some() {
            return Ok(());
        }
        self.ctx.store.with_server(id, |server| {
            let servers = self.ctx.store.settings().servers_dir;
            self.check_new_folder(&place::default_dir(&servers, &server.config.name))
        })
    }

    /// Whether a new backup folder at `dir` takes rights. One that is refused
    /// anyway is refused, and not asked about.
    fn check_new_folder(&self, dir: &Path) -> Result<()> {
        rights::check(&self.ctx.paths, dir, Use::Backups).or_else(|why| {
            place::check(&self.ctx.paths, &self.ctx.store.dirs(), dir)?;
            Err(why)
        })
    }

    /// Makes the default folder and notes it in the plan.
    fn first_home(&self, id: &str) -> Result<Arc<Home>> {
        self.ctx.store.with_server(id, |server| {
            let _placing = locked(&self.placing);
            let servers = self.ctx.store.settings().servers_dir;
            let dir = place::default_dir(&servers, &server.config.name);
            let new = self.make_home(server, &dir)?;
            let plan = self.ctx.plans.get(id)?.backup;
            self.move_in(id, &plan, new)
        })
    }

    /// Makes a backup folder, which goes again unless it is moved into.
    fn make_home(&self, server: &Server, dir: &Path) -> Result<NewHome> {
        place::check(&self.ctx.paths, &self.ctx.store.dirs(), dir)?;
        // Before the folder is made, and before a server is told anything for a
        // backup that could not be kept.
        rights::check(&self.ctx.paths, dir, Use::Backups)?;
        let mut folders = NewFolders::default();
        folders
            .make_chosen(&self.ctx.paths, dir, Use::Backups)
            .map_err(|error| match error.kind() {
                ErrorKind::StorageFull => Error::DiskFull { need: None },
                ErrorKind::NotFound => Error::BackupPlace(BadPlace::Missing),
                _ => Error::BackupPlace(BadPlace::NotWritable),
            })?;
        let had_record = std::fs::symlink_metadata(dir.join(RECORD)).is_ok();
        let home = Home::create(dir, server)?;
        Ok(NewHome {
            dir: dir.to_path_buf(),
            home: Some(Arc::new(home)),
            had_record,
            files: Vec::new(),
            held: HashMap::new(),
            folders,
        })
    }

    /// Makes `new` the folder of the server.
    fn move_in(&self, id: &str, plan: &BackupPlan, mut new: NewHome) -> Result<Arc<Home>> {
        let home = new.home.as_ref().expect("it is taken only here");
        let folder = identity(home.dir()).ok();
        // Checked once more against the folders of the app as they are chosen
        // by now, and published before another can be: the app removes and
        // moves its own with all that is in them.
        crate::places::at_present(&self.ctx.paths, |now| {
            place::check_published(now, &self.ctx.store.dirs(), &new.dir)?;
            #[cfg(test)]
            tests::asks(&new.dir);
            self.write_plan(id, plan, Some(&new.dir))
        })?;
        let home = new.home.take().expect("it is taken only here");
        // Whoever reads the new plan before this finds the folder in use, asks again and
        // gets this one. Who read the old one before has published by now or does not.
        let desk = self.desk(id);
        let mut kept = locked(&desk.home);
        *kept = Arc::downgrade(&home);
        *locked(&desk.noted) = folder.map(|folder| (folder, home.notes.clone()));
        Ok(home)
    }

    /// Writes the plan with the folder `dir`, or else with the one there is.
    fn write_plan(&self, id: &str, plan: &BackupPlan, dir: Option<&Path>) -> Result<()> {
        self.ctx.plans.change(id, |plans| {
            let dir = dir.map(Path::to_path_buf).or(plans.backup.dir.take());
            plans.backup = BackupPlan {
                dir,
                ..plan.clone()
            };
            Ok(())
        })?;
        self.has_changed();
        Ok(())
    }

    fn change_folder(
        &self,
        job: &Job,
        id: &str,
        plan: &BackupPlan,
        to: &Path,
        take_along: bool,
    ) -> Result<()> {
        // Read only now: a move that went first may have changed it.
        let now = self.ctx.plans.get(id)?.backup.dir;
        if now.as_ref().is_some_and(|now| is_same_folder(to, now)) {
            return self.write_plan(id, plan, None);
        }
        self.stop_looking(id);
        let from = match now {
            Some(dir) if take_along => Some(self.open(id, &dir)?),
            _ => None,
        };
        let mut new = self
            .ctx
            .store
            .with_server(id, |server| self.make_home(server, to))?;
        let Some(from) = from else {
            if self.ctx.plans.get(id)?.backup.dir.is_some() {
                crate::packs::backups_stay_behind(&self.ctx.paths.state, id)?;
            }
            self.move_in(id, plan, new)?;
            return Ok(());
        };
        // What no backup uses need not go along.
        sweep(&from);
        // The folders of both places stay what they are until all is moved.
        let mut held = from.hold_auto()?.unwrap_or_default();
        held.extend(from.hold_manual()?);
        let mut parts = Parts::of(&from)?;
        self.check_room(to, parts.bytes())?;
        job.stage(Stage::Copying);
        in_background(|| parts.copy(&from, &mut new, job))?;
        (self.options.on_step)(Step::Moved);
        job.stage(Stage::Checking);
        in_background(|| parts.check(&from, &new, job))?;
        job.check()?;
        let _home = self.move_in(id, plan, new)?;
        // From here on the backups are in the new folder, whatever stays in the old.
        job.stage(Stage::Tidying);
        parts.remove(from, held);
        Ok(())
    }

    pub(crate) fn has_changed(&self) {
        self.changed.send_modify(|count| *count += 1);
    }

    /// Runs `work` as a job, once the server and, if it is to be copied, the copying
    /// are free for it.
    pub(crate) async fn run<T: Send + 'static>(
        self: &Arc<Self>,
        id: &str,
        work: Work,
        todo: impl FnOnce(&Backups, &Job) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let job = Job::begin(&self.board, id, work);
        self.proceed(job, id, work, todo).await
    }

    /// As `run`, with something that is had first, before it is the turn of
    /// the server: `first` is given what stops the job and what shows how
    /// far it is, and is let go of when the job is stopped or when this is.
    /// What it gives is `todo`'s.
    pub(crate) async fn run_after<P, T, F>(
        self: &Arc<Self>,
        id: &str,
        work: Work,
        first: impl FnOnce(CancellationToken, Shows) -> F,
        todo: impl FnOnce(&Backups, &Job, P) -> Result<T> + Send + 'static,
    ) -> Result<T>
    where
        P: Send + 'static,
        T: Send + 'static,
        F: Future<Output = Result<P>>,
    {
        let job = Job::begin(&self.board, id, work);
        job.stage(Stage::Fetching);
        let cancel = job.cancel.clone();
        let had = cancel
            .run_until_cancelled(first(cancel.clone(), job.shows()))
            .await;
        let had = match had.unwrap_or(Err(Error::Cancelled)) {
            Ok(had) => had,
            Err(error) => {
                job.end(Some(&error));
                return Err(error);
            }
        };
        job.stage(Stage::Waiting);
        self.proceed(job, id, work, move |this, job| todo(this, job, had))
            .await
    }

    /// The rest of `run` for a job that is begun.
    async fn proceed<T: Send + 'static>(
        self: &Arc<Self>,
        job: Job,
        id: &str,
        work: Work,
        todo: impl FnOnce(&Backups, &Job) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let turn = self.desk(id).turn.clone();
        let copies = matches!(
            work,
            Work::Auto | Work::Manual | Work::Restore | Work::Core | Work::World | Work::Pack
        );
        let copying = copies.then(|| self.copying.clone());
        let turns = async {
            let turn = turn.lock_owned().await;
            // Only then, so that who waits for the server holds up no other.
            let copying = match copying {
                Some(copying) => Some(copying.lock_owned().await),
                None => None,
            };
            (turn, copying)
        };
        let cancel = job.cancel.clone();
        let Some(turns) = cancel.run_until_cancelled(turns).await else {
            job.end(Some(&Error::Cancelled));
            return Err(Error::Cancelled);
        };
        let (this, id) = (self.clone(), id.to_string());
        blocking(move || {
            // What an earlier run of the app left of a change of the core is
            // noted before anything else is done with the server.
            // Whoever exchanges something in its folder asks for itself, and
            // does not begin while this fails.
            let _ = crate::core_change::settle(&this, &id);
            let result = todo(&this, &job);
            this.has_changed();
            // Whoever sees that it has ended can go on at once.
            drop(turns);
            job.end(result.as_ref().err());
            result
        })
        .await
    }

    /// Changes something about the backups there are, once it is the server's turn.
    pub(super) async fn edit(
        self: &Arc<Self>,
        id: &str,
        change: impl FnOnce(&Home) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let turn = self.desk(id).turn.clone().lock_owned().await;
        let (this, id) = (self.clone(), id.to_string());
        blocking(move || {
            let _turn = turn;
            let done = this.home(&id).and_then(|home| change(&home));
            this.has_changed();
            done
        })
        .await
    }
}

/// One limit for the backups of all servers. No backup can be had again, so
/// whatever is not certain here deletes nothing.
impl Backups {
    /// How many automatic backups go after the next one that is made if those of
    /// all servers may take `limit_gb` together. None with 0, which is no limit.
    pub async fn total_deletes(self: &Arc<Self>, limit_gb: u32) -> Result<usize> {
        Ok(self.total_doomed(limit_gb).await?.len())
    }

    /// Which automatic backups [`Backups::total_deletes`] counts, the oldest
    /// first.
    pub async fn total_doomed(self: &Arc<Self>, limit_gb: u32) -> Result<Vec<Doomed>> {
        let this = self.clone();
        blocking(move || {
            let Some(limit) = this.total_limit(Some(limit_gb)) else {
                return Ok(Vec::new());
            };
            // Each as if its newest will be found whole, as it is before one goes.
            let (all, others) = this.counted_all();
            let gone = over_all(&all, others.values().sum(), limit);
            let mut doomed: Vec<Doomed> = gone
                .into_iter()
                .filter_map(|(server, id)| {
                    let (_, weight) = all.iter().find(|(of, _)| *of == server)?;
                    let at = weight.may_go.iter().find(|one| one.id == id)?.at;
                    Some(Doomed { server, id, at })
                })
                .collect();
            oldest_first(&mut doomed);
            Ok(doomed)
        })
        .await
    }

    /// Of each server only what its backups take and what each would free, and
    /// what it takes beside them: their pieces are looked at for one server at
    /// a time.
    fn counted_all(&self) -> (Vec<(String, Weight)>, HashMap<String, u64>) {
        let mut all = Vec::new();
        let mut others = HashMap::new();
        for id in self.ctx.store.ids() {
            let counted = self.counted(&id, |home, other| {
                Some((self.weight_of(home, true)?, other))
            });
            if let Some((weight, other)) = counted {
                all.push((id.clone(), weight));
                others.insert(id, other);
            }
        }
        (all, others)
    }

    /// What the backups of all servers may take, in bytes. 0 is no limit, as none
    /// is: nobody is to lose all backups to a number that was written wrong.
    fn total_limit(&self, limit_gb: Option<u32>) -> Option<u64> {
        let limit = limit_gb.filter(|limit| *limit > 0)?;
        Some(u64::from(limit).saturating_mul(self.options.gigabyte))
    }

    /// What the backups of all servers take. Those that cannot be read now are not
    /// among them.
    pub async fn total_bytes(self: &Arc<Self>) -> u64 {
        let this = self.clone();
        let taken = blocking(move || {
            let taken = this.ctx.store.ids().into_iter().filter_map(|id| {
                let dir = this.ctx.plans.get(&id).ok()?.backup.dir?;
                let home = this.open(&id, &dir).ok()?;
                Some(home.auto_listing().ok()?.bytes + home.full_listing().ok()?.bytes)
            });
            Ok(taken.sum())
        });
        taken.await.unwrap_or(0)
    }

    /// Deletes what is over the limit of all servers, if there is one. The caller
    /// has the turn of no server, and its backup is made whatever comes of this.
    ///
    /// One at a time: the next one waits here, and then counts anew what this one
    /// left. Otherwise both would delete for what only one of them saw.
    ///
    /// Of a server whose newest backup was not found whole in this run of the app nothing
    /// goes. If something of it is to, that one is read first, behind this, unless only the
    /// lists are looked at: not if it `reads`.
    pub(crate) async fn tidy_all(self: &Arc<Self>, reads: bool) {
        let this = self.clone();
        let tidied = blocking(move || {
            let _one = locked(&this.tidying);
            // As the settings have it whenever it is asked for.
            let limit = || this.total_limit(this.ctx.store.settings().backups_limit_gb);
            let (gone, unread) = this.over_total_limit(&limit);
            if gone > 0 {
                this.has_changed();
            }
            Ok(unread)
        });
        match tidied.await {
            Ok(unread) if reads => unread.iter().for_each(|id| self.look_for_limit(id)),
            Ok(_) => {}
            Err(_) => tracing::warn!("the tidying of the backups of all servers broke off"),
        }
    }

    /// Deletes the automatic backups that are over the limit of all servers,
    /// and tells how many are gone, and of which servers none could go before their
    /// newest was read.
    ///
    /// One server is looked at after the other, each under its turn, so that never
    /// two turns are held. `limit` gives the limit as it is now, in bytes, and is
    /// asked again before each backup that goes: once there is none, nothing more
    /// does, and once it is another, nothing more of what was over the one before.
    fn over_total_limit(&self, limit: &dyn Fn() -> Option<u64>) -> (usize, Vec<String>) {
        let Some(first) = limit() else {
            return (0, Vec::new());
        };
        let (mut all, mut others) = self.counted_all();
        let too_much = over_all(&all, others.values().sum(), first);
        let mut servers: Vec<&String> = Vec::new();
        for (server, _) in &too_much {
            if !servers.contains(&server) {
                servers.push(server);
            }
        }
        let (mut gone, mut unread) = (0, Vec::new());
        for server in servers {
            // The user may have taken it away or raised it meanwhile.
            let Some(planned) = limit() else {
                break;
            };
            // Looked at again, now that nothing else changes it: what was seen
            // before may be gone, be kept or be its newest by now.
            let was = all.iter().find(|(id, _)| id == server);
            let was = was.map(|(_, weight)| weight.clone());
            let deleted = self.counted(server, |home, other| {
                let mut known = home.know().ok()?;
                let weight = unless_later(home.weight_known(&mut known).ok()??);
                if !known.is_newest_read(home) {
                    unread.push(server.clone());
                }
                if home.proof().is_none() {
                    return Some((0, was));
                }
                all.retain(|(id, _)| id != server);
                all.push((server.clone(), weight.clone()));
                others.insert(server.clone(), other);
                let mut deleted = 0;
                for (of, backup) in over_all(&all, others.values().sum(), planned) {
                    if &of != server {
                        continue;
                    }
                    (self.options.on_step)(Step::Deleting);
                    // And also since the one before went.
                    if limit() != Some(planned) {
                        break;
                    }
                    // One that cannot be deleted does not keep the others.
                    match home.delete_auto_known(&mut known, &backup) {
                        Ok(()) => deleted += 1,
                        Err(error) => {
                            tracing::warn!(server = %server, kind = kind(&error), "cannot delete a backup");
                        }
                    }
                }
                if deleted == 0 {
                    return Some((deleted, Some(weight)));
                }
                sweep(home);
                // What is left of it counts for the servers that follow.
                Some((deleted, self.weight_of(home, false)))
            });
            all.retain(|(id, _)| id != server);
            match deleted {
                Some((deleted, Some(left))) => {
                    gone += deleted;
                    all.push((server.clone(), left));
                }
                // It is no longer counted, so less is over for those that follow.
                Some((deleted, None)) => {
                    gone += deleted;
                    others.remove(server);
                }
                None => {
                    others.remove(server);
                }
            }
        }
        (gone, unread)
    }

    /// Gives `then` the backup folder of a server and what it takes beside the pieces
    /// of its automatic backups, under its turn. `None` of a server that is neither counted nor touched:
    /// its turn cannot be had at once, it has no backups, its folder is away, not
    /// all of its lists can be read, or a backup is put back into its folder,
    /// wherever that is now, and what was there may be only in these.
    fn counted<T>(&self, id: &str, then: impl FnOnce(&Home, u64) -> Option<T>) -> Option<T> {
        let desk = self.desk(id);
        let _turn = desk.turn.try_lock().ok()?;
        let server = self.ctx.store.dir(id)?;
        // Also while its folder is away, of which nothing is asked.
        let state = &self.ctx.paths.state;
        if exchange::is_open(state, id) || exchange::is_unfinished(state, id, &server) {
            return None;
        }
        let dir = self.ctx.plans.get(id).ok()?.backup.dir?;
        let home = self.open(id, &dir).ok()?;
        let other = beside_pieces(&home).ok()?;
        then(&home, other)
    }

    /// The automatic backups of a server as the limit of all servers weighs them,
    /// `as_if` the newest were found whole. `None` while not all of its lists can be read.
    fn weight_of(&self, home: &Home, as_if: bool) -> Option<Weight> {
        let weight = home.weight_as(&HashSet::new(), None, as_if).ok()??;
        Some(unless_later(weight))
    }
}

/// One from later than now says that the clock was set back. Then their dates tell
/// neither which is the newest nor which was made before the last restore, so all are
/// counted and none of them goes.
fn unless_later(mut weight: Weight) -> Weight {
    let now = SystemTime::now();
    if weight.latest.is_some_and(|latest| latest > now) {
        weight.may_go.clear();
    }
    weight
}

/// A server that is read for a copy of it, until this is dropped.
struct Reading {
    read: Arc<watch::Sender<HashSet<String>>>,
    id: String,
}

impl Reading {
    fn begin(read: &Arc<watch::Sender<HashSet<String>>>, id: &str) -> Reading {
        read.send_modify(|read| {
            read.insert(id.to_string());
        });
        Reading {
            read: read.clone(),
            id: id.to_string(),
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.read.send_modify(|read| {
            read.remove(&self.id);
        });
    }
}

/// How a server is when it can be copied.
enum Found<'a> {
    Off(Changing<'a>),
    /// Which run, and since when.
    Running(u64, SystemTime),
}

type Take<'a, T> = dyn Fn(&Server, &Worlds, bool, SystemTime, &Progress) -> Result<T> + 'a;

/// One kind of backup.
struct Copying<'a, T> {
    /// Whether its progress counts every byte twice.
    reads_back: bool,
    /// The world a server that was stopped for this was started with.
    ran: Option<&'a str>,
    /// Makes it, being told whether the server runs and when it began.
    take: &'a Take<'a, T>,
    /// Deletes it.
    discard: &'a dyn Fn(&T) -> Result<()>,
}

/// Runs `work` where it may wait. It goes on if this is let go of.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|_| Err(broke_off()))
}

fn broke_off() -> Error {
    Error::Io {
        path: PathBuf::new(),
        source: io::Error::other("the work on the backups broke off"),
    }
}

/// What the log gets of an error: neither a path nor a name.
fn kind(error: &Error) -> String {
    match error {
        Error::Io { source, .. } => source.kind().to_string(),
        _ => "not of the disk".to_string(),
    }
}

/// Removes what nobody uses. If that fails it is done the next time.
fn sweep(home: &Home) {
    if let Err(error) = home.sweep() {
        tracing::warn!(kind = kind(&error), "cannot tidy the pieces of the backups");
    }
}

/// What the backups take beside the pieces of the automatic ones.
fn beside_pieces(home: &Home) -> Result<u64> {
    let lists = pieces::entries(&lists_of(home.dir()))?;
    let lists: u64 = lists.iter().map(|(_, bytes)| bytes).sum();
    Ok(home.full_listing()?.bytes + lists)
}

fn lists_of(dir: &Path) -> PathBuf {
    dir.join("auto").join("lists")
}

fn pieces_of(dir: &Path) -> PathBuf {
    dir.join("auto").join("pieces")
}

/// The size of the files of the worlds that are not as they were at the last
/// backup, which is `newest`.
fn changed_bytes(
    newest: Option<&Newest>,
    home: &Home,
    server: &Server,
    worlds: &Worlds,
) -> Result<u64> {
    let there = pieces::look(&pieces_of(home.dir()))?.pieces.into_iter();
    let there = there.filter(|piece| piece.bytes > 1);
    let there: HashSet<PieceId> = there.map(|piece| piece.id).collect();
    let root = resolved(&server.dir)?;
    let files = walk(&root, &worlds.folders)?.files;
    Ok(Newest::changed(newest, &root, &files, &there))
}

/// The size of all files of a server.
pub(crate) fn whole_bytes(server: &Server) -> Result<u64> {
    let files = walk(&resolved(&server.dir)?, &[String::new()])?.files;
    Ok(files.iter().map(|(_, seen)| seen.size).sum())
}

/// Whether two paths lead to the same folder, however they are written.
fn is_same_folder(a: &Path, b: &Path) -> bool {
    let real = |path: &Path| std::fs::canonicalize(path).ok();
    a == b || real(a).is_some_and(|a| real(b) == Some(a))
}

/// A backup folder that is not in use yet. Dropping it takes back what was made
/// there, unless its home was taken.
struct NewHome {
    dir: PathBuf,
    home: Option<Arc<Home>>,
    had_record: bool,
    /// What was put there.
    files: Vec<(PathBuf, Identity)>,
    /// The folders that were made in it, held so that they stay the plain
    /// folders they are while files are put there or taken back. Let go before
    /// the empty ones are removed.
    held: HashMap<PathBuf, File>,
    /// Those still empty go when this is dropped.
    folders: NewFolders,
}

impl NewHome {
    /// Makes `folder`, which is in it, and holds it with those it is in.
    fn make_folder(&mut self, folder: &Path) -> Result<()> {
        self.folders
            .make(folder)
            .map_err(|error| unwritten(folder, error))?;
        let within = folder.ancestors().take_while(|above| *above != self.dir);
        for folder in within {
            if !self.held.contains_key(folder)
                && let Some(held) = hold_folder(folder)?
            {
                self.held.insert(folder.to_path_buf(), held);
            }
        }
        Ok(())
    }
}

impl NewHome {
    /// Writes a file where none is: one that is there is [`Error::Exists`] and stays.
    fn put(&mut self, target: &Path, bytes: &[u8]) -> Result<()> {
        let staged = stage(target, bytes).map_err(|error| match error {
            Error::Io { path, source } => unwritten(&path, source),
            error => error,
        })?;
        self.publish(staged, target)
    }

    /// Gives a file that was written its name, unless another has it.
    fn publish(&mut self, staged: NamedTempFile, target: &Path) -> Result<()> {
        let failed = |error| unwritten(target, error);
        let to = long_path(target).map_err(failed)?;
        // Only this very file goes again if the move fails, and not what another puts in
        // its place. So it is asked who it is before it has its name.
        let file = staged.as_file().try_clone().map_err(failed)?;
        #[cfg(test)]
        if let Some(error) = crate::files::handles::testing::fails(target) {
            return Err(failed(error));
        }
        let known = thing_of(&file).map_err(failed)?;
        let staged = staged.into_temp_path();
        patiently(HELD_LIMIT, || move_new(&staged, &to))?;
        self.files.push((target.to_path_buf(), known));
        // Until here it was open, so that nothing else could get its number.
        drop(file);
        #[cfg(test)]
        tests::published(target);
        Ok(())
    }
}

impl Drop for NewHome {
    fn drop(&mut self) {
        let Some(home) = self.home.take() else {
            return;
        };
        let mut are_gone = true;
        let files = std::mem::take(&mut self.files).into_iter();
        remove_named(files, |_, gone| are_gone &= gone);
        // It holds its record.
        drop(home);
        // Without that what is left would be nobody's, and in the way of the next move.
        if !self.had_record && are_gone {
            let _ = std::fs::remove_file(self.dir.join(RECORD));
        }
    }
}

/// The files of a backup folder that the app has made there. Nothing else goes along
/// or is removed.
struct Parts {
    pieces: Vec<PieceFile>,
    /// The whole backups that are of the server.
    zips: Vec<(String, u64)>,
    /// The lists and the marks of those that are kept.
    lists: Vec<ToMove>,
    /// Which file each of them was when it was copied: only that one is removed.
    seen: HashMap<PathBuf, Identity>,
    /// The pieces that are bad in both folders, of which none was copied.
    bad: HashSet<PieceId>,
}

impl Parts {
    /// Fails if a backup of ours there cannot be read: it would be left behind.
    fn of(home: &Home) -> Result<Parts> {
        Ok(Parts {
            lists: home.lists_to_move()?,
            pieces: pieces::look_to_move(&pieces_of(home.dir()))?.pieces,
            zips: home.full_to_move()?,
            seen: HashMap::new(),
            bad: HashSet::new(),
        })
    }

    fn bytes(&self) -> u64 {
        let pieces = self.pieces.iter().map(|piece| piece.bytes);
        let zips = self.zips.iter().map(|(_, bytes)| *bytes);
        let lists = self.lists.iter().map(|list| list.bytes);
        pieces.chain(zips).chain(lists).sum()
    }

    /// Copies all of it. The lists come last: one that is there has its pieces.
    fn copy(&mut self, from: &Home, new: &mut NewHome, job: &Job) -> Result<()> {
        let to = new.dir.clone();
        let (mut seen, mut bad) = (HashMap::new(), HashSet::new());
        let total = 2 * self.bytes();
        let mut done = 0;
        let mut count = |bytes: u64| {
            done += bytes;
            job.show(done, total, false);
        };
        for piece in &self.pieces {
            job.check()?;
            // As the app names it, whatever letters it has here.
            let name = piece.id.to_string();
            let folder = pieces_of(&to).join(&name[..2]);
            let target = folder.join(&name);
            // From when they were here before.
            let is_whole = pieces::read(&pieces_of(&to), piece.id)?.is_some();
            let unread = |error| unwritten(&piece.path, error);
            let file = File::open(&piece.path).map_err(unread)?;
            seen.insert(piece.path.clone(), id_of(&file).map_err(unread)?);
            if !is_whole {
                // No more than a piece is, whatever has its name.
                let bytes = pieces::read_open(file, pieces::PIECE as u64 + 1).map_err(unread)?;
                new.make_folder(&folder)?;
                // One that is bad there may be of a backup that stays there: it is mended
                // by this, and not taken away again. One that is bad here mends nothing.
                match new.put(&target, &bytes) {
                    Err(Error::Exists { .. }) if pieces::is_sound(&bytes, piece.id) => {
                        write_atomic(&target, &bytes)?;
                    }
                    Err(Error::Exists { .. }) => _ = bad.insert(piece.id),
                    put => put?,
                }
            }
            count(piece.bytes);
        }
        for (name, _) in &self.zips {
            let folder = to.join("manual");
            new.make_folder(&folder)?;
            let (source, target) = (from.dir().join("manual").join(name), folder.join(name));
            let unread = |error| unwritten(&source, error);
            let mut reader = File::open(&source).map_err(unread)?;
            seen.insert(source.clone(), id_of(&reader).map_err(unread)?);
            if is_there(&target) {
                if !is_same_file(&source, &target)? {
                    return Err(Error::Exists { name: name.clone() });
                }
                count(std::fs::metadata(&target).map_or(0, |meta| meta.len()));
                continue;
            }
            let mut part = part_in(&folder, UNFINISHED)?;
            let mut buffer = vec![0; CHUNK];
            loop {
                job.check()?;
                let length = reader.read(&mut buffer).map_err(unread)?;
                if length == 0 {
                    break;
                }
                part.write_all(&buffer[..length])
                    .map_err(|error| unwritten(&target, error))?;
                count(length as u64);
            }
            part.as_file()
                .sync_all()
                .map_err(|error| unwritten(&target, error))?;
            new.publish(part, &target)?;
        }
        // The marks before the lists they are for.
        let marks = self.lists.iter().filter(|list| list.is_mark);
        let lists = self.lists.iter().filter(|list| !list.is_mark);
        for list in marks.chain(lists) {
            job.check()?;
            let folder = lists_of(&to);
            new.make_folder(&folder)?;
            let (source, target) = (&list.source, folder.join(&list.name));
            seen.insert(source.clone(), identity(source)?);
            if list.is_mark {
                // Made anew: what the one here holds is not read.
                match is_there(&target) {
                    true if !is_mark(&target) => {
                        let name = list.name.clone();
                        return Err(Error::Exists { name });
                    }
                    true => {}
                    false => new.put(&target, b"")?,
                }
            } else if !is_there(&target) {
                // No more than a list is, and only what is one, whatever has
                // become of the file since it was looked at.
                let bytes = match list.is_damaged {
                    true => pieces::read_within(source, super::auto::MAX_LIST)
                        .map_err(|error| unwritten(source, error))?,
                    false => list_to_move(source, &list.name)?,
                };
                new.put(&target, &bytes)?;
            } else if !is_same_file(source, &target)? {
                let name = list.name.clone();
                return Err(Error::Exists { name });
            }
            count(list.bytes);
        }
        (self.seen, self.bad) = (seen, bad);
        Ok(())
    }

    /// Reads all that was copied: every piece has to be what its name says, and every
    /// file of a zip what its sum does.
    fn check(&self, from: &Home, new: &NewHome, job: &Job) -> Result<()> {
        let home = new.home.as_ref().expect("it is not in use yet");
        let total = 2 * self.bytes();
        let mut done = self.bytes();
        for piece in &self.pieces {
            job.check()?;
            // One that was damaged before is so here too, and is found again here.
            let there = pieces_of(home.dir());
            if !self.bad.contains(&piece.id)
                && !pieces::is_on_drive(&there, piece.id)?
                && !pieces::is_same_on_drive(&piece.path, &there, piece.id)
            {
                return Err(Error::BackupDamaged(piece.id.to_string()));
            }
            done += piece.bytes;
            job.show(done, total, false);
        }
        for (name, bytes) in &self.zips {
            let mut contents = home.full_contents(name)?;
            for entry in 0..contents.entries().len() {
                job.check()?;
                contents.copy(entry, &mut io::sink())?;
            }
            done += bytes;
            job.show(done, total, false);
        }
        for list in &self.lists {
            let copied = lists_of(home.dir()).join(&list.name);
            let arrived = match list.is_mark {
                true => is_mark(&copied),
                false => {
                    let copied = past::read_within(&copied, super::auto::MAX_LIST);
                    let list = pieces::read_within(&list.source, super::auto::MAX_LIST);
                    matches!((list, copied), (Ok(list), Ok(copied)) if list == copied)
                }
            };
            if !arrived {
                return Err(Error::BackupDamaged(list.name.clone()));
            }
        }
        // Every backup that was read here is read there, kept as it was.
        let (here, there) = (from.auto_listing()?, home.auto_listing()?);
        let arrived = |one: &BackupInfo| there.backups.contains(one);
        match here.backups.iter().find(|one| !arrived(one)) {
            Some(one) => Err(Error::BackupDamaged(one.id.clone())),
            None => Ok(()),
        }
    }

    /// Removes it from the folder it was in, and the folder's record if nothing of
    /// the backups is left there. What cannot be removed stays: it is only in the way.
    /// `held` are the folders of its automatic backups, which stay what they are
    /// until the files are gone from them.
    fn remove(self, from: Arc<Home>, held: Vec<File>) {
        let dir = from.dir().to_path_buf();
        let (lists, pieces, manual) = (lists_of(&dir), pieces_of(&dir), dir.join("manual"));
        let mut files: Vec<PathBuf> = self.lists.into_iter().map(|list| list.source).collect();
        files.extend(self.zips.iter().map(|(name, _)| manual.join(name)));
        let stored: Vec<PathBuf> = self.pieces.into_iter().map(|piece| piece.path).collect();
        let folders = stored.iter().filter_map(|piece| piece.parent());
        let folders: HashSet<PathBuf> = folders.map(Path::to_path_buf).collect();
        let mut left = 0;
        // Each from its folder, which is held meanwhile, and only the file that
        // was copied: what another put in its place stays.
        let seen = self.seen;
        let mut remove = |files: Vec<PathBuf>| {
            let files = files.into_iter().filter_map(|file| {
                let id = seen.get(&file).copied();
                left += usize::from(id.is_none());
                Some((file, id?))
            });
            let mut stayed = 0;
            remove_seen(files, |_, gone| stayed += usize::from(!gone));
            left += stayed;
        };
        // The lists first, so that none is there without its pieces: if one stays, they
        // stay too.
        remove(files);
        match from.has_lists() {
            Ok(false) => remove(stored),
            _ => left += stored.len(),
        }
        // A folder that is held cannot be removed.
        drop(held);
        if left > 0 {
            tracing::warn!(
                left,
                "some of the backups that were moved stay in the old folder too"
            );
        }
        // Only empty ones go.
        for folder in folders {
            let _ = std::fs::remove_dir(folder);
        }
        let parts = [pieces, lists, dir.join("auto"), manual];
        for folder in &parts {
            let _ = std::fs::remove_dir(folder);
        }
        if parts.iter().any(|folder| is_there(folder)) {
            return;
        }
        drop(from);
        // Someone may still be reading what was there.
        let end = Instant::now() + HOME_LIMIT;
        while std::fs::remove_file(dir.join(RECORD)).is_err() && Instant::now() < end {
            std::thread::sleep(POLL);
        }
        // Another folder is the user's own.
        if dir
            .parent()
            .is_some_and(|parent| parent.ends_with(BACKUPS_DIR))
        {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

fn is_there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn is_same_file(a: &Path, b: &Path) -> Result<bool> {
    let open = |path: &Path| {
        let file = File::open(path).and_then(|file| Ok((file.metadata()?.len(), file)));
        file.map_err(|error| unwritten(path, error))
    };
    let ((size, mut a_file), (other_size, mut b_file)) = (open(a)?, open(b)?);
    if size != other_size {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0; CHUNK], vec![0; CHUNK]);
    loop {
        let length = super::auto::fill(&mut a_file, &mut left).map_err(|e| unwritten(a, e))?;
        let other = super::auto::fill(&mut b_file, &mut right).map_err(|e| unwritten(b, e))?;
        if left[..length] != right[..other] {
            return Ok(false);
        }
        if length == 0 {
            return Ok(true);
        }
    }
}

/// The jobs, for whoever watches or stops them.
#[derive(Default)]
struct Board {
    views: watch::Sender<Vec<BackupJob>>,
    cancels: Mutex<HashMap<u64, CancellationToken>>,
    last_id: AtomicU64,
    /// Those no one has asked for yet.
    failed: Mutex<Vec<BackupJob>>,
    /// Why each automatic backup that failed was made, by its job, until it is
    /// taken: see [`Backups::take_cause`].
    causes: Mutex<HashMap<u64, Cause>>,
}

/// Whether a job is in the way of starting the server, see
/// [`Backups::until_free`].
fn holds_starts(jobs: &[BackupJob], id: &str) -> bool {
    let fetches = |job: &BackupJob| {
        matches!(job.work, Work::Core | Work::Pack) && job.stage == Stage::Fetching
    };
    jobs.iter()
        .any(|job| job.server_id == id && matches!(job.state, JobState::Active) && !fetches(job))
}

fn is_busy(jobs: &[BackupJob], id: &str) -> bool {
    jobs.iter()
        .any(|job| job.server_id == id && matches!(job.state, JobState::Active))
}

/// The latest run of a server that some work ended for itself.
#[derive(Debug, Clone, Copy)]
struct Ended {
    run: u64,
    is_over: bool,
    has_backup: bool,
}

type OwnStops = watch::Sender<HashMap<String, Ended>>;

/// Held by work that ends a run of a server for itself, from before that until the
/// work is over, whatever came of it. It backs the server up itself then: the backup
/// at a stop is made only if it did not.
pub struct OwnStop {
    all: Arc<OwnStops>,
    id: String,
    run: u64,
}

impl OwnStop {
    /// The server was backed up as it had ended, or nothing of it is owed that.
    pub fn has_backup(&self) {
        self.change(|ended| ended.has_backup = true);
    }

    fn change(&self, change: impl FnOnce(&mut Ended)) {
        self.all.send_if_modified(|all| {
            let ended = all.get_mut(&self.id).filter(|one| one.run == self.run);
            ended.map(change).is_some()
        });
    }
}

impl Drop for OwnStop {
    fn drop(&mut self) {
        self.change(|ended| ended.is_over = true);
    }
}

/// Told the bytes that are had and all there are to have, from any thread.
pub(crate) type Shows = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// A job that goes on. If it is dropped before its end it was given up or broke off.
pub(crate) struct Job {
    board: Arc<Board>,
    id: u64,
    pub(crate) cancel: CancellationToken,
    /// When the watchers heard of it last.
    shown: Mutex<Option<Instant>>,
    own_stop: Mutex<Option<OwnStop>>,
    /// It has told the server to stop.
    told: AtomicBool,
    /// Why, if it is an automatic backup.
    cause: Mutex<Option<Cause>>,
    has_ended: bool,
}

impl Job {
    fn begin(board: &Arc<Board>, server: &str, work: Work) -> Job {
        let id = board.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let cancel = CancellationToken::new();
        locked(&board.cancels).insert(id, cancel.clone());
        board.views.send_modify(|jobs| {
            let is_active = |job: &BackupJob| matches!(job.state, JobState::Active);
            jobs.retain(|job| job.server_id != server || is_active(job));
            jobs.push(BackupJob {
                id,
                server_id: server.to_string(),
                work,
                stage: Stage::Waiting,
                done: 0,
                total: None,
                state: JobState::Active,
            });
        });
        Job {
            board: board.clone(),
            id,
            cancel,
            shown: Mutex::default(),
            own_stop: Mutex::default(),
            told: AtomicBool::new(false),
            cause: Mutex::default(),
            has_ended: false,
        }
    }

    pub(super) fn made_for(&self, cause: Cause) {
        *locked(&self.cause) = Some(cause);
    }

    /// The run of the server that it stops for itself.
    pub(super) fn stops(&self, stop: OwnStop) {
        *locked(&self.own_stop) = Some(stop);
    }

    pub(super) fn told_to_stop(&self) {
        self.told.store(true, Ordering::Relaxed);
    }

    /// Whether the server was told to stop by it: not where that ended by
    /// itself right before.
    pub(crate) fn has_stopped(&self) -> bool {
        self.told.load(Ordering::Relaxed)
    }

    fn has_backup(&self) {
        if let Some(stop) = &*locked(&self.own_stop) {
            stop.has_backup();
        }
    }

    /// A job that the list of the backups does not show, since something else
    /// does, and that `cancel` stops.
    fn unlisted(cancel: CancellationToken) -> Job {
        Job {
            // One of its own, which nobody watches.
            board: Arc::default(),
            id: 0,
            cancel,
            shown: Mutex::default(),
            own_stop: Mutex::default(),
            told: AtomicBool::new(false),
            cause: Mutex::default(),
            has_ended: false,
        }
    }

    /// Shows how far the job is while something is had for it, as `show`
    /// does, from wherever that is done.
    fn shows(&self) -> Shows {
        let (board, id) = (self.board.clone(), self.id);
        let shown = Mutex::new(None::<Instant>);
        Arc::new(move |done, total| {
            let mut shown = locked(&shown);
            let is_new = shown.is_none_or(|shown| shown.elapsed() >= SHOW);
            if !is_new && done < total {
                return;
            }
            *shown = Some(Instant::now());
            board.views.send_if_modified(|jobs| {
                let job = jobs.iter_mut().find(|job| job.id == id);
                // Only while it is had: what comes after counts for itself.
                let job = job.filter(|job| job.stage == Stage::Fetching);
                let is_there = job.is_some();
                if let Some(job) = job {
                    (job.done, job.total) = (done, Some(total));
                }
                is_there
            });
        })
    }

    /// Fails once the user has stopped it.
    pub(crate) fn check(&self) -> Result<()> {
        match self.cancel.is_cancelled() {
            true => Err(Error::Cancelled),
            false => Ok(()),
        }
    }

    /// Fails once the user has stopped it, and else nobody can any more: for
    /// what goes to its end or back from here on. The two are one step, so
    /// that nobody is told that it is stopped when it goes on.
    pub(crate) fn last_look(&self) -> Result<()> {
        {
            let mut cancels = locked(&self.board.cancels);
            self.check()?;
            cancels.remove(&self.id);
        }
        self.stage(Stage::Swapping);
        Ok(())
    }

    pub(crate) fn stage(&self, stage: Stage) {
        *locked(&self.shown) = None;
        self.update(|job| {
            job.stage = stage;
            job.done = 0;
            job.total = None;
        });
    }

    /// Shows how far it is, but not every time, and tells whether it did. What
    /// `reads_back` counts every byte twice, and checks in the second half.
    pub(crate) fn show(&self, done: u64, total: u64, reads_back: bool) -> bool {
        let mut shown = locked(&self.shown);
        let is_new = shown.is_none_or(|shown| shown.elapsed() >= SHOW);
        if !is_new && done < total {
            return false;
        }
        *shown = Some(Instant::now());
        self.update(|job| {
            job.done = done;
            job.total = Some(total);
            if reads_back && done > total / 2 {
                job.stage = Stage::Checking;
            }
        });
        true
    }

    /// There was nothing to do, so nobody need see it.
    pub(super) fn forget(&self) {
        self.board
            .views
            .send_modify(|jobs| jobs.retain(|job| job.id != self.id));
    }

    fn end(mut self, failure: Option<&Error>) {
        self.has_ended = true;
        if failure.is_none() {
            self.has_backup();
        }
        self.finish(match failure {
            None => JobState::Done,
            Some(Error::Cancelled) => JobState::Cancelled,
            Some(error) => JobState::Failed(Arc::new(again(error))),
        });
    }

    fn finish(&self, state: JobState) {
        locked(&self.board.cancels).remove(&self.id);
        self.update(|job| {
            job.state = state;
            // Before anyone hears that it is over.
            if matches!(job.state, JobState::Failed(_)) {
                if let Some(cause) = locked(&self.cause).clone() {
                    locked(&self.board.causes).insert(job.id, cause);
                }
                locked(&self.board.failed).push(job.clone());
            }
        });
    }

    fn update(&self, change: impl FnOnce(&mut BackupJob)) {
        self.board.views.send_if_modified(|jobs| {
            let job = jobs.iter_mut().find(|job| job.id == self.id);
            let is_there = job.is_some();
            if let Some(job) = job {
                change(job);
            }
            is_there
        });
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !self.has_ended {
            self.finish(match std::thread::panicking() {
                true => JobState::Failed(Arc::new(broke_off())),
                false => JobState::Cancelled,
            });
        }
    }
}

/// The same error for the list of the jobs: whoever asked gets it too, and it cannot
/// be copied as it is.
fn again(error: &Error) -> Error {
    match error {
        Error::Io { path, source } => Error::Io {
            path: path.clone(),
            source: match source.raw_os_error() {
                Some(code) => io::Error::from_raw_os_error(code),
                None => source.kind().into(),
            },
        },
        Error::Json { path, source } => Error::Json {
            path: path.clone(),
            source: serde::de::Error::custom(source),
        },
        Error::Cancelled => Error::Cancelled,
        Error::DiskFull { need } => Error::DiskFull { need: *need },
        Error::NoRoom { need, free } => Error::NoRoom {
            need: *need,
            free: *free,
        },
        Error::UnknownServer(id) => Error::UnknownServer(id.clone()),
        Error::OtherServer(dir) => Error::OtherServer(dir.clone()),
        Error::Busy(id) => Error::Busy(id.clone()),
        Error::AlreadyRunning(id) => Error::AlreadyRunning(id.clone()),
        Error::RunsElsewhere(id) => Error::RunsElsewhere(id.clone()),
        Error::ChangedOnDisk(path) => Error::ChangedOnDisk(path.clone()),
        Error::PathTooLong(dir) => Error::PathTooLong(dir.clone()),
        Error::BadValue { key, reason } => Error::BadValue {
            key: key.clone(),
            reason,
        },
        Error::NoWorldInBackup => Error::NoWorldInBackup,
        Error::WorldOfOtherKind(instead) => Error::WorldOfOtherKind(*instead),
        Error::RestoreUnfinished(id) => Error::RestoreUnfinished(id.clone()),
        Error::CommandsWaiting(id) => Error::CommandsWaiting(id.clone()),
        Error::ConsoleClosed(id) => Error::ConsoleClosed(id.clone()),
        Error::CannotPauseSaving(id) => Error::CannotPauseSaving(id.clone()),
        Error::NotSaved(id) => Error::NotSaved(id.clone()),
        Error::SavingMayBeOff(id) => Error::SavingMayBeOff(id.clone()),
        Error::BackupPlace(why) => Error::BackupPlace(*why),
        // With the folder, for whoever offers to have it given.
        Error::NeedsRights { folder, what } => Error::NeedsRights {
            folder: folder.clone(),
            what: *what,
        },
        Error::NoRights(why) => Error::NoRights(*why),
        Error::NoWorld => Error::NoWorld,
        Error::WorldIsLink(name) => Error::WorldIsLink(name.clone()),
        Error::WorldChanging(name) => Error::WorldChanging(name.clone()),
        Error::BackupDamaged(name) => Error::BackupDamaged(name.clone()),
        Error::BackupKept => Error::BackupKept,
        Error::UnknownBackup(id) => Error::UnknownBackup(id.clone()),
        Error::BadName(name) => Error::BadName(name.clone()),
        Error::NameUnkept(name) => Error::NameUnkept(name.clone()),
        Error::NamesAlike(name) => Error::NamesAlike(name.clone()),
        Error::WorldLoadsPrograms(name) => Error::WorldLoadsPrograms(name.clone()),
        Error::InUse { name } => Error::InUse { name: name.clone() },
        Error::Exists { name } => Error::Exists { name: name.clone() },
        Error::PackBlocked { name } => Error::PackBlocked { name: name.clone() },
        Error::Link { name } => Error::Link { name: name.clone() },
        Error::Changed { name } => Error::Changed { name: name.clone() },
        Error::CoreChangeRefused(why) => Error::CoreChangeRefused(why.clone()),
        Error::CoreUnsettled(id) => Error::CoreUnsettled(id.clone()),
        Error::ContentWaits(id) => Error::ContentWaits(id.clone()),
        Error::PackUnsettled(id) => Error::PackUnsettled(id.clone()),
        Error::BadPack => Error::BadPack,
        Error::PackWithoutMods => Error::PackWithoutMods,
        Error::BuildGone => Error::BuildGone,
        Error::PackOfAnother => Error::PackOfAnother,
        Error::HashMismatch { file } => Error::HashMismatch { file: file.clone() },
        Error::Offline => Error::Offline,
        Error::NothingToStart => Error::NothingToStart,
        // None of the others comes from the work on backups.
        other => Error::Io {
            path: PathBuf::new(),
            source: io::Error::other(other.to_string()),
        },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{LazyLock, mpsc};

    use tokio::runtime::{Handle, Runtime};

    use super::*;
    use crate::backup::MayStop;
    use crate::catalog::Catalog;
    use crate::http::Http;
    use crate::java::JavaStore;
    use crate::jobs::Jobs;
    use crate::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
    use crate::paths::Paths;
    use crate::plans::PlanStore;
    use crate::rights::testing::{self, Locked};
    use crate::store::Store;

    /// The files that another program exchanges as soon as they have their names.
    static EXCHANGED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    pub(super) fn published(target: &Path) {
        if locked(&EXCHANGED).iter().any(|of| of == target) {
            std::fs::remove_file(target).unwrap();
            std::fs::write(target, "theirs").unwrap();
        }
    }

    /// The folders for servers where it is certain that nobody was on one.
    static IDLE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    pub(super) fn is_idle(servers: &Path) -> bool {
        locked(&IDLE).iter().any(|of| of == servers)
    }

    pub(in crate::backup) fn say_nobody_comes(backups: &Backups) {
        locked(&IDLE).push(backups.ctx.paths.servers.clone());
    }

    /// A folder that was made for backups that are moved.
    fn new_home(place: &Path, server: &Server) -> NewHome {
        NewHome {
            dir: place.to_path_buf(),
            home: Some(Arc::new(Home::create(place, server).unwrap())),
            had_record: false,
            files: Vec::new(),
            held: HashMap::new(),
            folders: NewFolders::default(),
        }
    }

    /// Another program put something there since the move looked, or in the place of what
    /// had just got its name. While something of it stays, the folder has an owner:
    /// otherwise no move to it could be tried again.
    #[test]
    fn a_move_replaces_nothing_and_takes_away_only_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::backup::auto::a_server(dir.path());
        let place = dir.path().join("new");
        let mut new = new_home(&place, &server);
        let [theirs, ours, exchanged, at_once] =
            ["theirs", "ours", "exchanged", "at once"].map(|name| place.join(name));
        std::fs::write(&theirs, "theirs").unwrap();
        let refused = new.put(&theirs, b"ours");
        assert!(matches!(refused, Err(Error::Exists { .. })), "{refused:?}");
        new.put(&ours, b"ours").unwrap();
        new.put(&exchanged, b"ours").unwrap();
        std::fs::remove_file(&exchanged).unwrap();
        std::fs::write(&exchanged, "theirs").unwrap();
        locked(&EXCHANGED).push(at_once.clone());
        new.put(&at_once, b"ours").unwrap();
        drop(new);
        assert!(!ours.exists());
        for path in [theirs, exchanged, at_once] {
            assert_eq!(std::fs::read(path).unwrap(), b"theirs");
        }
        // The three and the record.
        assert_eq!(std::fs::read_dir(&place).unwrap().count(), 4);
    }

    #[test]
    fn a_folder_has_its_owner_until_all_that_was_moved_there_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::backup::auto::a_server(dir.path());
        for is_held in [false, true] {
            let place = dir.path().join(format!("{is_held}"));
            let mut new = new_home(&place, &server);
            let file = place.join("ours");
            new.put(&file, b"ours").unwrap();
            let held = is_held.then(|| {
                use std::os::windows::fs::OpenOptionsExt;
                let mut options = std::fs::OpenOptions::new();
                options.read(true).share_mode(0).open(&file).unwrap()
            });
            drop(new);
            drop(held);
            assert_eq!(file.exists(), is_held);
            assert_eq!(place.join(RECORD).exists(), is_held);
        }
    }

    /// Nobody could take it away again.
    #[test]
    fn a_file_that_cannot_be_told_from_others_gets_no_name() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::backup::auto::a_server(dir.path());
        let place = dir.path().join("new");
        let mut new = new_home(&place, &server);
        let file = place.join("ours");
        crate::files::handles::testing::fail_marks(&file, 1117, 1);
        assert!(new.put(&file, b"ours").is_err());
        assert_eq!(std::fs::read_dir(&place).unwrap().count(), 1);
        new.put(&file, b"ours").unwrap();
        drop(new);
        assert_eq!(std::fs::read_dir(&place).unwrap().count(), 0);
    }

    /// Such as one that was put there by hand while nothing of it was open.
    #[test]
    fn what_is_known_of_a_folder_says_nothing_of_another() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::backup::auto::a_server(dir.path());
        let desk = Desk::default();
        let open = |name: &str| {
            let mut home = Home::create(&dir.path().join(name), &server).unwrap();
            let folder = identity(home.dir()).ok();
            desk.remember(&mut home, folder);
            home.notes.clone()
        };
        let first = open("one");
        assert!(Arc::ptr_eq(&first, &open("one")));
        let other = open("two");
        assert!(!Arc::ptr_eq(&first, &other));
        assert!(Arc::ptr_eq(&other, &open("two")));
    }

    fn one_server(root: &Path) -> Arc<Backups> {
        one_server_with(Paths::with_roots(&root.join("home"), &root.join("local")))
    }

    /// An app with the server `a` in the folder for new servers.
    pub(crate) fn one_server_with(paths: Paths) -> Arc<Backups> {
        one_server_of(paths, Options::default())
    }

    fn ctx_of(paths: &Paths) -> CoreCtx {
        let http = Arc::new(Http::new(paths).unwrap());
        let store = Arc::new(Store::open(paths).unwrap());
        CoreCtx {
            paths: paths.clone(),
            contents: crate::content::Contents::new(
                paths,
                store.clone(),
                http.clone(),
                crate::content::modrinth::Modrinth::at(http.clone(), "http://127.0.0.1:1".into()),
            ),
            store,
            java: Arc::new(JavaStore::new(paths)),
            catalog: Catalog::open(paths, http.clone()),
            jobs: Arc::new(Jobs::new()),
            layout: Arc::new(crate::layout::LayoutStore::open(paths)),
            plans: Arc::new(PlanStore::open(paths)),
            cores: crate::cores::Cores::open(paths),
            reach: crate::reach::Reach::open(paths),
            http,
        }
    }

    fn one_server_of(paths: Paths, options: Options) -> Arc<Backups> {
        let ctx = ctx_of(&paths);
        let config = ServerConfig {
            schema: 1,
            id: "a".into(),
            name: "a".into(),
            kind: ServerKind::Paper,
            loader: None,
            game: "26.4.1".into(),
            build: "7".into(),
            java: JavaChoice::Auto,
            java_major: 25,
            memory_mb: 1024,
            jvm_args: String::new(),
            launch: LaunchSpec::Jar {
                file: "server.jar".into(),
            },
            color: 0,
            settings_ready: false,
        };
        ctx.store.add(&paths.servers.join("a"), &config).unwrap();
        app_of(ctx, options)
    }

    /// The app of [`one_server_quick`] opened anew, beside one that may be there still.
    pub(in crate::backup) fn opened_anew(root: &Path) -> Arc<Backups> {
        let paths = Paths::with_roots(&root.join("home"), &root.join("local"));
        app_of(ctx_of(&paths), Options::default())
    }

    fn app_of(ctx: CoreCtx, options: Options) -> Arc<Backups> {
        // Not every test here is one of tokio's.
        static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());
        let here = Handle::try_current().unwrap_or_else(|_| RUNTIME.handle().clone());
        let _here = here.enter();
        let supervisor = Supervisor::new(ctx.clone());
        Backups::with_options(ctx, supervisor, options)
    }

    /// One with a world, and backups of it, that waits for nothing long.
    pub(in crate::backup) fn one_server_quick(root: &Path) -> Arc<Backups> {
        one_server_with_room(root, |_| Some(u64::MAX))
    }

    /// [`one_server_quick`] on a drive with this much room.
    pub(in crate::backup) fn one_server_with_room(
        root: &Path,
        free: impl Fn(&Path) -> Option<u64> + Send + Sync + 'static,
    ) -> Arc<Backups> {
        let paths = Paths::with_roots(&root.join("home"), &root.join("local"));
        let options = Options {
            look_after: vec![Duration::from_millis(20); 3],
            once_more: Duration::ZERO,
            free_disk: Arc::new(free),
            ..Options::default()
        };
        let backups = one_server_of(paths, options);
        let world = backups.ctx.paths.servers.join("a/world");
        std::fs::create_dir_all(&world).unwrap();
        let level = format!("level in {}", root.display());
        std::fs::write(world.join("level.dat"), level).unwrap();
        let planned = backups.ctx.plans.change("a", |plans| {
            plans.backup.dir = Some(root.join("backups"));
            Ok(())
        });
        planned.unwrap();
        let server = backups
            .ctx
            .store
            .with_server("a", |server| Ok(server.clone()));
        drop(Home::create(&root.join("backups"), &server.unwrap()).unwrap());
        backups
    }

    /// What happens the next time a disk is asked whether this is the folder of a server.
    type Deed = Box<dyn FnOnce() + Send>;
    static ASKS: Mutex<Vec<(PathBuf, Deed)>> = Mutex::new(Vec::new());

    pub(super) fn asks(dir: &Path) {
        let deed = {
            let mut deeds = locked(&ASKS);
            let at = deeds.iter().position(|(of, _)| of == dir);
            at.map(|at| deeds.remove(at).1)
        };
        if let Some(deed) = deed {
            deed();
        }
    }

    /// Who works with the backups waits for the lock, and with it a copy of any server.
    #[tokio::test]
    async fn no_disk_is_asked_while_all_wait_for_the_folder_of_a_server() {
        let dir = tempfile::tempdir().unwrap();
        let backups = one_server_quick(dir.path());
        let (place, other) = (dir.path().join("backups"), dir.path().join("other"));
        let (is_free, frees) = std::sync::mpsc::channel();
        for asked in [&place, &other] {
            let (this, is_free) = (backups.clone(), is_free.clone());
            let deed = move || {
                let desk = this.desk("a");
                is_free.send(desk.home.try_lock().is_ok()).unwrap();
            };
            locked(&ASKS).push((asked.clone(), Box::new(deed)));
        }
        drop(backups.open("a", &place).unwrap());
        assert_eq!(frees.try_recv(), Ok(true));
        let plan = backups.ctx.plans.get("a").unwrap().backup;
        let moved = BackupPlan {
            dir: Some(other.clone()),
            ..plan
        };
        backups.set_plan("a", moved, false).await.unwrap();
        assert_eq!(frees.try_recv(), Ok(true));
        backups.all_looked_at().await;
    }

    /// The plan is written after it was read and before the folder is published.
    #[test]
    fn a_folder_that_is_not_the_plans_any_more_is_not_published() {
        let dir = tempfile::tempdir().unwrap();
        let backups = one_server_quick(dir.path());
        let (place, other) = (dir.path().join("backups"), dir.path().join("other"));
        let plans = backups.ctx.plans.clone();
        let deed = move || {
            let changed = plans.change("a", |plans| {
                plans.backup.dir = Some(other);
                Ok(())
            });
            changed.unwrap();
        };
        locked(&ASKS).push((place.clone(), Box::new(deed)));
        let _home = backups.open("a", &place).unwrap();
        assert!(locked(&backups.desk("a").home).upgrade().is_none());
        assert!(!backups.has_doubts("a") && locked(&backups.desk("a").noted).is_none());
    }

    /// The server `a` with an empty backup folder, and a copy of a modpack that
    /// nothing noted names.
    fn with_a_spare_copy(root: &Path) -> (Arc<Backups>, PathBuf, Server, PathBuf) {
        let backups = one_server(root);
        let ctx = &backups.ctx;
        let server = ctx.store.with_server("a", |server| Ok(server.clone()));
        let (server, place) = (server.unwrap(), root.join("backups"));
        drop(Home::create(&place, &server).unwrap());
        let planned = ctx.plans.change("a", |plans| {
            plans.backup.dir = Some(place.clone());
            Ok(())
        });
        planned.unwrap();
        let copy = crate::packs::players_dir(&ctx.paths.state, "a").join("a".repeat(128));
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::write(&copy, "a copy").unwrap();
        (backups, place, server, copy)
    }

    /// The folder is changed after the tidying first asked whether backups were
    /// left in another one: in the new one nothing names what they need.
    #[test]
    fn a_copy_stays_if_the_backup_folder_is_changed_while_it_is_looked_for() {
        let dir = tempfile::tempdir().unwrap();
        let (backups, _, server, copy) = with_a_spare_copy(dir.path());
        let other = dir.path().join("other");
        let opened = |_: &Path| {
            crate::packs::backups_stay_behind(&backups.ctx.paths.state, "a")?;
            Ok(((), Arc::new(Home::create(&other, &server)?)))
        };

        backups.ctx.contents.drop_packs("a", opened).unwrap();

        assert!(copy.exists());
    }

    /// The tidying takes the folder of the backups with whoever has it, so that
    /// neither finds it in use, and only while nothing is done with the backups.
    #[test]
    fn the_tidying_of_copies_shares_the_backup_folder_and_gives_way() {
        let dir = tempfile::tempdir().unwrap();
        let (backups, place, _, copy) = with_a_spare_copy(dir.path());
        let home = backups.open("a", &place).unwrap();
        let turn = backups.turn_now("a").unwrap();
        backups.ctx.contents.expire_packs(&backups);
        assert!(copy.exists(), "somebody works with the backups");
        drop(turn);

        backups.ctx.contents.expire_packs(&backups);

        assert!(!copy.exists());
        drop(home);
    }

    /// Nobody sees that something is only tidied behind a backup, so nothing is
    /// refused for that.
    #[tokio::test]
    async fn what_has_the_turn_without_a_job_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let backups = one_server_with(paths);
        let turn = backups.turn_now("a").unwrap();
        let soon = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(turn);
        });
        assert!(backups.turn_soon("a").is_ok());
        soon.join().unwrap();

        // A job can take long, and is seen.
        let _turn = backups.turn_now("a").unwrap();
        let _job = Job::begin(&backups.board, "a", Work::Restore);
        let start = Instant::now();
        assert!(backups.turn_soon("a").is_err());
        assert!(start.elapsed() < PATIENT / 3);
    }

    /// What goes is held against the very backup that was read back, and not against what
    /// has come in its place.
    #[tokio::test]
    async fn a_restore_does_not_go_by_what_came_in_place_of_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let backups = one_server_quick(dir.path());
        let Ok(Auto::Made(old)) = backups.auto("a", Cause::Manual).await else {
            panic!("nothing was made");
        };
        backups.all_looked_at().await;
        let level = backups.ctx.paths.servers.join("a/world/level.dat");
        let now = format!("another level in {}", dir.path().display());
        std::fs::write(&level, &now).unwrap();
        let place = dir.path().join("backups/auto");
        let (lists, name) = (place.join("lists"), format!("{}.json", old.id));
        let piece = pieces::PieceId::of(now.as_bytes()).to_string();
        let other = Arc::new(Mutex::new(None));
        let replaced = other.clone();
        // The last that is read of it, after its list.
        past::tests::meanwhile(
            &place.join("pieces").join(&piece[..2]).join(piece),
            move || {
                let all = std::fs::read_dir(&lists).unwrap();
                let all = all.map(|entry| entry.unwrap().path());
                let made = all.filter(|path| path.file_name().unwrap() != name.as_str());
                let made: Vec<PathBuf> = made.collect();
                std::fs::copy(lists.join(&name), &made[0]).unwrap();
                *locked(&replaced) = made[0].file_stem().map(|id| id.display().to_string());
            },
        );
        let (tab, what) = (Tab::Auto, What::World);
        let restored = backups.restore("a", tab, old.id.as_str(), what, MayStop::No);
        let restored = restored.await;
        let other = locked(&other).clone().expect("nothing came in its place");
        assert!(
            matches!(&restored, Err(Error::UnknownBackup(id)) if *id == other),
            "{restored:?}"
        );
        assert_eq!(std::fs::read_to_string(&level).unwrap(), now);
    }

    /// [`one_server`], of whose last change something is still to be noted.
    fn one_that_pends(root: &Path) -> Arc<Backups> {
        let backups = one_server(root);
        let pending = crate::core_change::pending_file(&backups.ctx.paths.state, "a").unwrap();
        std::fs::create_dir_all(pending.parent().unwrap()).unwrap();
        std::fs::write(pending, "no note").unwrap();
        backups
    }

    fn another_core() -> crate::core_change::CoreWish {
        crate::core_change::CoreWish {
            kind: ServerKind::Purpur,
            loader: None,
            game: "26.4.1".into(),
            build: None,
        }
    }

    /// A tidying of many backups, or on a slow drive, takes its time.
    #[tokio::test]
    async fn a_start_and_every_change_wait_for_a_long_tidying() {
        let long = |backups: &Arc<Backups>| {
            let turn = backups.turn_now("a").unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                drop(turn);
            })
        };
        let dir = tempfile::tempdir().unwrap();
        let backups = one_that_pends(dir.path());
        let later = long(&backups);
        let to = crate::packs::Source::File(dir.path().join("none.mrpack"));
        let (started, updated) = tokio::join!(
            backups.ctx.contents.apply(&backups, "a"),
            backups.can_update_pack("a", &to, None)
        );
        later.join().unwrap();
        assert!(!matches!(started, Err(Error::Changing(_))), "{started:?}");
        let crate::packs::CanUpdate::No(why) = updated else {
            panic!("it has no modpack");
        };
        assert!(!matches!(why, Error::Changing(_)), "{why:?}");

        // A change and a look at the modpack would refuse each other.
        let dir = tempfile::tempdir().unwrap();
        let backups = one_that_pends(dir.path());
        let later = long(&backups);
        let (on, cancel) = (
            Arc::new(|_: u64, _: Option<u64>| {}),
            CancellationToken::new(),
        );
        let (contents, wish) = (&backups.ctx.contents, another_core());
        let (changed, core) = tokio::join!(
            contents.change(&backups, "a", Vec::new(), on, cancel),
            backups.can_change_core("a", &wish)
        );
        later.join().unwrap();
        assert!(!matches!(changed, Err(Error::Changing(_))), "{changed:?}");
        if let crate::core_change::CanChange::No(why) = core {
            assert!(!matches!(why, Error::Changing(_)), "{why:?}");
        }
    }

    /// The tidying lets go in the moment in which the window is closed.
    #[test]
    fn whoever_waits_gets_no_turn_once_the_app_is_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let backups = one_server(dir.path());
        for _ in 0..5 {
            backups.end_waits(false);
            let turn = backups.turn_now("a").unwrap();
            let waiting = backups.clone();
            let waits = std::thread::spawn(move || waiting.turn_soon("a").map(drop));
            std::thread::sleep(Duration::from_millis(100));
            backups.end_waits(true);
            drop(turn);
            let waited = waits.join().unwrap();
            assert!(matches!(waited, Err(Error::Cancelled)), "{waited:?}");
        }
        // Nor is it said that something else goes on.
        let _turn = backups.turn_now("a").unwrap();
        let _job = Job::begin(&backups.board, "a", Work::Restore);
        let refused = backups.turn_soon("a").map(drop);
        assert!(matches!(refused, Err(Error::Cancelled)), "{refused:?}");
    }

    /// Nothing was done yet for whoever waits.
    #[tokio::test]
    async fn nobody_waits_for_a_tidying_once_the_app_is_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let backups = one_that_pends(dir.path());
        let turn = backups.turn_now("a").unwrap();
        let (ending, start) = (backups.clone(), Instant::now());
        let later = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            ending.end_waits(true);
        });
        let (contents, wish) = (&backups.ctx.contents, another_core());
        let (on, cancel) = (
            Arc::new(|_: u64, _: Option<u64>| {}),
            CancellationToken::new(),
        );
        let (changed, core) = tokio::join!(
            contents.change(&backups, "a", Vec::new(), on, cancel),
            backups.can_change_core("a", &wish)
        );
        later.join().unwrap();
        assert!(start.elapsed() < PATIENT / 3, "{:?}", start.elapsed());
        assert!(matches!(changed, Err(Error::Cancelled)), "{changed:?}");
        let crate::core_change::CanChange::No(why) = core else {
            panic!("it was looked at");
        };
        assert!(matches!(why, Error::Cancelled), "{why:?}");
        // The user is back.
        backups.end_waits(false);
        let later = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(turn);
        });
        assert!(backups.turn_soon("a").is_ok());
        later.join().unwrap();
    }

    /// What an automatic backup of a server with four backups reads of their
    /// lists: the newest before anything is copied, each once for the backup
    /// itself, and each of the five there are then once to tidy.
    #[test]
    fn an_automatic_backup_reads_each_list_once_for_itself_and_once_to_tidy() {
        use super::super::PieceId;
        use super::super::auto::LISTS_READ;

        const HOUR: Duration = Duration::from_secs(3600);
        let dir = tempfile::tempdir().unwrap();
        let backups = one_server(dir.path());
        let folder = backups.ctx.paths.servers.join("a");
        std::fs::create_dir_all(folder.join("world")).unwrap();
        std::fs::write(folder.join("world/level.dat"), "level").unwrap();
        let place = dir.path().join("backups");
        let listed = backups
            .ctx
            .store
            .with_server("a", |server| Ok(server.clone()));
        let home = Home::create(&place, &listed.unwrap()).unwrap();
        let now = SystemTime::now();
        for number in 1..=4u8 {
            let piece = PieceId::of(&[number]);
            home.make_up_piece(piece);
            let files = vec![(format!("world/r.{number}.mca"), vec![piece])];
            let at = now - HOUR * u32::from(5 - number);
            home.make_up(at, u64::from(number), files);
        }
        drop(home);
        let planned = backups.ctx.plans.change("a", |plans| {
            plans.backup.dir = Some(place.clone());
            Ok(())
        });
        planned.unwrap();
        // The first look at a folder tidies it once.
        let home = backups.home("a").unwrap();

        let job = Job::unlisted(CancellationToken::new());
        let cause = Cause::Every { minutes: 180 };
        let before = LISTS_READ.get();
        let made = backups.auto_now(&job, "a", cause, true).unwrap();
        assert!(matches!(made, Auto::Made(_)));
        assert_eq!(LISTS_READ.get() - before, 1 + 4);
        // What goes for it goes once it was looked at.
        backups.tidy("a", &home).unwrap();
        assert_eq!(LISTS_READ.get() - before, 1 + 4 + 5);
        // Within the days and the room of a plan as it is at first: all stay.
        assert_eq!(home.auto_listing().unwrap().backups.len(), 5);
    }

    /// Whoever has the turn next may be another copy of the same server, which
    /// puts its own word in: that of the one before is not to take it away.
    #[test]
    fn what_says_a_server_is_read_goes_before_its_turn_is_let_go() {
        const PATIENCE: Duration = Duration::from_secs(30);
        let dir = tempfile::tempdir().unwrap();
        let backups = one_server(dir.path());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (reached, is_reached) = mpsc::channel();
        let (go, may_go) = mpsc::channel();
        let may_go = Mutex::new(may_go);
        let reading = {
            let backups = backups.clone();
            runtime.spawn(async move {
                let cancel = CancellationToken::new();
                backups
                    .read_for_copy("a", &cancel, move |_, _, _, _| {
                        reached.send(()).unwrap();
                        locked(&may_go).recv_timeout(PATIENCE).unwrap();
                        Ok(())
                    })
                    .await
            })
        };
        is_reached.recv_timeout(PATIENCE).unwrap();
        let turn = backups.desk("a").turn.clone();
        {
            // While this looks, nothing can be taken out of what says so.
            let read = backups.read.borrow();
            go.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            assert!(read.contains("a"));
            let free = turn.try_lock().is_ok();
            assert!(!free, "the turn is free while the server counts as read");
        }
        runtime.block_on(reading).unwrap().unwrap();
        assert!(!backups.busy("a"));
    }

    #[tokio::test]
    async fn a_backup_folder_says_that_rights_are_needed_before_anything_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let drive = testing::stand_in(dir.path(), &mut paths);
        let backups = one_server_with(paths);
        let before = backups.ctx.plans.get("a").unwrap().backup;
        let to = drive.join("backups");
        let plan = BackupPlan {
            dir: Some(to.clone()),
            ..before.clone()
        };
        let _locked = Locked::new(&drive);

        let told = backups.set_plan("a", plan, false).await;

        assert!(
            matches!(&told, Err(Error::NeedsRights { folder, what: Use::Backups }) if *folder == to),
            "{told:?}"
        );
        // No job was begun for it, and the plan is as it was.
        assert!(backups.jobs().borrow().is_empty());
        assert_eq!(backups.ctx.plans.get("a").unwrap().backup, before);
        assert!(!to.exists());
    }

    #[tokio::test]
    async fn an_automatic_backup_keeps_that_rights_are_needed_with_what_it_tells() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let drive = testing::stand_in(dir.path(), &mut paths);
        let backups = one_server_with(paths);
        let mut settings = backups.ctx.store.settings();
        settings.servers_dir = drive.join("servers");
        backups.ctx.store.save_settings(&settings).unwrap();
        // Where the backups go unless the user chooses.
        let to = settings.servers_dir.join(r"_backups\a");
        let _locked = Locked::new(&drive);

        let told = backups.auto("a", Cause::OnStop).await;

        let needs = |error: &Error| matches!(error, Error::NeedsRights { folder, what: Use::Backups } if *folder == to);
        assert!(told.as_ref().is_err_and(needs), "{told:?}");
        let failed = backups.take_failed();
        let [job] = failed.as_slice() else {
            panic!("{failed:?}");
        };
        assert!(
            matches!(&job.state, JobState::Failed(error) if needs(error)),
            "{:?}",
            job.state
        );
        // It can be made anew for the cause it had, which goes with whoever
        // takes it.
        assert_eq!(backups.take_cause(job.id + 1), None);
        assert_eq!(backups.take_cause(job.id), Some(Cause::OnStop));
        assert_eq!(backups.take_cause(job.id), None);
    }

    #[tokio::test]
    async fn before_a_stop_it_is_told_like_a_backup_that_takes_rights() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let drive = testing::stand_in(dir.path(), &mut paths);
        let backups = one_server_with(paths);
        let mut settings = backups.ctx.store.settings();
        settings.servers_dir = drive.join("servers");
        backups.ctx.store.save_settings(&settings).unwrap();
        let to = settings.servers_dir.join(r"_backups\a");
        {
            let _locked = Locked::new(&drive);

            let cause = Cause::Schedule {
                name: "밤".to_string(),
            };
            let told = backups.check_before_stop("a", cause.clone()).await;

            let needs = |error: &Error| matches!(error, Error::NeedsRights { folder, what: Use::Backups } if *folder == to);
            assert!(told.as_ref().is_err_and(needs), "{told:?}");
            let failed = backups.take_failed();
            let [job] = failed.as_slice() else {
                panic!("{failed:?}");
            };
            assert_eq!(job.work, Work::Auto);
            assert_eq!(backups.take_cause(job.id), Some(cause));
            assert!(
                matches!(&job.state, JobState::Failed(error) if needs(error)),
                "{:?}",
                job.state
            );
        }
        // Nothing was made, and nothing is said where it can be.
        assert!(!settings.servers_dir.exists());
        backups.check_before_stop("a", Cause::OnStop).await.unwrap();
        assert!(backups.take_failed().is_empty());
        assert_eq!(backups.ctx.plans.get("a").unwrap().backup.dir, None);
    }

    #[tokio::test]
    async fn nobody_stops_a_job_after_its_last_look() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let backups = one_server_with(paths);
        let stage = |job: &Job| {
            let jobs = backups.board.views.borrow();
            jobs.iter().find(|one| one.id == job.id).unwrap().stage
        };
        let job = Job::begin(&backups.board, "a", Work::Restore);
        backups.cancel(job.id);
        assert!(matches!(job.last_look(), Err(Error::Cancelled)));
        assert_eq!(stage(&job), Stage::Waiting);

        let job = Job::begin(&backups.board, "a", Work::Restore);
        job.last_look().unwrap();
        assert_eq!(stage(&job), Stage::Swapping);
        backups.cancel(job.id);
        job.check().unwrap();
    }

    #[tokio::test]
    async fn a_job_has_stopped_only_what_it_told_to_stop() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let backups = one_server_with(paths);
        let job = Job::unlisted(CancellationToken::new());

        // The run ends by itself after it was looked at.
        job.stops(backups.stops_for_itself("a", 1));
        let stop = backups
            .supervisor
            .stop_of("a", Some(1), || job.told_to_stop());
        assert!(stop.await);

        assert!(!job.has_stopped());
    }

    #[tokio::test]
    async fn only_lack_of_rights_keeps_a_server_from_being_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let file = paths.servers.join(r"a\server.json");
        let backups = one_server_with(paths);
        let mut settings = backups.ctx.store.settings();
        settings.servers_dir = dir.path().join("locked");
        std::fs::create_dir(&settings.servers_dir).unwrap();
        backups.ctx.store.save_settings(&settings).unwrap();
        {
            let _locked = Locked::new(&settings.servers_dir);

            let told = backups.check_before_stop("a", Cause::OnStop).await;

            // One that is never given stops it as one that could be given does.
            assert!(matches!(told, Err(Error::NoRights(_))), "{told:?}");
            assert_eq!(backups.take_failed().len(), 1);
        }
        // The stop never needed this file, and the backup says what is wrong
        // with it as it always did.
        std::fs::write(file, "{").unwrap();
        assert!(backups.ask_ahead("a").await.is_err());
        backups.check_before_stop("a", Cause::OnStop).await.unwrap();
        assert!(backups.take_failed().is_empty());
    }

    #[test]
    fn backups_in_a_folder_all_may_change_are_only_read_by_others() {
        use crate::install::private::tests::{
            access_of, folder_for_all, others_only_read, took_over_reading,
        };

        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let backups = one_server_with(paths);
        let theirs = dir.path().join("games");
        folder_for_all(&theirs);
        let before = access_of(&theirs);
        let mut settings = backups.ctx.store.settings();
        settings.servers_dir = theirs.clone();
        backups.ctx.store.save_settings(&settings).unwrap();

        // The folder they go to unless the user chooses, and one that is chosen.
        let first = backups.first_home("a").unwrap().dir().to_path_buf();
        let chosen = theirs.join("chosen");
        let made = |server: &Server| backups.make_home(server, &chosen);
        let mut other = backups.ctx.store.with_server("a", made).unwrap();
        other.make_folder(&theirs.join(r"chosen\manual")).unwrap();

        for folder in [&first, first.parent().unwrap(), &theirs.join("chosen")] {
            assert!(others_only_read(folder), "{}", access_of(folder));
        }
        for inside in [first.join(RECORD), theirs.join(r"chosen\manual")] {
            assert!(took_over_reading(&inside), "{}", access_of(&inside));
        }
        assert_eq!(access_of(&theirs), before);
    }
}
