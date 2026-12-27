//! What the screens ask of the core. [`CoreBackend`] is the real one; tests and
//! `--demo` use [`crate::demo::DemoBackend`].
//!
//! No call here that can wait runs on the thread that draws: the store's lock
//! can be held for two seconds while a save waits, and disks and networks take
//! their time. Such a call gives a [`Fut`] whose work runs on tokio.

use std::{
    collections::HashMap,
    future::Future,
    io::Read as _,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use crate::{
    installed,
    lan::join_address,
    messages::{Notice, explain},
    notices,
    open::{self, OpenError, Place},
    update::{After, Exchange},
    win,
};
use mcsm_core::{
    CoreCtx, Error, Result,
    catalog::{Cached, Catalog},
    config::{self, Change, ConfigFile, Document},
    files::{CopiedIn, FileEntry, Imported, OnConflict, RelPath, ServerFiles, TextFile, Undo},
    http::Http,
    import::{self, Folder, ImportRequest, Seen},
    install::{InstallRequest, clean_leftovers},
    java::{self, JavaHome, JavaNeed, JavaStore},
    jobs::{JobView, Jobs},
    metrics::Overview,
    model::{ArclightLoader, JavaChoice, JavaVendor, LaunchSpec, Server, ServerConfig, ServerKind},
    paths::Paths,
    places::{self, Kind, Spots, can_write},
    plans::{PlanStore, Plans, Power, Schedule, Step, TimeOfDay, When},
    provider::{Build, GameVersion},
    run::{ConsoleLine, Orphan, RunSnapshot, StartError, Supervisor},
    schedule::Running,
    store::{AppSettings, Listed, Store},
    update::{Feed, Places, Release, Version},
};
use tokio::{
    runtime::Handle,
    sync::{broadcast, watch},
};
use tokio_util::sync::CancellationToken;

/// Already runs on tokio, so it is safe to await from GPUI.
pub type Fut<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// How often the lists of versions and builds are read again.
const CATALOG_INTERVAL: Duration = Duration::from_secs(3600);
/// The most a `server-icon.png` may weigh. The game makes them 64×64.
const MAX_ICON: u64 = 1024 * 1024;
/// The most it may be wide or high.
const MAX_ICON_SIDE: u32 = 1024;

/// The fields of a server's `server.json` that the settings page changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerChanges {
    pub name: Option<String>,
    pub java: Option<JavaChoice>,
    pub memory_mb: Option<u32>,
    pub jvm_args: Option<String>,
}

impl ServerChanges {
    pub fn apply(&self, config: &mut ServerConfig) {
        if let Some(name) = &self.name {
            config.name.clone_from(name);
        }
        if let Some(java) = &self.java {
            config.java.clone_from(java);
        }
        if let Some(memory) = self.memory_mb {
            config.memory_mb = memory;
        }
        if let Some(options) = &self.jvm_args {
            config.jvm_args.clone_from(options);
        }
    }
}

/// A listed server as the screens see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEntry {
    Ok {
        server: Server,
        /// The `server-icon.png` of the folder, if it has one.
        icon: Option<Arc<[u8]>>,
    },
    /// The folder is listed but the server cannot be read from it.
    Broken {
        id: String,
        dir: PathBuf,
        why: BrokenWhy,
    },
}

/// What the user saw when they chose what to copy into a server's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmed {
    /// The server was off.
    pub off: bool,
    pub last_run: Option<u64>,
    /// What they said yes to replacing, if they were asked.
    pub entries: Option<Vec<FileEntry>>,
}

/// Why a listed server cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokenWhy {
    /// The folder itself is not there.
    Missing,
    /// Its `server.json` cannot be read.
    Unreadable,
    /// The folder holds another server than the listed one.
    OtherServer,
}

/// Why there is no address to give to friends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAddress {
    NoNetwork,
    /// The port is 0, so Windows picks another one at every start.
    RandomPort,
    /// What says the port cannot be read.
    Unknown,
    /// `server-ip` lets only this PC in.
    OnlyThisPc,
    /// `server-ip` is not an address of this PC.
    NotThisPc,
    /// `server-ip` is a name, of which no address is known.
    Name,
    /// `server-ip` is an address that counts on one link only.
    OnlyThisLink,
}

/// What one call to [`FilesApi::trash`] moved, for [`FilesApi::undo`]. The
/// demo has no Recycle Bin, so it numbers what it took instead.
#[derive(Debug, Clone)]
pub enum Removed {
    Core(Undo),
    Demo(u64),
}

/// What a folder that new servers would be made in is like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentFolder {
    pub writable: bool,
    /// OneDrive copies what is in it, which can damage a world.
    pub one_drive: bool,
    /// It belongs to the app, which empties it without asking.
    pub own: bool,
}

/// Where the app keeps Java or the cache.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptIn {
    /// The folder the user chose, if they did.
    pub chosen: Option<PathBuf>,
    /// Why it cannot be used now, if so. No server is started then.
    pub wrong: Option<Notice>,
}

/// A change to the schedules of one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleChange {
    Add(Template),
    Save(Schedule),
    Delete(String),
    SetInterval(Option<When>),
}

/// What a new schedule can start from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    DailyRestart,
    Empty,
}

/// Applies `change` to `plans`. Saving a schedule keeps its stored `last`.
pub(crate) fn apply_schedule_change(plans: &mut Plans, change: ScheduleChange) -> Result<()> {
    match change {
        ScheduleChange::Add(template) => {
            let mut n = 1u64;
            let id = loop {
                let candidate = format!("schedule-{n}");
                if !plans.schedules.iter().any(|one| one.id == candidate) {
                    break candidate;
                }
                n += 1;
            };
            let schedule = match template {
                Template::DailyRestart => Schedule {
                    id,
                    name: "매일 다시 시작".to_string(),
                    on: true,
                    when: When::Daily {
                        at: TimeOfDay { hour: 6, minute: 0 },
                    },
                    steps: vec![
                        Step::Say {
                            text: "5분 뒤 서버를 다시 시작합니다".to_string(),
                        },
                        Step::Wait { seconds: 300 },
                        Step::Power {
                            action: Power::Restart,
                        },
                    ],
                    only_running: true,
                    last: None,
                },
                Template::Empty => Schedule {
                    id,
                    name: "새 예약".to_string(),
                    on: false,
                    when: When::Daily {
                        at: TimeOfDay { hour: 6, minute: 0 },
                    },
                    steps: Vec::new(),
                    only_running: true,
                    last: None,
                },
            };
            plans.schedules.push(schedule);
            Ok(())
        }
        ScheduleChange::Save(mut schedule) => {
            schedule.check()?;
            if let Some(existing) = plans.schedules.iter_mut().find(|one| one.id == schedule.id) {
                schedule.last = existing.last.clone();
                *existing = schedule;
            }
            Ok(())
        }
        ScheduleChange::Delete(id) => {
            plans.schedules.retain(|one| one.id != id);
            Ok(())
        }
        ScheduleChange::SetInterval(when) => {
            plans.set_auto_backup(when);
            Ok(())
        }
    }
}

/// The methods of [`ServerFiles`], each on the thread pool.
pub trait FilesApi: Send + Sync {
    fn list(&self, dir: RelPath) -> Fut<Result<Vec<FileEntry>>>;
    fn search(&self, query: String, limit: usize) -> Fut<Result<Vec<(RelPath, FileEntry)>>>;
    fn create_dir(&self, at: RelPath) -> Fut<Result<()>>;
    fn rename(&self, from: RelPath, name: String) -> Fut<Result<()>>;
    fn trash(&self, paths: Vec<RelPath>, confirmed: bool) -> Fut<Result<Removed>>;
    fn delete_for_good(&self, paths: Vec<RelPath>, confirmed: bool) -> Fut<Result<()>>;
    fn undo(&self, removed: Removed) -> Fut<Result<()>>;
    fn import(
        &self,
        sources: Vec<PathBuf>,
        into: RelPath,
        on_conflict: OnConflict,
        confirmed: Confirmed,
    ) -> Fut<Result<Imported>>;
    fn read_text(&self, path: RelPath) -> Fut<Result<TextFile>>;
    fn write_text(&self, path: RelPath, original: TextFile, text: String) -> Fut<Result<TextFile>>;
}

pub trait Backend: 'static {
    /// Every listed server, also those that cannot be read.
    fn servers(&self) -> Fut<Vec<ServerEntry>>;
    fn settings(&self) -> Fut<AppSettings>;
    fn save_settings(&self, settings: AppSettings) -> Fut<Result<()>>;

    /// What `borrow` gives must be copied and let go at once.
    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot>;
    /// A server is looked at as long as someone keeps the receiver.
    fn overview(&self, id: &str) -> Fut<watch::Receiver<Overview>>;
    fn console(&self, id: &str) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>);
    /// The world a running server was started with.
    fn world(&self, id: &str) -> Option<String>;
    /// Counts the folder of a server again after something in it changed.
    fn recount(&self, id: &str);

    fn start(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>>;
    fn restart(&self, id: &str) -> Fut<Result<(), StartError>>;
    /// Writes the user's own yes to the EULA into the server's `eula.txt` and
    /// starts it.
    fn start_agreeing(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>>;
    /// Returns when the process has ended, however long that takes.
    fn stop(&self, id: &str) -> Fut<Result<()>>;
    /// Ends a server only if it is still stopping since `since`. Only ever on
    /// the user's own word: the world can be damaged.
    fn kill_stopping(&self, id: &str, since: SystemTime) -> Fut<Result<()>>;
    /// Types a line into the console of the run `run`, and of no other.
    fn send(&self, id: &str, run: Option<u64>, command: &str) -> Fut<Result<()>>;
    /// Tells all servers to stop and waits, at most for `limit`. None is ended.
    fn stop_all(&self, limit: Duration) -> Fut<()>;

    /// Never waits.
    fn versions(&self, kind: ServerKind, loader: Option<ArclightLoader>) -> Cached<GameVersion>;
    /// Never waits. `None`: the builds of this version were never read.
    fn builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Option<Cached<Build>>;
    fn catalog_changed(&self) -> watch::Receiver<u64>;
    fn refresh_builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Fut<Result<()>>;
    /// Reads all lists behind the screen, now and every hour from now on.
    fn refresh_catalog(&self);

    fn inspect_folder(&self, dir: PathBuf) -> Fut<Result<(Seen, Folder)>>;
    fn relist(&self, dir: PathBuf, seen: Seen) -> Fut<Result<Server>>;
    fn import(&self, request: ImportRequest) -> u64;
    fn install(&self, request: InstallRequest) -> u64;
    fn jobs(&self) -> watch::Receiver<Vec<JobView>>;
    /// The last lines a job's installer printed, for the screen only.
    fn job_output(&self, id: u64) -> Vec<String>;
    fn cancel_job(&self, id: u64);
    /// The id of the new try, if there is one.
    fn retry_job(&self, id: u64) -> Option<u64>;
    fn clear_finished_jobs(&self);

    fn config_files(&self, id: &str) -> Fut<Vec<ConfigFile>>;
    /// Whether there are more of them behind links, which are not followed.
    fn config_links(&self, id: &str) -> Fut<bool>;
    fn read_config(&self, id: &str, file: &ConfigFile) -> Fut<Result<Document>>;
    fn save_config(
        &self,
        id: &str,
        file: &ConfigFile,
        changes: Vec<Change>,
    ) -> Fut<Result<Document>>;
    fn save_config_raw(
        &self,
        id: &str,
        file: &ConfigFile,
        original: String,
        edited: String,
    ) -> Fut<Result<Document>>;

    fn files(&self, id: &str) -> Arc<dyn FilesApi>;
    /// Writes the changed fields into the `server.json` of `id`, as it is by
    /// then.
    fn update(&self, id: &str, changes: ServerChanges) -> Fut<Result<()>>;
    fn forget(&self, id: &str) -> Fut<Result<()>>;
    fn trash(&self, id: &str) -> Fut<Result<()>>;
    fn probe_java(&self, exe: PathBuf) -> Fut<Result<u32>>;
    /// The Java of this vendor and version that is installed.
    fn installed_java(&self, vendor: JavaVendor, major: u32) -> Fut<Option<JavaHome>>;
    /// Opens the folder of the app's logs with Explorer.
    fn open_logs(&self) -> Fut<std::result::Result<(), OpenError>>;
    /// Opens the licenses of what others made and is in the app.
    fn open_notices(&self) -> Fut<std::result::Result<(), OpenError>>;
    /// The memory of this PC in MB.
    fn memory_total(&self) -> Fut<u32>;
    /// Whether a server can be made in `dir`, which need not be there yet.
    fn check_parent(&self, dir: PathBuf) -> Fut<ParentFolder>;
    /// Where friends on the same network join this server.
    fn address(&self, id: &str) -> Fut<std::result::Result<String, NoAddress>>;
    /// Opens something of the server's folder with Explorer or the user's program
    /// for text.
    fn open(&self, id: &str, place: Place) -> Fut<std::result::Result<(), OpenError>>;
    /// Removes what installs that were cut off left behind.
    fn clean_leftovers(&self) -> Fut<()>;
    fn orphans(&self) -> Fut<Vec<Orphan>>;
    fn kill_orphan(&self, orphan: &Orphan) -> Fut<Result<()>>;

    /// A version of the app newer than this one, if there is one.
    fn look_for_update(&self) -> Fut<Result<Option<Release>>>;
    /// Puts it beside the app. The channel tells how many bytes have arrived.
    fn fetch_update(&self, release: &Release) -> (watch::Receiver<u64>, Fut<Result<()>>);
    /// Gives up the fetching under way.
    fn cancel_update(&self);
    /// It is to be put in place when the app has ended, which it is about to.
    fn arm_update(&self, release: &Release);

    /// Where Java and the cache are, in this order.
    fn kept_in(&self) -> Fut<[KeptIn; 2]>;
    /// Moves what there is of it. The app then has to start again, which
    /// [`Backend::arm_restart`] sees to. If it fails nothing has changed.
    fn move_place(&self, kind: Kind, to: PathBuf) -> Fut<Result<()>>;
    /// The app is to be started again when it has ended, which it is about to.
    fn arm_restart(&self);

    // Schedules
    fn plans(&self, id: &str) -> Fut<Result<Plans>>;
    fn change_schedules(&self, id: &str, change: ScheduleChange) -> Fut<Result<Plans>>;
    fn schedule_next(&self, id: &str) -> HashMap<String, SystemTime>;
    fn run_schedule(&self, id: &str, schedule: &str) -> Fut<Result<()>>;
    fn stop_schedule(&self, id: &str, schedule: &str);
    fn running_schedules(&self) -> watch::Receiver<Vec<Running>>;
}

/// The error of a task that broke off.
fn broke_off() -> Error {
    Error::Io {
        path: PathBuf::new(),
        source: std::io::Error::other("the task broke off"),
    }
}

/// Runs a start unless a stop is asked for after it was, whichever of the two
/// tokio gets to first. `stops` hears of those stops.
async fn unless_stopped(
    mut stops: watch::Receiver<()>,
    start: impl Future<Output = Result<(), StartError>>,
    stop_again: impl Future<Output = Result<()>>,
) -> Result<(), StartError> {
    let started = tokio::select! {
        // One that is there already goes first. Letting go of a start gives it
        // up, and does nothing to a process.
        biased;
        Ok(()) = stops.changed() => return Err(Error::Cancelled.into()),
        started = start => started,
    };
    // One that came while the process was being made may have found nothing.
    if started.is_ok() && stops.has_changed().unwrap_or(false) {
        stop_again.await?;
    }
    started
}

/// Runs `work` on tokio's threads for blocking calls. `broke` stands in if it
/// panics.
fn blocking<T: Send + 'static>(
    runtime: &Handle,
    broke: fn() -> T,
    work: impl FnOnce() -> T + Send + 'static,
) -> Fut<T> {
    let task = runtime.spawn_blocking(work);
    Box::pin(async move { task.await.unwrap_or_else(|_| broke()) })
}

fn result<T: Send + 'static, E: From<Error> + Send + 'static>(
    runtime: &Handle,
    work: impl FnOnce() -> std::result::Result<T, E> + Send + 'static,
) -> Fut<std::result::Result<T, E>> {
    let task = runtime.spawn_blocking(work);
    Box::pin(async move { task.await.unwrap_or_else(|_| Err(broke_off().into())) })
}

fn task<T: Send + 'static, E: From<Error> + Send + 'static>(
    runtime: &Handle,
    work: impl Future<Output = std::result::Result<T, E>> + Send + 'static,
) -> Fut<std::result::Result<T, E>> {
    let task = runtime.spawn(work);
    Box::pin(async move { task.await.unwrap_or_else(|_| Err(broke_off().into())) })
}

/// Whether a file can be made in the folder that `dir` is or would be made in,
/// and whether OneDrive has a hand in it. Leaves nothing behind. Both the path
/// as written and where it leads are looked at.
fn look_at_parent(dir: &Path, one_drives: &[PathBuf]) -> ParentFolder {
    let there = dir.ancestors().find(|folder| folder.exists());
    // A junction or a short name can hide where it really is.
    let leads_to = there.and_then(|there| {
        let real = std::fs::canonicalize(there).ok()?;
        Some(real.join(dir.strip_prefix(there).ok()?))
    });
    let real_roots: Vec<PathBuf> = one_drives
        .iter()
        .filter_map(|root| std::fs::canonicalize(root).ok())
        .collect();
    let one_drive = lies_in_one_drive(dir, one_drives)
        || leads_to.is_some_and(|real| lies_in_one_drive(&real, &real_roots));
    ParentFolder {
        writable: dir.is_absolute() && there.is_some_and(can_write),
        one_drive,
        own: false,
    }
}

/// Whether `dir` is below one of `roots` or a folder called as OneDrive's are.
fn lies_in_one_drive(dir: &Path, roots: &[PathBuf]) -> bool {
    let lower = |path: &Path| -> Vec<String> {
        path.components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let parts = lower(dir);
    roots
        .iter()
        .map(|root| lower(root))
        .any(|root| !root.is_empty() && parts.starts_with(&root))
        || parts
            .iter()
            .any(|part| part == "onedrive" || part.starts_with("onedrive - "))
}

/// The folder of a listed server, also one that cannot be read.
fn listed_dir(store: &Store, id: &str) -> Option<PathBuf> {
    store.servers().into_iter().find_map(|listed| match listed {
        Listed::Ok(server) if server.config.id == id => Some(server.dir),
        Listed::Broken { id: of, dir, .. } if of == id => Some(dir),
        _ => None,
    })
}

/// The icon of a server folder, if it is a plain PNG file of a sensible size.
fn icon_of(dir: &Path) -> Option<Arc<[u8]>> {
    let path = dir.join("server-icon.png");
    let found = std::fs::symlink_metadata(&path).ok()?;
    if !found.is_file() || found.len() > MAX_ICON {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .ok()?
        .take(MAX_ICON + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let fits = bytes.len() as u64 <= MAX_ICON && has_small_sides(&bytes);
    fits.then(|| bytes.into())
}

/// Whether this is a PNG that says it is no larger than an icon. Room for the size
/// it claims is made before the picture is read, and the app ends if there is none.
fn has_small_sides(png: &[u8]) -> bool {
    // The mark of a PNG, then the length and the name of its first part, which
    // begins with the width and the height.
    let is_png = png.starts_with(b"\x89PNG\r\n\x1a\n") && png.get(12..16) == Some(b"IHDR");
    let side = |at: usize| {
        let bytes = png.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(bytes))
    };
    let small = |side: Option<u32>| side.is_some_and(|side| (1..=MAX_ICON_SIDE).contains(&side));
    is_png && small(side(16)) && small(side(20))
}

type OpenFiles = Mutex<HashMap<String, Arc<CoreFiles>>>;

/// Makes the files of this server be opened anew when they are used next: what
/// is listed now may be another folder that looks the same. Does not wait for
/// what is under way in them.
fn open_anew(files: &OpenFiles, id: &str) {
    let files = files.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(files) = files.get(id) {
        files.anew.fetch_add(1, Ordering::SeqCst);
    }
}

pub struct CoreBackend {
    ctx: CoreCtx,
    supervisor: Arc<Supervisor>,
    runtime: Handle,
    /// One per server, which remembers what the Recycle Bin refused.
    files: Arc<OpenFiles>,
    /// Tells the starts under way of each server that it is to stop.
    stops: Mutex<HashMap<String, watch::Sender<()>>>,
    feed: Feed,
    /// Gives up the fetching of a new version.
    fetching: Mutex<CancellationToken>,
    /// What is to be done when the app has ended.
    armed: Arc<Mutex<Option<After>>>,
    /// Keeps starts from going on until it says `false`, so that a test can
    /// let a stop run first.
    #[cfg(test)]
    held: Mutex<Option<watch::Receiver<bool>>>,
}

impl CoreBackend {
    pub fn new(ctx: CoreCtx, runtime: Handle) -> CoreBackend {
        CoreBackend {
            supervisor: Supervisor::new(ctx.clone()),
            ctx,
            runtime,
            files: Arc::default(),
            stops: Mutex::default(),
            feed: feed(),
            fetching: Mutex::default(),
            armed: Arc::default(),
            #[cfg(test)]
            held: Mutex::default(),
        }
    }

    #[cfg(test)]
    fn hold_starts(&self) -> watch::Sender<bool> {
        let gate = watch::Sender::new(true);
        *self.held.lock().unwrap() = Some(gate.subscribe());
        gate
    }

    /// Where it is said what is to be done when the app has ended.
    pub fn armed(&self) -> Arc<Mutex<Option<After>>> {
        self.armed.clone()
    }

    fn arm(&self, after: Option<After>) {
        *self.armed.lock().unwrap_or_else(PoisonError::into_inner) = after;
    }

    fn fetching(&self) -> MutexGuard<'_, CancellationToken> {
        self.fetching.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stops(&self) -> MutexGuard<'_, HashMap<String, watch::Sender<()>>> {
        self.stops.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs a start or restart. That it was asked for is noted before this
    /// returns, on the thread that asks, so that a stop asked for later counts
    /// whatever tokio runs first.
    fn start_of(
        &self,
        id: &str,
        start: impl Future<Output = Result<(), StartError>> + Send + 'static,
    ) -> Fut<Result<(), StartError>> {
        let stops = self
            .stops()
            .entry(id.to_string())
            .or_insert_with(|| watch::Sender::new(()))
            .subscribe();
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        #[cfg(test)]
        let held = self.held.lock().unwrap().clone();
        task(&self.runtime, async move {
            #[cfg(test)]
            if let Some(mut held) = held {
                let _ = held.wait_for(|held| !*held).await;
            }
            unless_stopped(stops, start, async move { supervisor.stop(&id).await }).await
        })
    }

    /// Opens what the app keeps under `paths`. Reads a few small files, and
    /// neither the network nor a server.
    pub fn open(paths: &Paths, runtime: Handle) -> Result<CoreBackend> {
        let http = Arc::new(Http::new(paths)?);
        let ctx = CoreCtx {
            store: Arc::new(Store::open(paths)?),
            java: Arc::new(JavaStore::new(paths)),
            catalog: Catalog::open(paths, http.clone()),
            jobs: Arc::new(Jobs::new()),
            plans: Arc::new(PlanStore::open(paths)),
            paths: paths.clone(),
            http,
        };
        Ok(CoreBackend::new(ctx, runtime))
    }

    fn config<T: Send + 'static>(
        &self,
        id: &str,
        work: impl FnOnce(&Path) -> Result<T> + Send + 'static,
    ) -> Fut<Result<T>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        result(&self.runtime, move || {
            store.with_server(&id, |server| work(&server.dir))
        })
    }
}

impl Backend for CoreBackend {
    fn servers(&self) -> Fut<Vec<ServerEntry>> {
        let store = self.ctx.store.clone();
        blocking(&self.runtime, Vec::new, move || {
            store
                .servers()
                .into_iter()
                .map(|listed| match listed {
                    Listed::Ok(server) => ServerEntry::Ok {
                        icon: icon_of(&server.dir),
                        server,
                    },
                    Listed::Broken { id, dir, other, .. } => ServerEntry::Broken {
                        why: match other {
                            true => BrokenWhy::OtherServer,
                            false if dir.is_dir() => BrokenWhy::Unreadable,
                            false => BrokenWhy::Missing,
                        },
                        id,
                        dir,
                    },
                })
                .collect()
        })
    }

    fn settings(&self) -> Fut<AppSettings> {
        let store = self.ctx.store.clone();
        // Only if reading panics, which it has no reason to.
        let broke = || AppSettings {
            servers_dir: PathBuf::new(),
            java_vendor: Default::default(),
            close: Default::default(),
            nav_folded: false,
            tray_notice_shown: false,
            look_pace: Default::default(),
            restart_after_crash: false,
        };
        blocking(&self.runtime, broke, move || store.settings())
    }

    fn save_settings(&self, settings: AppSettings) -> Fut<Result<()>> {
        let (store, supervisor) = (self.ctx.store.clone(), self.supervisor.clone());
        result(&self.runtime, move || {
            store.save_settings(&settings)?;
            supervisor.set_pace(settings.look_pace);
            Ok(())
        })
    }

    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot> {
        self.supervisor.state(id)
    }

    fn overview(&self, id: &str) -> Fut<watch::Receiver<Overview>> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        let closed = || watch::channel(Overview::default()).1;
        blocking(&self.runtime, closed, move || supervisor.overview(&id))
    }

    // On the thread that draws: its lock is only ever held for the push of a
    // line, and the copy under it is a bounded one.
    fn console(&self, id: &str) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>) {
        self.supervisor.console(id)
    }

    fn world(&self, id: &str) -> Option<String> {
        self.supervisor.world(id)
    }

    fn recount(&self, id: &str) {
        self.supervisor.recount(id);
    }

    fn start(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        let of = id.clone();
        self.start_of(&of, async move {
            supervisor.start(&id, ignore_low_memory).await
        })
    }

    fn restart(&self, id: &str) -> Fut<Result<(), StartError>> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        let of = id.clone();
        self.start_of(&of, async move { supervisor.restart(&id).await })
    }

    fn start_agreeing(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        let (store, of) = (self.ctx.store.clone(), id.clone());
        self.start_of(&of, async move {
            let accepting = id.clone();
            tokio::task::spawn_blocking(move || store.accept_eula(&accepting))
                .await
                .map_err(|_| broke_off())??;
            supervisor.start(&id, ignore_low_memory).await
        })
    }

    fn stop(&self, id: &str) -> Fut<Result<()>> {
        if let Some(starts) = self.stops().get(id) {
            starts.send_replace(());
        }
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        task(&self.runtime, async move { supervisor.stop(&id).await })
    }

    fn kill_stopping(&self, id: &str, since: SystemTime) -> Fut<Result<()>> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        result(&self.runtime, move || supervisor.kill_stopping(&id, since))
    }

    fn send(&self, id: &str, run: Option<u64>, command: &str) -> Fut<Result<()>> {
        let supervisor = self.supervisor.clone();
        let (id, command) = (id.to_string(), command.to_string());
        result(&self.runtime, move || match run {
            Some(run) => supervisor.send_to(&id, run, &command),
            None => Err(Error::NotRunning(id)),
        })
    }

    fn stop_all(&self, limit: Duration) -> Fut<()> {
        for starts in self.stops().values() {
            starts.send_replace(());
        }
        let supervisor = self.supervisor.clone();
        let task = self.runtime.spawn(async move {
            if tokio::time::timeout(limit, supervisor.stop_all())
                .await
                .is_err()
            {
                tracing::warn!("some servers have not stopped yet");
            }
        });
        Box::pin(async move {
            let _ = task.await;
        })
    }

    fn versions(&self, kind: ServerKind, loader: Option<ArclightLoader>) -> Cached<GameVersion> {
        self.ctx.catalog.versions(kind, loader)
    }

    fn builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Option<Cached<Build>> {
        self.ctx.catalog.builds(kind, loader, game)
    }

    fn catalog_changed(&self) -> watch::Receiver<u64> {
        self.ctx.catalog.changed()
    }

    fn refresh_builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Fut<Result<()>> {
        let (catalog, game) = (self.ctx.catalog.clone(), game.to_string());
        task(&self.runtime, async move {
            catalog.refresh_builds(kind, loader, &game).await
        })
    }

    fn refresh_catalog(&self) {
        let catalog = self.ctx.catalog.clone();
        self.runtime.spawn(async move {
            loop {
                catalog.refresh_all().await;
                tokio::time::sleep(CATALOG_INTERVAL).await;
            }
        });
    }

    fn inspect_folder(&self, dir: PathBuf) -> Fut<Result<(Seen, Folder)>> {
        let (paths, store) = (self.ctx.paths.clone(), self.ctx.store.clone());
        result(&self.runtime, move || import::inspect(&paths, &store, &dir))
    }

    fn relist(&self, dir: PathBuf, seen: Seen) -> Fut<Result<Server>> {
        let (store, files) = (self.ctx.store.clone(), self.files.clone());
        result(&self.runtime, move || {
            let listed = store.relist(&dir, &seen);
            if let Ok(server) = &listed {
                open_anew(&files, &server.config.id);
            }
            listed
        })
    }

    fn import(&self, request: ImportRequest) -> u64 {
        let _runtime = self.runtime.enter();
        self.ctx.jobs.start_import(self.ctx.clone(), request)
    }

    fn install(&self, request: InstallRequest) -> u64 {
        let _runtime = self.runtime.enter();
        self.ctx.jobs.start_install(self.ctx.clone(), request)
    }

    fn jobs(&self) -> watch::Receiver<Vec<JobView>> {
        self.ctx.jobs.watch()
    }

    fn job_output(&self, id: u64) -> Vec<String> {
        self.ctx.jobs.output(id)
    }

    fn cancel_job(&self, id: u64) {
        self.ctx.jobs.cancel(id);
    }

    fn retry_job(&self, id: u64) -> Option<u64> {
        let _runtime = self.runtime.enter();
        self.ctx.jobs.retry(id)
    }

    fn clear_finished_jobs(&self) {
        self.ctx.jobs.clear_finished();
    }

    fn config_files(&self, id: &str) -> Fut<Vec<ConfigFile>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        blocking(&self.runtime, Vec::new, move || {
            store
                .with_server(&id, |server| {
                    Ok(config::discover(&server.dir, server.config.kind))
                })
                .unwrap_or_default()
        })
    }

    fn config_links(&self, id: &str) -> Fut<bool> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        blocking(
            &self.runtime,
            || false,
            move || {
                store
                    .with_server(&id, |server| {
                        Ok(config::has_links(&server.dir, server.config.kind))
                    })
                    .unwrap_or_default()
            },
        )
    }

    fn read_config(&self, id: &str, file: &ConfigFile) -> Fut<Result<Document>> {
        let file = file.clone();
        self.config(id, move |dir| config::read(dir, &file))
    }

    fn save_config(
        &self,
        id: &str,
        file: &ConfigFile,
        changes: Vec<Change>,
    ) -> Fut<Result<Document>> {
        let file = file.clone();
        self.config(id, move |dir| config::save(dir, &file, &changes))
    }

    fn save_config_raw(
        &self,
        id: &str,
        file: &ConfigFile,
        original: String,
        edited: String,
    ) -> Fut<Result<Document>> {
        let file = file.clone();
        self.config(id, move |dir| {
            config::save_raw(dir, &file, &original, &edited)
        })
    }

    fn files(&self, id: &str) -> Arc<dyn FilesApi> {
        let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        let files = files.entry(id.to_string()).or_insert_with(|| {
            Arc::new(CoreFiles {
                id: id.to_string(),
                store: self.ctx.store.clone(),
                supervisor: self.supervisor.clone(),
                runtime: self.runtime.clone(),
                anew: Arc::default(),
                open: Arc::default(),
                turn: Arc::default(),
            })
        });
        files.clone()
    }

    fn update(&self, id: &str, changes: ServerChanges) -> Fut<Result<()>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        result(&self.runtime, move || {
            store.change(&id, |config| changes.apply(config))
        })
    }

    fn forget(&self, id: &str) -> Fut<Result<()>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        let files = self.files.clone();
        result(&self.runtime, move || {
            store.forget(&id)?;
            open_anew(&files, &id);
            Ok(())
        })
    }

    fn trash(&self, id: &str) -> Fut<Result<()>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        let files = self.files.clone();
        result(&self.runtime, move || {
            store.trash(&id)?;
            open_anew(&files, &id);
            Ok(())
        })
    }

    fn probe_java(&self, exe: PathBuf) -> Fut<Result<u32>> {
        task(&self.runtime, async move { java::probe(&exe).await })
    }

    fn installed_java(&self, vendor: JavaVendor, major: u32) -> Fut<Option<JavaHome>> {
        let java = self.ctx.java.clone();
        blocking(
            &self.runtime,
            || None,
            move || java.find(vendor, major, JavaNeed::Run),
        )
    }

    fn open_logs(&self) -> Fut<std::result::Result<(), OpenError>> {
        let logs = self.ctx.paths.logs.clone();
        blocking(
            &self.runtime,
            || Err(OpenError::Failed),
            move || open::open(&logs, &Place::Folder(RelPath::root())),
        )
    }

    fn open_notices(&self) -> Fut<std::result::Result<(), OpenError>> {
        let paths = self.ctx.paths.clone();
        blocking(
            &self.runtime,
            || Err(OpenError::Failed),
            move || notices::show(&paths),
        )
    }

    fn memory_total(&self) -> Fut<u32> {
        blocking(&self.runtime, || 0, win::memory_mb)
    }

    fn check_parent(&self, dir: PathBuf) -> Fut<ParentFolder> {
        let unknown = || ParentFolder {
            writable: false,
            one_drive: false,
            own: false,
        };
        let one_drives = ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        let store = self.ctx.store.clone();
        blocking(&self.runtime, unknown, move || ParentFolder {
            own: matches!(store.check_parent(&dir), Err(Error::OwnFolder(_))),
            ..look_at_parent(&dir, &one_drives)
        })
    }

    fn address(&self, id: &str) -> Fut<std::result::Result<String, NoAddress>> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        blocking(
            &self.runtime,
            || Err(NoAddress::Unknown),
            move || match supervisor.listening(&id) {
                Ok((0, _)) => Err(NoAddress::RandomPort),
                Ok((port, ip)) => join_address(port, ip),
                Err(_) => Err(NoAddress::Unknown),
            },
        )
    }

    fn open(&self, id: &str, place: Place) -> Fut<std::result::Result<(), OpenError>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        blocking(
            &self.runtime,
            || Err(OpenError::Failed),
            move || {
                // A server that cannot be read can still be shown.
                let dir = listed_dir(&store, &id).ok_or(OpenError::Gone)?;
                open::open(&dir, &place)
            },
        )
    }

    fn clean_leftovers(&self) -> Fut<()> {
        let paths = self.ctx.paths.clone();
        self.runtime.spawn(clean_after_update());
        blocking(
            &self.runtime,
            || (),
            move || {
                if let Ok(places) = own_places() {
                    places.clean_new();
                    installed::note_version(places.exe());
                }
                clean_leftovers(&paths);
                places::clean(&paths);
            },
        )
    }

    fn orphans(&self) -> Fut<Vec<Orphan>> {
        let supervisor = self.supervisor.clone();
        blocking(&self.runtime, Vec::new, move || supervisor.orphans())
    }

    fn kill_orphan(&self, orphan: &Orphan) -> Fut<Result<()>> {
        let (supervisor, orphan) = (self.supervisor.clone(), orphan.clone());
        result(&self.runtime, move || supervisor.kill_orphan(&orphan))
    }

    fn look_for_update(&self) -> Fut<Result<Option<Release>>> {
        let (feed, http) = (self.feed.clone(), self.ctx.http.clone());
        task(&self.runtime, async move {
            feed.look(&http, Version::own()).await
        })
    }

    fn fetch_update(&self, release: &Release) -> (watch::Receiver<u64>, Fut<Result<()>>) {
        let cancel = CancellationToken::new();
        let before = std::mem::replace(&mut *self.fetching(), cancel.clone());
        before.cancel();
        let (done, hears) = watch::channel(0);
        let (feed, http) = (self.feed.clone(), self.ctx.http.clone());
        let release = release.clone();
        let fetched = task(&self.runtime, async move {
            let places = own_places()?;
            let on = move |bytes, _| {
                done.send_replace(bytes);
            };
            feed.fetch(&http, &release, &places, &on, &cancel).await
        });
        (hears, fetched)
    }

    fn cancel_update(&self) {
        self.fetching().cancel();
    }

    fn arm_update(&self, release: &Release) {
        let armed = own_places().map(|places| {
            After::Exchange(Exchange {
                places,
                release: release.clone(),
            })
        });
        self.arm(armed.ok());
    }

    fn kept_in(&self) -> Fut<[KeptIn; 2]> {
        let paths = self.ctx.paths.clone();
        blocking(&self.runtime, Default::default, move || {
            [Kind::Java, Kind::Cache].map(|kind| KeptIn {
                chosen: paths.chosen(kind).map(Path::to_path_buf),
                wrong: paths.kind_present(kind).err().map(|error| explain(&error)),
            })
        })
    }

    fn move_place(&self, kind: Kind, to: PathBuf) -> Fut<Result<()>> {
        let (paths, catalog) = (self.ctx.paths.clone(), self.ctx.catalog.clone());
        result(&self.runtime, move || {
            let present = Spots::present(&paths);
            let mut wanted = present.clone();
            match kind {
                Kind::Java => wanted.java.clone_from(&to),
                Kind::Cache => wanted.cache.clone_from(&to),
            }
            places::check(&paths, &present, &wanted)?;
            catalog.keep_on_disk(false);
            places::change(&paths, kind, &to).inspect_err(|_| catalog.keep_on_disk(true))
        })
    }

    fn arm_restart(&self) {
        self.arm(Some(After::Restart));
    }

    // Schedules

    fn plans(&self, id: &str) -> Fut<Result<Plans>> {
        let (plans, id) = (self.ctx.plans.clone(), id.to_string());
        result(&self.runtime, move || plans.get(&id))
    }

    fn change_schedules(&self, id: &str, change: ScheduleChange) -> Fut<Result<Plans>> {
        let (plans, id) = (self.ctx.plans.clone(), id.to_string());
        result(&self.runtime, move || {
            plans.change(&id, |plans| apply_schedule_change(plans, change))
        })
    }

    fn schedule_next(&self, _id: &str) -> HashMap<String, SystemTime> {
        // Task 7 joins the schedule engine to this.
        HashMap::new()
    }

    fn run_schedule(&self, _id: &str, _schedule: &str) -> Fut<Result<()>> {
        // Task 7 joins the schedule engine to this.
        Box::pin(std::future::ready(Ok(())))
    }

    fn stop_schedule(&self, _id: &str, _schedule: &str) {
        // Task 7 joins the schedule engine to this.
    }

    fn running_schedules(&self) -> watch::Receiver<Vec<Running>> {
        // Task 7 joins the schedule engine to this.
        watch::channel(Vec::new()).1
    }
}

/// Where new versions of the app come from.
fn feed() -> Feed {
    // Never in what is shipped: it lets the environment say whom to believe.
    #[cfg(feature = "update-rehearsal")]
    if let (Ok(releases), Ok(key)) = (
        std::env::var("MCSM_UPDATE_FEED"),
        std::env::var("MCSM_UPDATE_KEY"),
    ) && let Ok(key) = std::fs::read(key).unwrap_or_default().try_into()
    {
        return Feed::new(&releases, key);
    }
    Feed::official()
}

fn own_places() -> Result<Places> {
    let exe = std::env::current_exe().map_err(|source| Error::Io {
        path: PathBuf::new(),
        source,
    })?;
    Ok(Places::of(&exe))
}

/// The version before may still wait to hear that this one is up.
async fn clean_after_update() {
    let Ok(places) = own_places() else {
        return;
    };
    for _ in 0..10 {
        let cleaning = places.clone();
        let clean = tokio::task::spawn_blocking(move || cleaning.clean_old());
        if clean.await.unwrap_or(true) {
            return;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// What the files were opened for. A server can be listed anew in another
/// folder under the same id, and what is locked in it goes by the rest.
#[derive(PartialEq)]
struct OpenedFor {
    /// How often [`open_anew`] had been asked.
    anew: u64,
    dir: PathBuf,
    launch: LaunchSpec,
    running: bool,
    world: Option<String>,
}

type Opened = (OpenedFor, Arc<ServerFiles>);

#[derive(Clone)]
struct CoreFiles {
    id: String,
    store: Arc<Store>,
    supervisor: Arc<Supervisor>,
    runtime: Handle,
    anew: Arc<AtomicU64>,
    open: Arc<Mutex<Option<Opened>>>,
    /// Held by the change that is under way.
    turn: Arc<Mutex<()>>,
}

impl CoreFiles {
    /// Runs `work` on the server's files, opened anew when what is locked in them
    /// has changed. For what only reads or adds.
    fn with<T: Send + 'static>(
        &self,
        work: impl FnOnce(&ServerFiles) -> Result<T> + Send + 'static,
    ) -> Fut<Result<T>> {
        let this = self.clone();
        result(&self.runtime, move || this.look(work))
    }

    /// `with` for what changes or takes something that is there: the server is
    /// neither started nor removed meanwhile, and one change comes after the other.
    fn change<T: Send + 'static>(
        &self,
        work: impl FnOnce(&ServerFiles) -> Result<T> + Send + 'static,
    ) -> Fut<Result<T>> {
        let this = self.clone();
        result(&self.runtime, move || this.change_now(None, work))
    }

    fn look<T>(&self, work: impl FnOnce(&ServerFiles) -> Result<T>) -> Result<T> {
        // Before the list is looked at, so that a change after this counts
        // the next time.
        let anew = self.anew.load(Ordering::SeqCst);
        self.store.with_server(&self.id, |server| {
            work(&self.opened(anew, server, self.supervisor.in_use(server)))
        })
    }

    fn change_now<T>(
        &self,
        seen: Option<(bool, Option<u64>)>,
        work: impl FnOnce(&ServerFiles) -> Result<T>,
    ) -> Result<T> {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        let anew = self.anew.load(Ordering::SeqCst);
        self.supervisor
            .change_files(&self.id, seen, |server, running| {
                work(&self.opened(anew, server, running))
            })
    }

    fn opened(&self, anew: u64, server: &Server, running: bool) -> Arc<ServerFiles> {
        let now = OpenedFor {
            anew,
            dir: server.dir.clone(),
            launch: server.config.launch.clone(),
            running,
            world: self.supervisor.world(&self.id),
        };
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((before, files)) = &*open
            && *before == now
        {
            return files.clone();
        }
        let mut files = self.store.files(server, now.running);
        if let Some(world) = &now.world {
            files = files.with_world(world);
        }
        let files = Arc::new(files);
        *open = Some((now, files.clone()));
        files
    }
}

impl FilesApi for CoreFiles {
    fn list(&self, dir: RelPath) -> Fut<Result<Vec<FileEntry>>> {
        self.with(move |files| files.list(&dir))
    }

    fn search(&self, query: String, limit: usize) -> Fut<Result<Vec<(RelPath, FileEntry)>>> {
        self.with(move |files| Ok(files.search(&query, limit)))
    }

    fn create_dir(&self, at: RelPath) -> Fut<Result<()>> {
        self.with(move |files| files.create_dir(&at))
    }

    fn rename(&self, from: RelPath, name: String) -> Fut<Result<()>> {
        self.change(move |files| files.rename(&from, &name))
    }

    fn trash(&self, paths: Vec<RelPath>, confirmed: bool) -> Fut<Result<Removed>> {
        self.change(move |files| files.trash(&paths, confirmed).map(Removed::Core))
    }

    fn delete_for_good(&self, paths: Vec<RelPath>, confirmed: bool) -> Fut<Result<()>> {
        self.change(move |files| files.delete_for_good(&paths, confirmed))
    }

    fn undo(&self, removed: Removed) -> Fut<Result<()>> {
        self.change(move |files| match removed {
            Removed::Core(undo) => files.undo(undo),
            // Only the demo makes these.
            Removed::Demo(_) => Err(Error::OtherFolder),
        })
    }

    fn import(
        &self,
        sources: Vec<PathBuf>,
        into: RelPath,
        on_conflict: OnConflict,
        confirmed: Confirmed,
    ) -> Fut<Result<Imported>> {
        let this = self.clone();
        result(&self.runtime, move || {
            // The copying can take long, and the server may be used meanwhile.
            let shown = confirmed.entries.as_deref();
            let copied = this.look(|files| files.copy_in(&sources, &into, on_conflict, shown))?;
            let import = match copied {
                CopiedIn::Conflicts(names) => return Ok(Imported::Conflicts(names)),
                CopiedIn::Ready(import) => import,
            };
            let seen = (confirmed.off, confirmed.last_run);
            this.change_now(Some(seen), |files| files.publish(*import))
        })
    }

    fn read_text(&self, path: RelPath) -> Fut<Result<TextFile>> {
        self.with(move |files| files.read_text(&path))
    }

    fn write_text(&self, path: RelPath, original: TextFile, text: String) -> Fut<Result<TextFile>> {
        self.change(move |files| files.write_text(&path, &original, &text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcsm_core::{
        run::{Problem, RunState},
        store::{CloseBehavior, Pace},
    };

    fn core() -> (tempfile::TempDir, tokio::runtime::Runtime, CoreBackend) {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        (temp, runtime, backend)
    }

    #[test]
    fn a_server_folder_that_is_gone_is_listed_as_broken() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("home").join("MinecraftServers").join("a");
        let config: ServerConfig = serde_json::from_value(serde_json::json!({
            "schema": 1, "id": "a", "name": "a", "kind": "paper", "loader": null,
            "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
            "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
            "color": 0
        }))
        .unwrap();
        backend.ctx.store.add(&dir, &config).unwrap();

        let listed = gpui_kit::block_on(backend.servers());
        assert!(
            matches!(&listed[..], [ServerEntry::Ok { server, icon: None }] if server.config == config),
            "{listed:?}"
        );

        std::fs::write(dir.join("server.json"), "no").unwrap();
        let listed = gpui_kit::block_on(backend.servers());
        assert!(
            matches!(
                &listed[..],
                [ServerEntry::Broken {
                    why: BrokenWhy::Unreadable,
                    ..
                }]
            ),
            "{listed:?}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
        let listed = gpui_kit::block_on(backend.servers());
        assert!(
            matches!(
                &listed[..],
                [ServerEntry::Broken {
                    why: BrokenWhy::Missing,
                    ..
                }]
            ),
            "{listed:?}"
        );
    }

    #[test]
    fn an_icon_that_claims_to_be_huge_is_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        // The start of a PNG, as far as the end of its size.
        let png = |width: u32, height: u32| {
            let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
            bytes.extend(width.to_be_bytes());
            bytes.extend(height.to_be_bytes());
            bytes
        };
        let shown = |bytes: &[u8]| {
            std::fs::write(dir.path().join("server-icon.png"), bytes).unwrap();
            icon_of(dir.path()).is_some()
        };
        for (width, height) in [(64, 64), (1, 1), (1024, 1024)] {
            assert!(shown(&png(width, height)), "{width} x {height}");
        }
        for (width, height) in [(0, 64), (64, 0), (1025, 64), (64, 1025), (1 << 31, 1 << 31)] {
            assert!(!shown(&png(width, height)), "{width} x {height}");
        }
        let whole = png(64, 64);
        for length in 0..whole.len() {
            assert!(!shown(&whole[..length]), "cut at {length}");
        }
        // The size is only there if this part comes first.
        let mut other = whole;
        other[12..16].copy_from_slice(b"tEXt");
        assert!(!shown(&other));
    }

    #[test]
    fn a_folder_for_new_servers_is_looked_at_and_left_as_it_was() {
        let temp = tempfile::tempdir().unwrap();
        let count = |dir: &Path| std::fs::read_dir(dir).unwrap().count();
        let at = look_at_parent(temp.path(), &[]);
        assert_eq!((at.writable, at.one_drive), (true, false));
        // One that is not there yet, and stays so.
        let later = temp.path().join("later").join("servers");
        assert!(look_at_parent(&later, &[]).writable);
        assert_eq!(count(temp.path()), 0);

        let file = temp.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(!look_at_parent(&file, &[]).writable);
        assert!(!look_at_parent(&file.join("below"), &[]).writable);
        assert!(!look_at_parent(Path::new("servers"), &[]).writable);

        for named in ["OneDrive", "OneDrive - 회사"] {
            assert!(look_at_parent(&temp.path().join(named).join("a"), &[]).one_drive);
        }
        let root = temp.path().join("Cloud");
        let inside = temp.path().join("cloud").join("a");
        assert!(look_at_parent(&inside, std::slice::from_ref(&root)).one_drive);
        assert!(!look_at_parent(&temp.path().join("cloudy"), &[root]).one_drive);
    }

    #[test]
    fn a_junction_does_not_hide_one_drive() {
        let temp = tempfile::tempdir().unwrap();
        for (real, roots) in [
            ("OneDrive", vec![]),
            ("Cloud", vec![temp.path().join("Cloud")]),
        ] {
            let real = temp.path().join(real);
            std::fs::create_dir_all(&real).unwrap();
            let alias = temp.path().join("alias");
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([&alias, &real])
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(made.success());
            let at = look_at_parent(&alias.join("servers"), &roots);
            std::fs::remove_dir(&alias).unwrap();
            assert!(at.one_drive, "{real:?}");
        }
    }

    #[test]
    fn an_agreed_start_writes_the_eula_and_then_looks_at_the_rest() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("home").join("MinecraftServers").join("a");
        let config: ServerConfig = serde_json::from_value(serde_json::json!({
            "schema": 1, "id": "a", "name": "a", "kind": "paper", "loader": null,
            "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
            "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
            "color": 0
        }))
        .unwrap();
        backend.ctx.store.add(&dir, &config).unwrap();

        // There is no jar, so nothing is run and no Java is asked for.
        let started = gpui_kit::block_on(backend.start_agreeing("a", false));
        let Err(StartError::Problems(problems)) = started else {
            panic!("{started:?}");
        };
        assert!(
            !problems.contains(&Problem::EulaNotAccepted),
            "{problems:?}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("eula.txt")).unwrap(),
            "eula=true\n"
        );
    }

    #[test]
    fn settings_are_kept() {
        let (_temp, _runtime, backend) = core();
        let mut settings = gpui_kit::block_on(backend.settings());
        settings.close = CloseBehavior::StopServers;
        settings.nav_folded = true;
        gpui_kit::block_on(backend.save_settings(settings.clone())).unwrap();
        assert_eq!(gpui_kit::block_on(backend.settings()), settings);
    }

    #[test]
    fn the_pace_that_is_written_is_the_one_the_servers_are_read_at() {
        let (temp, _runtime, backend) = core();
        let mut settings = gpui_kit::block_on(backend.settings());
        assert_eq!(backend.supervisor.pace(), Pace::FiveSeconds);
        settings.look_pace = Pace::Second;
        gpui_kit::block_on(backend.save_settings(settings.clone())).unwrap();
        assert_eq!(backend.supervisor.pace(), Pace::Second);

        // A write that fails changes nothing: a folder is where the file goes.
        let file = find(temp.path(), "settings.json").unwrap();
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        settings.look_pace = Pace::TenSeconds;
        assert!(gpui_kit::block_on(backend.save_settings(settings)).is_err());
        assert_eq!(backend.supervisor.pace(), Pace::Second);
    }

    #[test]
    fn jobs_start_and_retry_from_a_thread_outside_tokio() {
        let (_temp, _runtime, backend) = core();
        // No runtime is entered here, which `start_install` and `retry` need.
        backend.retry_job(7);
        let id = backend.install(InstallRequest {
            name: "a".into(),
            kind: ServerKind::Paper,
            loader: None,
            game: "26.4.1".into(),
            build: None,
            memory_mb: 1024,
            java: JavaChoice::Auto,
            parent_dir: None,
            // Refused before anything is asked of anyone.
            eula_accepted: false,
        });
        let mut jobs = backend.jobs();
        gpui_kit::block_on(async {
            jobs.wait_for(|jobs| {
                jobs.iter().any(|job| {
                    job.id == id && !matches!(job.state, mcsm_core::jobs::JobState::Active)
                })
            })
            .await
            .unwrap();
        });
        backend.retry_job(id);
        assert_eq!(backend.jobs().borrow().len(), 2);
    }

    /// Lists a server that cannot start: nothing of it is there.
    fn add(backend: &CoreBackend, dir: &Path, id: &str) {
        let config: ServerConfig = serde_json::from_value(serde_json::json!({
            "schema": 1, "id": id, "name": id, "kind": "paper", "loader": null,
            "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
            "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
            "color": 0
        }))
        .unwrap();
        backend.ctx.store.add(dir, &config).unwrap();
    }

    #[test]
    fn a_stop_after_a_start_wins_whatever_runs_first() {
        let (temp, _runtime, backend) = core();
        add(&backend, &temp.path().join("a"), "a");
        for how in ["start", "restart"] {
            for asked in ["stop", "stop_all"] {
                // The start is slow to get going: the stop is done first.
                let gate = backend.hold_starts();
                let starting = match how {
                    "start" => backend.start("a", false),
                    _ => backend.restart("a"),
                };
                match asked {
                    "stop" => gpui_kit::block_on(backend.stop("a")).unwrap(),
                    _ => gpui_kit::block_on(backend.stop_all(Duration::from_secs(5))),
                }
                gate.send_replace(false);
                let result = gpui_kit::block_on(starting);
                assert!(
                    matches!(result, Err(StartError::Other(Error::Cancelled))),
                    "{how}, {asked}: {result:?}"
                );
                assert_eq!(backend.state("a").borrow().state, RunState::Stopped);
            }
        }
        // A start that is asked for after a stop goes on, and finds that there
        // is nothing to start.
        gpui_kit::block_on(backend.stop("a")).unwrap();
        backend.hold_starts().send_replace(false);
        let result = gpui_kit::block_on(backend.start("a", false));
        assert!(matches!(result, Err(StartError::Problems(_))), "{result:?}");
    }

    #[test]
    fn a_stop_that_comes_while_a_start_launches_stops_what_was_launched() {
        let asked = Arc::new(watch::Sender::new(()));
        let kept = asked.clone();
        let stopped_again = Arc::new(Mutex::new(false));
        let (stops, again) = (asked.subscribe(), stopped_again.clone());
        let result = gpui_kit::block_on(unless_stopped(
            stops,
            async move {
                asked.send_replace(());
                Ok(())
            },
            async move {
                *again.lock().unwrap() = true;
                Ok(())
            },
        ));
        assert!(result.is_ok());
        assert!(*stopped_again.lock().unwrap());
        drop(kept);
    }

    #[test]
    fn files_are_opened_anew_for_a_server_that_is_listed_elsewhere() {
        let (temp, _runtime, backend) = core();
        let (first, second) = (temp.path().join("first"), temp.path().join("second"));
        add(&backend, &first, "a");
        std::fs::write(first.join("one.txt"), "").unwrap();
        let files = backend.files("a");
        let names = || {
            let listed = gpui_kit::block_on(files.list(RelPath::root())).unwrap();
            listed
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>()
        };
        assert!(names().contains(&"one.txt".to_string()));

        backend.ctx.store.forget("a").unwrap();
        add(&backend, &second, "a");
        std::fs::write(second.join("two.txt"), "").unwrap();
        let now = names();
        assert!(now.contains(&"two.txt".to_string()), "{now:?}");
        assert!(!now.contains(&"one.txt".to_string()), "{now:?}");
    }

    #[test]
    fn files_are_opened_anew_once_a_server_was_listed_or_unlisted() {
        for how in ["forget", "trash", "relist"] {
            let (temp, _runtime, backend) = core();
            let dir = temp.path().join("a");
            add(&backend, &dir, "a");
            std::fs::write(dir.join("one.txt"), "").unwrap();
            let files = backend.files("a");
            let names = || {
                let listed = gpui_kit::block_on(files.list(RelPath::root()));
                listed.map(|listed| listed.into_iter().map(|e| e.name).collect::<Vec<_>>())
            };
            assert!(names().unwrap().contains(&"one.txt".to_string()));

            // Another folder in its place, with the same path, id and launch
            // file.
            let config = std::fs::read(dir.join("server.json")).unwrap();
            let replace = || {
                if dir.exists() {
                    std::fs::remove_dir_all(&dir).unwrap();
                }
                std::fs::create_dir(&dir).unwrap();
                std::fs::write(dir.join("two.txt"), "").unwrap();
            };
            match how {
                "forget" => {
                    gpui_kit::block_on(backend.forget("a")).unwrap();
                    replace();
                    add(&backend, &dir, "a");
                }
                "trash" => {
                    // A folder that is gone is only unlisted: nothing goes to
                    // the Recycle Bin.
                    std::fs::remove_dir_all(&dir).unwrap();
                    gpui_kit::block_on(backend.trash("a")).unwrap();
                    replace();
                    add(&backend, &dir, "a");
                }
                _ => {
                    backend.ctx.store.forget("a").unwrap();
                    replace();
                    std::fs::write(dir.join("server.json"), &config).unwrap();
                    gpui_kit::block_on(backend.relist(dir.clone(), Seen::of(&dir).unwrap()))
                        .unwrap();
                }
            }
            let now = names();
            assert!(
                now.as_ref()
                    .is_ok_and(|now| now.contains(&"two.txt".to_string())),
                "{how}: {now:?}"
            );
        }
    }

    #[test]
    fn a_server_keeps_its_files_where_nothing_was_listed_or_unlisted() {
        for how in ["import", "forget", "trash"] {
            let (temp, _runtime, backend) = core();
            let dir = temp.path().join("a");
            add(&backend, &dir, "a");
            let files = backend.files("a");
            let list = || gpui_kit::block_on(files.list(RelPath::root()));
            list().unwrap();

            // Another folder takes its place without the list knowing. Files
            // that were kept still notice; files opened anew would not.
            let config = std::fs::read(dir.join("server.json")).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
            if how != "import" {
                // The list cannot be written, so it fails to be unlisted. The
                // folder is gone, so nothing goes to the Recycle Bin.
                let saved = temp.path().join("local");
                let list_file = find(&saved, "servers.json").unwrap();
                std::fs::remove_file(&list_file).unwrap();
                std::fs::create_dir(&list_file).unwrap();
                let done = match how {
                    "forget" => gpui_kit::block_on(backend.forget("a")),
                    _ => gpui_kit::block_on(backend.trash("a")),
                };
                assert!(done.is_err(), "{how}: {done:?}");
            }
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("server.json"), &config).unwrap();
            let kept = |when: &str| {
                let listed = list();
                assert!(
                    matches!(listed, Err(Error::RootChanged(_))),
                    "{how}, {when}: {listed:?}"
                );
            };
            if how == "import" {
                // One of a folder that is not there, which fails.
                let id = backend.import(ImportRequest {
                    seen: Seen::of(&dir).unwrap(),
                    dir: temp.path().join("none"),
                    name: "b".into(),
                    kind: ServerKind::Paper,
                    loader: None,
                    game: "26.4.1".into(),
                    build: None,
                    memory_mb: 1024,
                    java: JavaChoice::Auto,
                    launch: LaunchSpec::Jar {
                        file: "s.jar".into(),
                    },
                    eula_accepted: false,
                });
                kept("while it runs");
                let mut jobs = backend.jobs();
                gpui_kit::block_on(jobs.wait_for(|jobs| {
                    jobs.iter().any(|job| {
                        job.id == id && matches!(job.state, mcsm_core::jobs::JobState::Failed(_))
                    })
                }))
                .unwrap();
            }
            kept("after it failed");
        }
    }

    /// The file of this name somewhere under `dir`.
    fn find(dir: &Path, name: &str) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path, name) {
                    return Some(found);
                }
            } else if entry.file_name() == name {
                return Some(path);
            }
        }
        None
    }

    #[test]
    fn a_server_that_does_not_run_is_not_killed_and_takes_no_command() {
        let (_temp, _runtime, backend) = core();
        // There is no such stop, which is no error.
        gpui_kit::block_on(backend.kill_stopping("x", SystemTime::now())).unwrap();
        assert!(matches!(
            gpui_kit::block_on(backend.send("x", Some(1), "say hi")),
            Err(Error::NotRunning(_))
        ));
        gpui_kit::block_on(backend.stop_all(Duration::from_secs(1)));
    }

    #[test]
    fn saving_a_schedule_through_core_backend_keeps_the_stored_last() {
        use mcsm_core::plans::{LastRun, RunResult};
        let (_temp, _runtime, backend) = core();
        assert_eq!(
            gpui_kit::block_on(backend.plans("a")).unwrap(),
            Plans::default()
        );

        let added = gpui_kit::block_on(
            backend.change_schedules("a", ScheduleChange::Add(Template::DailyRestart)),
        )
        .unwrap();
        assert_eq!(added.schedules.len(), 1);
        let id = added.schedules[0].id.clone();

        // Simulate the schedule engine writing `last` to the store.
        let recorded = LastRun {
            at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            result: RunResult::Done,
        };
        backend
            .ctx
            .plans
            .change("a", |plans| {
                plans.schedules[0].last = Some(recorded.clone());
                Ok(())
            })
            .unwrap();

        // Saving a stale copy with `last: None` preserves the stored `last`.
        let mut edited = added.schedules[0].clone();
        edited.on = false;
        edited.last = None;
        let saved = gpui_kit::block_on(backend.change_schedules("a", ScheduleChange::Save(edited)))
            .unwrap();
        assert!(!saved.schedules[0].on);
        assert_eq!(saved.schedules[0].last, Some(recorded));

        // Deleting removes it.
        let after =
            gpui_kit::block_on(backend.change_schedules("a", ScheduleChange::Delete(id))).unwrap();
        assert!(after.schedules.is_empty());

        // Switching on an empty schedule is refused.
        let empty =
            gpui_kit::block_on(backend.change_schedules("a", ScheduleChange::Add(Template::Empty)))
                .unwrap();
        let mut turned_on = empty.schedules[0].clone();
        turned_on.on = true;
        assert!(
            gpui_kit::block_on(backend.change_schedules("a", ScheduleChange::Save(turned_on)))
                .is_err()
        );
    }
}
