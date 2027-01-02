//! A backend that touches no disk, no network and no server: what it was asked
//! is remembered, and what it says comes from whoever holds it.
//!
//! [`DemoBackend::mockup`] is what `--demo` shows, the data of
//! `docs/design/manager.html`. The tests start from [`DemoBackend::new`] and
//! change states themselves.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

// The firewall has an `Asked` of its own.
use mcsm_core::friends::{Added, AskFirst, Asked as Unlisted, Defaults};
use mcsm_core::{
    Error, Result,
    backup::{
        self, Auto, BackupInfo, BackupJob, Cause, Chosen, MayStop, Tab, What, full::FullMade,
        keep::Doomed,
    },
    catalog::Cached,
    config::{Change, ConfigFile, Document},
    content::{
        ChangeId, Done, Edit, Item as ContentItem, ItemId, Kind as ContentKind, Left, Looked,
        OnBytes, Own, Told as ContentTold,
        choose::Choice,
        modrinth::{Page as SearchPage, Query, Version, What as SearchWhat},
        worlds::{FoundWorld, PutWorld, World},
    },
    copy::{CopyRequest, CopySizes},
    core_change::{CanChange, Concern, CoreWish, Undo as CoreUndo, Why},
    files::TextFile,
    import::{Folder, Found, ImportRequest, Seen},
    install::{InstallRequest, InstallWarning, Step},
    java::JavaHome,
    jobs::{JobState, JobView},
    layout::{Group, Item, Layout, LayoutChange, check_change},
    metrics::{self, FolderSize, Mark, MarkKind, Net, Overview, Reading, Space, Usage},
    model::{ArclightLoader, JavaChoice, JavaVendor, LaunchSpec, Server, ServerConfig, ServerKind},
    net_agent::{NetState, NoNet},
    packs::{
        CanUpdate, Leave, PackAbout, PackChanged, PackRequest, PackUndo, Read as PackRead, Source,
    },
    people::{Account, Found as FoundPlayer, People, lists},
    ping::Players,
    places::Kind,
    plans::{
        AUTO_BACKUP, BackupPlan, BadSchedule, Days, LastRun, Plans, Power, RunResult, Schedule,
        Step as ScheduleStep, TimeOfDay, When,
    },
    provider::{Build, Channel, GameVersion},
    reach::{Found as FoundOutside, Held, PortKey, firewall::Asked},
    rights::{Need, Use},
    run::{ConsoleLine, Level, Orphan, Problem, RunSnapshot, RunState, StartError},
    schedule::{Clock as _, Local, Running, Told, WindowsClock, next as next_schedule},
    store::{AppSettings, CloseBehavior, Pace},
    update::Release,
    web_files::WebFile,
};
use mcsm_link::Place as FilePlace;
use tokio::sync::{broadcast, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    backend::{
        AddressNews, Backend, BrokenWhy, Changed, Connection, ConnectionChange, CoreSeen, FilesApi,
        Fut, KeptIn, NoAddress, ParentFolder, ScheduleChange, ServerChanges, ServerEntry, Settings,
        WayBack, Who, apply_schedule_change,
    },
    link::chosen::{Choices, Put, Sent},
    messages::explain,
    open::{OpenError, Place},
};

mod config;
mod content;
mod files;
mod link;
pub use link::{demo_added, demo_server_file, draft_server_files};
mod own;
mod packs;
mod people;
mod reach;
mod rights;
pub use reach::DEMO_OUTSIDE;
pub use rights::RightsAnswer;

pub use config::ConfigCall;
pub use files::FileCall;

/// What the backend was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// The two services outside are asked about the server.
    CheckOutside(String),
    NoteCheck(String),
    ChangeConnection(String, ConnectionChange),
    /// The last says whether rules that block the Java are switched off.
    Allow(String, bool),
    /// A rule of the app's own for this port is taken away.
    Close(String, PortKey),
    /// Windows asks for a folder.
    AllowFolder(PathBuf, Use),
    /// The automatic backup that failed as this job is made anew.
    /// Who has the ports of the server is looked at, before it is started.
    PortsHeld(String),
    /// The server and what was asked to become of its contents.
    ChangeContent(String, Vec<String>),
    /// A server of a modpack, by its name.
    MakePack(String),
    /// The server, and whether it may be stopped for it.
    UpdatePack(String, bool),
    UndoPack(String, bool),
    ForgetKept(String),
    /// The server, and the kept file that was read.
    ReadKept(String, String),
    TakeBackContent(String),
    DropContentWaiting(String),
    /// The server, and the name or address that was looked at.
    LookAt(String, String),
    /// The owner of the server was told that a file of theirs is a program.
    Warned(String),
    PutWorld(String, String),
    UseWorld(String, String, bool),
    TrashWorld(String, String),
    CleanLeftovers,
    Orphans,
    RefreshCatalog,
    SaveSettings(AppSettings),
    Start(String, bool),
    Restart(String),
    StartAgreeing(String, bool),
    Stop(String),
    KillStopping(String, SystemTime),
    Send(String, String),
    StopAll,
    RefreshBuilds(ServerKind, String),
    InspectFolder(PathBuf),
    Relist(PathBuf),
    Import(String),
    Install(String),
    CancelJob(u64),
    RetryJob(u64),
    ClearFinishedJobs,
    Recount(String),
    Update(String),
    Forget(String),
    Trash(String),
    KillOrphan(String),
    Open(String, Place),
    OpenLogs,
    OpenNotices,
    ProbeJava(PathBuf),
    LookForUpdate,
    FetchUpdate(String),
    CancelUpdate,
    ArmUpdate(String),
    MovePlace(Kind, PathBuf),
    ArmRestart,
    // Schedules
    ChangeSchedules(String, ScheduleChange),
    RunSchedule(String, String),
    StopSchedule(String, String),
    // Backups
    SessionGoesOn,
    BackUp(String, String),
    BackUpAuto(String, Cause),
    CancelBackup(u64),
    DeleteBackup(String, Tab, String),
    KeepBackup(String, String, bool),
    NoteBackup(String, String, String),
    ExportBackup(String, String, PathBuf),
    /// The last says whether the server may be stopped for it.
    RestoreBackup(String, Tab, String, What, bool),
    SetBackupPlan(String, BackupPlan, bool),
    BackupPlanDeletes(String, BackupPlan),
    ShowBackup(String, String),
    OpenBackupFolder(String),
    NewerGame(String, String),
    StartWithWindows(bool),
    // Layout
    ChangeLayout(LayoutChange),
    TotalBackupDeletes(u32),
    // The core of a server
    CanChangeCore(String, CoreWish),
    ChangeCore(String, CoreWish, CoreSeen),
    UndoCore(String),
    /// Whether the change or the undo that was asked just before may stop
    /// the server.
    CoreMayStop(String, MayStop),
    EmptyCores,
    // Copies, by the server that is copied.
    Copy(String),
    // The players of a server
    EditPeople(String, lists::Edit),
    UndoPeople(String, WayBack),
    Kick(String, String),
    /// The server, the name and the reason.
    BanWithIp(String, String, Option<String>),
    FindPlayer(String, String),
    /// The server and the name of a row.
    PlayerAnew(String, String),
}

struct DemoServer {
    config: ServerConfig,
    /// Where it is: a change of the folder for new servers moves none.
    dir: PathBuf,
    /// Why it cannot be read, if so.
    broken: Option<BrokenWhy>,
    state: watch::Sender<RunSnapshot>,
    /// The number of the run it has, and how many it has had.
    run: Option<u64>,
    runs: u64,
    overview: watch::Sender<Overview>,
    console: Vec<ConsoleLine>,
    lines: broadcast::Sender<ConsoleLine>,
}

#[derive(Default)]
struct Inner {
    servers: Vec<DemoServer>,
    calls: Vec<Call>,
    /// See [`Backend::list_is_late`].
    list_late: bool,
    leaves: Vec<MayStop>,
    orphans: Vec<Orphan>,
    /// What the next starts answer instead of starting.
    start_errors: VecDeque<StartError>,
    /// Holds a list back until it says `false`.
    held: Option<watch::Sender<bool>>,
    /// Holds saving the settings back in the same way.
    held_saves: Option<watch::Sender<bool>>,
    /// What the next force stop answers instead of ending the server.
    kill_error: Option<Error>,
    /// States follow what is asked, as with a server that does as it is told.
    auto: bool,
    /// With `auto`, a server told to stop takes too long.
    overdue: bool,
    next_job: u64,
    /// What the page for adding a server is told.
    adding: Adding,
    /// What the next command answers instead of being taken.
    send_error: Option<Error>,
    /// What the next opening answers.
    open_error: Option<OpenError>,
    /// What is said of the address, if not that of the mockup.
    address: Option<std::result::Result<String, NoAddress>>,
    /// Starts never end.
    hold_starts: bool,
    /// The commands that wait for their answer, oldest first, once they are held.
    held_sends: Option<Vec<(String, oneshot::Sender<Result<()>>)>>,
    /// Holds what is asked of the address back until it says `false`.
    held_address: Option<watch::Sender<bool>>,
    /// How often an address was asked for.
    addresses_asked: u64,
    /// Holds what is asked to watch back in the same way.
    held_overview: Option<watch::Sender<bool>>,
    /// What the settings files were asked for, by server.
    settings_calls: HashMap<String, Vec<ConfigCall>>,
    /// The servers with settings files behind links.
    linked_configs: HashSet<String>,
    linked_properties: HashSet<String>,
    /// What the next save of a settings file answers, by server and path.
    failing_saves: HashMap<(String, String), Error>,
    /// What the next move to the Recycle Bin answers.
    trash_error: Option<Error>,
    /// What the next save of the app's settings answers.
    settings_error: Option<Error>,
    installed_java: Vec<(JavaVendor, u32)>,
    /// Holds the answers to saves of settings files back.
    held_config: Option<watch::Sender<bool>>,
    /// The same for reads of them, which answer what the file held when asked.
    held_reads: VecDeque<watch::Sender<bool>>,
    /// The same for looks for worlds.
    held_worlds: VecDeque<watch::Sender<bool>>,
    held_trash: Option<watch::Sender<bool>>,
    /// Holds the checks of one folder back.
    held_checks: HashMap<PathBuf, VecDeque<watch::Sender<bool>>>,
    /// The folders that were checked, in the order they were asked.
    checked_folders: Vec<PathBuf>,
    /// The version that is newer, if any.
    update: Option<Release>,
    /// What the next look for one or its fetching answers.
    look_error: Option<Error>,
    fetch_error: Option<Error>,
    /// How much of it has arrived, once its fetching is held, and what holds it.
    held_fetch: Option<(watch::Sender<u64>, watch::Sender<bool>)>,
    kept: [KeptIn; 2],
    /// What the next move of Java or the cache answers, and what holds it.
    move_error: Option<Error>,
    held_move: Option<watch::Sender<bool>>,
    // Schedules
    schedules: DemoSchedules,
    backups: DemoBackups,
    // Layout
    layout: DemoLayout,
    overview_calls: Vec<String>,
    console_calls: Vec<String>,
    /// The server the user was last said to see.
    seen: Option<String>,
    /// The server whose room the user was last said to see.
    seen_room: Option<String>,
    cards: DemoCards,
    copying: DemoCopying,
    content: content::DemoContent,
    own: own::DemoOwn,
    packs: packs::DemoPacks,
    people: people::DemoPeople,
    reach: reach::DemoReach,
    rights: rights::DemoRights,
}

#[derive(Default)]
struct DemoSchedules {
    plans: HashMap<String, Plans>,
    next: HashMap<String, HashMap<String, SystemTime>>,
    plans_error: Option<Error>,
    held_plans: Option<watch::Sender<bool>>,
    plans_read: usize,
    change_error: Option<Error>,
    run_error: Option<Error>,
    hold_changes: bool,
    waiting_changes: VecDeque<oneshot::Sender<()>>,
    /// What is said of whether one is due soon and whether the app has to stay.
    due: bool,
    /// The same when the schedules themselves are asked.
    due_now: bool,
    held_due_now: Option<oneshot::Receiver<()>>,
    keep_app: bool,
    /// Whether a server that crashed is still to be started again.
    reviving: bool,
}

type CoreAnswers = Box<dyn Fn(&CoreWish) -> CanChange + Send>;

#[derive(Default)]
struct DemoBackups {
    overviews: HashMap<String, backup::Overview>,
    /// How often those of each server were read.
    read: HashMap<String, usize>,
    /// What the next thing asked of the backups answers.
    error: Option<Error>,
    recovered: Vec<(String, Result<Vec<String>>)>,
    core_recovered: Vec<(String, Result<Vec<String>>)>,
    /// What was not changed of the contents before a start, until it is told.
    content_left: Vec<(String, Vec<Left>)>,
    /// What each server can be changed back to.
    undos: HashMap<String, CoreUndo>,
    /// What is said of a change of a core, if not that it can be made with
    /// nothing to tell.
    answers: Option<CoreAnswers>,
    /// How often a core was changed or changed back: what was asked before
    /// the last time is not what is there.
    core_changes: u64,
    /// The answers that are held back, oldest first, once they are.
    held_core_answers: Option<VecDeque<watch::Sender<bool>>>,
    /// Holds back the end of a change and of an undo.
    held_core_change: Option<watch::Sender<bool>>,
    core_stopped: HashSet<String>,
    /// The readings of an undo that are held back, oldest first, once they are.
    held_core_undos: Option<VecDeque<watch::Sender<bool>>>,
    /// The kinds a world cannot be taken to.
    refused_kinds: Vec<(ServerKind, Why)>,
    /// How many cores are kept, and what they take.
    kept_cores: (usize, u64),
    not_saving: Vec<String>,
    made: u64,
    starts_with_windows: bool,
    /// Holds back the word that the end of a run is seen to.
    held_settling: Option<watch::Sender<bool>>,
    /// The automatic backups any new plan is said to delete.
    plan_deletes: Vec<Doomed>,
    /// The game versions that are said to be newer than the server's.
    newer_games: Vec<String>,
    /// What was asked to be put back.
    chosen: Vec<Chosen>,
    /// How many links a whole backup is said to have gone without.
    links_left_out: usize,
    /// Holds back the list of the backups.
    held_listing: Option<watch::Sender<bool>>,
    /// Holds back what is answered about a plan or a restore.
    held_answers: Option<watch::Sender<bool>>,
}

#[derive(Default)]
struct DemoLayout {
    layout: Layout,
    change_error: Option<Error>,
    hold_changes: bool,
    waiting_changes: VecDeque<oneshot::Sender<()>>,
    held_read: Option<oneshot::Receiver<()>>,
}

/// What the cards "서버" and "백업" of the app's settings are answered with.
#[derive(Default)]
struct DemoCards {
    /// Holds back whether Windows starts the app.
    held_autostart: Option<watch::Sender<bool>>,
    autostart_unreadable: bool,
    /// What the backups of all servers take, and which of them go with a limit
    /// of all.
    total_bytes: u64,
    total_deletes: Vec<Doomed>,
    /// Whether the answers to how many go are held back, and what holds each.
    holds_deletes: bool,
    held_deletes: VecDeque<watch::Sender<bool>>,
}

#[derive(Default)]
struct DemoCopying {
    /// The copies that were asked for.
    asked: Vec<CopyRequest>,
    /// What there is to copy of a server.
    sizes: HashMap<String, CopySizes>,
    /// Holds what is asked of the sizes back.
    held_sizes: Option<watch::Sender<bool>>,
    /// The servers whose folders a restore left half done.
    unfinished: HashSet<String>,
}

impl DemoBackend {
    /// The mockup with nothing under way and a world of the size the mockup of
    /// the copy says, for `--demo copy`.
    pub fn copy_mockup() -> DemoBackend {
        const GIB: u64 = 1024 * 1024 * 1024;
        let demo = DemoBackend::mockup();
        demo.set_jobs(Vec::new());
        let sizes = CopySizes {
            world: 12 * GIB / 5,
            all: 3 * GIB,
        };
        for id in demo.server_ids() {
            demo.lock().copying.sizes.insert(id, sizes);
        }
        demo
    }

    /// The same with a copy halfway, for `--demo copy-running`.
    pub fn copy_running_mockup() -> DemoBackend {
        const GIB: u64 = 1024 * 1024 * 1024;
        let demo = DemoBackend::copy_mockup();
        let id = demo.add_job("참나무 마을 (2)");
        demo.update_job(id, |job| {
            job.step = Step::Copy;
            job.done = 6 * GIB / 5;
            job.total = Some(12 * GIB / 5);
        });
        demo
    }

    /// The same with a copy that ended without some links and files, for
    /// `--demo copy-done`.
    pub fn copy_done_mockup() -> DemoBackend {
        let demo = DemoBackend::copy_mockup();
        let id = demo.add_job("참나무 마을 (2)");
        demo.finish_job(
            id,
            vec![
                InstallWarning::LinksLeftOut(2),
                InstallWarning::FilesLeftOut(1),
            ],
        );
        demo
    }

    /// The same with a first server that cannot be copied, for
    /// `--demo copy-refused`.
    pub fn copy_refused_mockup() -> DemoBackend {
        let demo = DemoBackend::copy_mockup();
        demo.set_state(
            "oak",
            RunState::Left {
                since: SystemTime::now(),
            },
        );
        demo
    }

    /// The copies that were asked for.
    pub fn copies(&self) -> Vec<CopyRequest> {
        self.lock().copying.asked.clone()
    }

    /// Whether a restore has left the folder of a server half done, from now
    /// on. It is a change of the backups.
    pub fn set_restore_unfinished(&self, id: &str, unfinished: bool) {
        {
            let mut inner = self.lock();
            match unfinished {
                true => inner.copying.unfinished.insert(id.to_string()),
                false => inner.copying.unfinished.remove(id),
            };
        }
        self.backups_changed.send_modify(|count| *count += 1);
    }

    /// The sizes of a server are not answered until they are let go.
    pub fn hold_copy_sizes(&self) {
        self.lock().copying.held_sizes = Some(watch::Sender::new(true));
    }

    pub fn release_copy_sizes(&self) {
        if let Some(held) = self.lock().copying.held_sizes.take() {
            held.send_replace(false);
        }
    }

    /// Whether Windows starts the app is not answered until it is let go.
    pub fn hold_autostart(&self) {
        self.lock().cards.held_autostart = Some(watch::Sender::new(true));
    }

    pub fn release_autostart(&self) {
        if let Some(gate) = self.lock().cards.held_autostart.take() {
            gate.send_replace(false);
        }
    }

    pub fn fail_autostart_reads(&self, fail: bool) {
        self.lock().cards.autostart_unreadable = fail;
    }

    /// How often the backups of a server were read.
    pub fn backups_read(&self, id: &str) -> usize {
        self.lock().backups.read.get(id).copied().unwrap_or(0)
    }

    /// Tells that something about the backups is different, as they do.
    pub fn set_total_backup_bytes(&self, bytes: u64) {
        self.lock().cards.total_bytes = bytes;
        self.backups_changed.send_modify(|changes| *changes += 1);
    }

    /// What is asked from now on is answered with `count` backups.
    pub fn set_total_backup_deletes(&self, count: usize) {
        self.set_total_backup_doomed(made_doomed(&["oak"], count));
    }

    /// What is asked from now on is answered with these.
    pub fn set_total_backup_doomed(&self, doomed: Vec<Doomed>) {
        self.lock().cards.total_deletes = doomed;
    }

    /// Asked from now on, how many go is not answered until it is let go.
    pub fn hold_total_backup_deletes(&self) {
        self.lock().cards.holds_deletes = true;
    }

    /// Lets the oldest of the held ones be answered.
    pub fn release_total_backup_deletes(&self) {
        if let Some(gate) = self.lock().cards.held_deletes.pop_front() {
            gate.send_replace(false);
        }
    }

    /// The mockup with a limit of all backups and no server on, for `--demo total`.
    pub fn total_mockup() -> DemoBackend {
        const GIB: u64 = 1024 * 1024 * 1024;
        let demo = DemoBackend::stopped_mockup();
        for id in demo.server_ids() {
            demo.set_state(&id, RunState::Stopped);
        }
        demo.set_jobs(Vec::new());
        demo.settings_lock().backups_limit_gb = Some(100);
        demo.set_total_backup_bytes(86 * GIB);
        demo
    }

    /// The same before there is a limit, with more than the first one takes, for
    /// `--demo total-question`.
    pub fn total_question_mockup() -> DemoBackend {
        const GIB: u64 = 1024 * 1024 * 1024;
        let demo = DemoBackend::total_mockup();
        demo.settings_lock().backups_limit_gb = None;
        demo.set_total_backup_bytes(130 * GIB);
        demo.set_total_backup_doomed(made_doomed(&["oak", "lab"], 12));
        demo
    }
}

#[derive(Default)]
struct FailedBackups {
    seen: HashSet<u64>,
    /// Those not asked for yet.
    fresh: Vec<BackupJob>,
}

pub struct DemoBackend {
    inner: Arc<Mutex<Inner>>,
    settings: Arc<Mutex<AppSettings>>,
    jobs: watch::Sender<Vec<JobView>>,
    catalog: watch::Sender<u64>,
    /// The folders of the servers.
    trees: files::Shared,
    running_schedules: watch::Sender<Vec<Running>>,
    told: broadcast::Sender<Told>,
    address_news: broadcast::Sender<AddressNews>,
    backup_jobs: watch::Sender<Vec<BackupJob>>,
    failed_backups: Mutex<FailedBackups>,
    refuses_starts: AtomicBool,
    ends_waits: AtomicBool,
    starting: Mutex<HashSet<String>>,
    backups_changed: watch::Sender<u64>,
    backup_work: watch::Sender<usize>,
    friends: link::DemoLink,
}

fn set_state_in(inner: &Mutex<Inner>, id: &str, state: RunState) {
    let mut inner = inner.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(server) = inner.servers.iter_mut().find(|s| s.config.id == id) else {
        return;
    };
    if !state.is_ours() {
        server.run = None;
    } else if server.run.is_none() {
        server.runs += 1;
        server.run = Some(server.runs);
    }
    server.state.send_replace(RunSnapshot {
        state,
        run: server.run,
        last_run: (server.runs != 0).then_some(server.runs),
        killed: false,
        asked: false,
    });
}

/// Answers a start: with what the test said, or by running the server if states
/// follow what is asked.
fn start_in(inner: &Mutex<Inner>, id: &str) -> Result<(), StartError> {
    let (error, auto) = {
        let mut inner = inner.lock().unwrap_or_else(PoisonError::into_inner);
        (inner.start_errors.pop_front(), inner.auto)
    };
    if let Some(error) = error {
        return Err(error);
    }
    content::apply(
        &mut inner.lock().unwrap_or_else(PoisonError::into_inner),
        id,
    );
    if auto {
        let since = SystemTime::now();
        set_state_in(inner, id, RunState::Running { since });
    }
    Ok(())
}

fn is_backed_up(jobs: &[BackupJob], id: &str) -> bool {
    jobs.iter()
        .any(|job| job.server_id == id && matches!(job.state, JobState::Active))
}

fn ready<T: Send + 'static>(value: T) -> Fut<T> {
    Box::pin(std::future::ready(value))
}

/// `value`, once `gate` says `false` if there is one.
/// Whether a server is on with another run than the one that may be stopped.
fn is_another_run(server: &DemoServer, may_stop: MayStop) -> bool {
    matches!((may_stop, server.run), (MayStop::Run(may), Some(run)) if may != run)
}

/// As the core, once its turn comes.
fn refuse_another_run(inner: &Mutex<Inner>, id: &str, may_stop: MayStop) -> Result<()> {
    let inner = inner.lock().unwrap_or_else(PoisonError::into_inner);
    let mut servers = inner.servers.iter().filter(|one| one.config.id == id);
    match servers.any(|server| is_another_run(server, may_stop)) {
        true => Err(Error::RunSince(id.to_string())),
        false => Ok(()),
    }
}

fn past<T: Send + 'static>(gate: Option<watch::Receiver<bool>>, value: T) -> Fut<T> {
    Box::pin(async move {
        if let Some(mut gate) = gate {
            let _ = gate.wait_for(|held| !*held).await;
        }
        value
    })
}

fn config(id: &str, name: &str, kind: ServerKind, color: u8) -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: id.to_string(),
        name: name.to_string(),
        kind,
        loader: None,
        game: "26.4.1".to_string(),
        build: "90".to_string(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 8192,
        jvm_args: String::new(),
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        color,
        settings_ready: true,
    }
}

impl Default for DemoBackend {
    fn default() -> DemoBackend {
        DemoBackend::new()
    }
}

impl DemoBackend {
    /// There is a newer version of the app, or none.
    pub fn set_update(&self, version: Option<&str>) {
        // As large as the real one, for the screen.
        self.lock().update = version
            .and_then(|version| version.parse().ok())
            .map(|version| {
                let mut release = Release::made_up(version, b"new");
                release.size = 55 * 1024 * 1024;
                release
            });
    }

    pub fn fail_next_look(&self, error: Error) {
        self.lock().look_error = Some(error);
    }

    pub fn fail_next_fetch(&self, error: Error) {
        self.lock().fetch_error = Some(error);
    }

    /// Fetching the new version goes on until it is let go, and has got so far.
    pub fn hold_fetch(&self, done: u64) {
        self.lock().held_fetch = Some((watch::Sender::new(done), watch::Sender::new(true)));
    }

    pub fn fetched(&self, done: u64) {
        if let Some((far, _)) = &self.lock().held_fetch {
            far.send_replace(done);
        }
    }

    pub fn release_fetch(&self) {
        if let Some((_, gate)) = self.lock().held_fetch.take() {
            gate.send_replace(false);
        }
    }

    /// The mockup with a newer version of the app.
    pub fn update_mockup() -> DemoBackend {
        let backend = DemoBackend::mockup();
        backend.set_update(Some("0.2.0"));
        backend
    }

    /// The mockup with a newer version and every download done, one of them not
    /// looked at: each of the two buttons at the foot of the rail has its dot.
    pub fn arrived_mockup() -> DemoBackend {
        let backend = DemoBackend::update_mockup();
        let mut jobs = backend.jobs_now();
        jobs.retain(|job| matches!(job.state, JobState::Done));
        backend.set_jobs(jobs);
        backend
    }

    /// Java and the cache are kept here.
    pub fn set_kept(&self, kept: [KeptIn; 2]) {
        self.lock().kept = kept;
    }

    pub fn fail_next_move(&self, error: Error) {
        self.lock().move_error = Some(error);
    }

    pub fn hold_move(&self) {
        self.lock().held_move = Some(watch::Sender::new(true));
    }

    pub fn release_move(&self) {
        if let Some(gate) = self.lock().held_move.take() {
            gate.send_replace(false);
        }
    }

    /// No server runs, and the user has Java and the cache kept elsewhere.
    pub fn places_mockup() -> DemoBackend {
        let backend = DemoBackend::stopped_mockup();
        for id in backend.server_ids() {
            backend.set_state(&id, RunState::Stopped);
        }
        backend.set_jobs(Vec::new());
        backend.set_kept([r"D:\게임\자바", r"D:\게임"].map(|dir| KeptIn {
            chosen: Some(dir.into()),
            wrong: None,
        }));
        backend
    }

    /// The same without their drive.
    pub fn away_mockup() -> DemoBackend {
        let backend = DemoBackend::places_mockup();
        for (kept, kind) in backend
            .lock()
            .kept
            .iter_mut()
            .zip([Kind::Java, Kind::Cache])
        {
            kept.wrong = Some(explain(&Error::PlaceAway(kind)));
        }
        backend
    }

    /// The same, where moving them takes long.
    pub fn moving_mockup() -> DemoBackend {
        let backend = DemoBackend::places_mockup();
        backend.hold_move();
        backend
    }

    fn server_ids(&self) -> Vec<String> {
        let inner = self.lock();
        let ids = inner.servers.iter().map(|server| server.config.id.clone());
        ids.collect()
    }

    /// With no server, no job and the settings of a first start.
    pub fn new() -> DemoBackend {
        DemoBackend {
            inner: Arc::default(),
            settings: Arc::new(Mutex::new(AppSettings {
                servers_dir: PathBuf::from(r"C:\Users\me\MinecraftServers"),
                java_vendor: Default::default(),
                close: CloseBehavior::Background,
                nav_folded: false,
                tray_notice_shown: false,
                look_pace: Default::default(),
                restart_after_crash: false,
                backups_limit_gb: None,
                asked_outside: false,
                looks_itself: false,
                look_at_address: true,
                keep_awake: true,
            })),
            jobs: watch::Sender::new(Vec::new()),
            catalog: watch::Sender::new(0),
            trees: files::Shared::default(),
            running_schedules: watch::Sender::new(Vec::new()),
            told: broadcast::Sender::new(16),
            address_news: broadcast::Sender::new(16),
            backup_jobs: watch::Sender::new(Vec::new()),
            failed_backups: Mutex::default(),
            refuses_starts: AtomicBool::new(false),
            ends_waits: AtomicBool::new(false),
            starting: Mutex::default(),
            backups_changed: watch::Sender::new(0),
            backup_work: watch::Sender::new(0),
            friends: Default::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn settings_lock(&self) -> MutexGuard<'_, AppSettings> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn call(&self, call: Call) {
        self.lock().calls.push(call);
    }

    /// Adds a stopped Paper server.
    pub fn with_server(self, id: &str, name: &str) -> DemoBackend {
        let color = (self.lock().servers.len() % 5) as u8;
        self.add(config(id, name, ServerKind::Paper, color));
        self
    }

    /// Adds a stopped server of a given kind and game version.
    pub fn with_server_kind(
        self,
        id: &str,
        name: &str,
        kind: ServerKind,
        game: &str,
    ) -> DemoBackend {
        let color = (self.lock().servers.len() % 5) as u8;
        let mut cfg = config(id, name, kind, color);
        cfg.game = game.to_string();
        self.add(cfg);
        self
    }

    /// Server ids passed to [`Backend::overview`], in call order.
    pub fn overview_calls(&self) -> Vec<String> {
        self.lock().overview_calls.clone()
    }

    /// Server ids passed to [`Backend::console`], in call order.
    pub fn console_calls(&self) -> Vec<String> {
        self.lock().console_calls.clone()
    }

    /// How many follow the console of this server.
    pub fn console_listeners(&self, id: &str) -> usize {
        let listeners = self.with_server_mut(id, |server| server.lines.receiver_count());
        listeners.unwrap_or_default()
    }

    /// Which server the user was last said to see.
    pub fn seen(&self) -> Option<String> {
        self.lock().seen.clone()
    }

    /// Which server's room the user was last said to see.
    pub fn seen_room(&self) -> Option<String> {
        self.lock().seen_room.clone()
    }

    fn add(&self, config: ServerConfig) {
        let dir = self.settings_now().servers_dir.join(&config.name);
        self.lock().servers.push(DemoServer {
            config,
            dir,
            broken: None,
            state: watch::Sender::new(RunSnapshot::STOPPED),
            run: None,
            runs: 0,
            overview: watch::Sender::new(Overview::default()),
            console: Vec::new(),
            lines: broadcast::Sender::new(256),
        });
    }

    pub fn calls(&self) -> Vec<Call> {
        self.lock().calls.clone()
    }

    fn with_server_mut<R>(&self, id: &str, f: impl FnOnce(&mut DemoServer) -> R) -> Option<R> {
        let mut inner = self.lock();
        inner.servers.iter_mut().find(|s| s.config.id == id).map(f)
    }

    pub fn set_state(&self, id: &str, state: RunState) {
        set_state_in(&self.inner, id, state);
    }

    /// The server has another process, of which no state has told yet.
    pub fn begin_run(&self, id: &str) {
        self.with_server_mut(id, |server| {
            server.runs += 1;
            server.run = Some(server.runs);
        });
    }

    /// Whether someone keeps what `overview` gave for this server.
    pub fn is_watched(&self, id: &str) -> bool {
        let watched = self.with_server_mut(id, |server| server.overview.receiver_count() > 0);
        watched.unwrap_or_default()
    }

    /// Tells the watchers, as what is of the run the server has now.
    pub fn set_overview(&self, id: &str, mut overview: Overview) {
        self.with_server_mut(id, |server| {
            overview.run = server.run;
            server.overview.send_replace(overview)
        });
    }

    pub fn push_line(&self, id: &str, level: Level, text: &str) {
        self.push_line_at(id, level, text, SystemTime::now());
    }

    fn push_line_at(&self, id: &str, level: Level, text: &str, time: SystemTime) {
        self.with_server_mut(id, |server| {
            let line = ConsoleLine {
                seq: server.console.last().map_or(1, |line| line.seq + 1),
                time,
                level,
                text: text.to_string(),
            };
            server.console.push(line.clone());
            let _ = server.lines.send(line);
        });
    }

    /// The backend keeps no line older than the one numbered `seq` any more.
    pub fn forget_lines_before(&self, id: &str, seq: u64) {
        self.with_server_mut(id, |server| server.console.retain(|line| line.seq >= seq));
    }

    pub fn jobs_now(&self) -> Vec<JobView> {
        self.jobs.borrow().clone()
    }

    pub fn set_jobs(&self, jobs: Vec<JobView>) {
        self.jobs.send_replace(jobs);
    }

    pub fn settings_now(&self) -> AppSettings {
        self.settings_lock().clone()
    }

    pub fn set_settings(&self, settings: AppSettings) {
        *self.settings_lock() = settings;
    }

    pub fn set_orphans(&self, orphans: Vec<Orphan>) {
        self.lock().orphans = orphans;
    }

    /// An earlier run of the app left this server running.
    pub fn leave_running(&self, id: &str, since: SystemTime) {
        self.lock().orphans.push(Orphan {
            server_id: id.to_string(),
            pid: 4,
            started: since,
        });
        self.set_state(id, RunState::Left { since });
    }

    pub fn fail_next_start(&self, error: StartError) {
        self.lock().start_errors.push_back(error);
    }

    /// Lists a server as one that cannot be read.
    pub fn break_server(&self, id: &str, why: BrokenWhy) {
        self.with_server_mut(id, |server| server.broken = Some(why));
    }

    /// What is listed of one is from before: its drive does not answer now.
    pub fn set_list_late(&self, late: bool) {
        self.lock().list_late = late;
    }

    /// The server is not in the list any more, and nobody was told.
    pub fn forget_quietly(&self, id: &str) {
        self.lock().servers.retain(|server| server.config.id != id);
    }

    /// One that could not be read can be again.
    pub fn mend_server(&self, id: &str) {
        self.with_server_mut(id, |server| server.broken = None);
    }

    /// Makes `servers` wait for [`DemoBackend::release_list`].
    pub fn hold_list(&self) {
        self.lock().held = Some(watch::Sender::new(true));
    }

    pub fn release_list(&self) {
        if let Some(held) = &self.lock().held {
            held.send_replace(false);
        }
    }

    /// Lists asked for from now on are not held back. Those that are stay so
    /// until the gate that [`DemoBackend::gate_of_lists`] gave says `false`.
    pub fn stop_holding_lists(&self) {
        self.lock().held = None;
    }

    /// Holds the lists asked for since the last [`DemoBackend::hold_list`].
    pub fn gate_of_lists(&self) -> Option<watch::Sender<bool>> {
        self.lock().held.clone()
    }

    /// Lists another stopped Paper server from now on.
    pub fn add_server(&self, id: &str, name: &str) {
        let color = (self.lock().servers.len() % 5) as u8;
        self.add(config(id, name, ServerKind::Paper, color));
    }

    /// Makes saving the settings wait for [`DemoBackend::release_saves`].
    pub fn hold_saves(&self) {
        self.lock().held_saves = Some(watch::Sender::new(true));
    }

    pub fn release_saves(&self) {
        if let Some(held) = &self.lock().held_saves {
            held.send_replace(false);
        }
    }

    /// Some settings files of the server are behind links.
    pub fn link_config(&self, id: &str) {
        self.lock().linked_configs.insert(id.to_string());
    }

    /// The `server.properties` of the server is a link.
    pub fn link_properties(&self, id: &str) {
        self.link_config(id);
        self.lock().linked_properties.insert(id.to_string());
    }

    /// Makes saves of settings files answer only after
    /// [`DemoBackend::release_config_saves`].
    pub fn hold_config_saves(&self) {
        self.lock().held_config = Some(watch::Sender::new(true));
    }

    pub fn release_config_saves(&self) {
        if let Some(held) = self.lock().held_config.take() {
            held.send_replace(false);
        }
    }

    /// Reads of settings files asked from now on answer only after their
    /// [`DemoBackend::release_config_reads`].
    pub fn hold_config_reads(&self) {
        self.lock().held_reads.push_back(watch::Sender::new(true));
    }

    /// Reads asked from now on answer at once again, while those that are held
    /// stay held.
    pub fn pass_config_reads(&self) {
        self.lock().held_reads.push_back(watch::Sender::new(false));
    }

    /// Lets the reads of the oldest [`DemoBackend::hold_config_reads`] answer.
    pub fn release_config_reads(&self) {
        if let Some(held) = self.lock().held_reads.pop_front() {
            held.send_replace(false);
        }
    }

    /// Holds back the looks for worlds asked from now on, which answer what was
    /// there when asked.
    pub fn hold_worlds(&self) {
        self.lock().held_worlds.push_back(watch::Sender::new(true));
    }

    /// Looks asked from now on answer at once again, while those that are held
    /// stay held.
    pub fn pass_worlds(&self) {
        self.lock().held_worlds.push_back(watch::Sender::new(false));
    }

    /// Lets the looks of the oldest [`DemoBackend::hold_worlds`] answer.
    pub fn release_worlds(&self) {
        if let Some(held) = self.lock().held_worlds.pop_front() {
            held.send_replace(false);
        }
    }

    pub fn hold_probes(&self) {
        self.lock().adding.held_probe = Some(watch::Sender::new(true));
    }

    pub fn release_probes(&self) {
        if let Some(held) = self.lock().adding.held_probe.take() {
            held.send_replace(false);
        }
    }

    pub fn hold_trash(&self) {
        self.lock().held_trash = Some(watch::Sender::new(true));
    }

    pub fn release_trash(&self) {
        if let Some(held) = self.lock().held_trash.take() {
            held.send_replace(false);
        }
    }

    /// Makes checks of the folder `dir` asked from now on wait for their
    /// [`DemoBackend::release_check`].
    pub fn hold_check(&self, dir: impl Into<PathBuf>) {
        let held = watch::Sender::new(true);
        let mut inner = self.lock();
        inner
            .held_checks
            .entry(dir.into())
            .or_default()
            .push_back(held);
    }

    /// Lets the checks of the oldest [`DemoBackend::hold_check`] of `dir`
    /// answer.
    pub fn release_check(&self, dir: impl Into<PathBuf>) {
        let dir = dir.into();
        let mut inner = self.lock();
        let Some(waiting) = inner.held_checks.get_mut(&dir) else {
            return;
        };
        if let Some(held) = waiting.pop_front() {
            held.send_replace(false);
        }
        if waiting.is_empty() {
            inner.held_checks.remove(&dir);
        }
    }

    pub fn checked_folders(&self) -> Vec<PathBuf> {
        self.lock().checked_folders.clone()
    }

    pub fn fail_next_kill(&self, error: Error) {
        self.lock().kill_error = Some(error);
    }

    pub fn fail_next_send(&self, error: Error) {
        self.lock().send_error = Some(error);
    }

    pub fn fail_next_open(&self, error: OpenError) {
        self.lock().open_error = Some(error);
    }

    pub fn set_address(&self, address: std::result::Result<String, NoAddress>) {
        self.lock().address = Some(address);
    }

    /// Commands sent from now on wait for [`DemoBackend::answer_send`].
    pub fn hold_sends(&self) {
        self.lock().held_sends.get_or_insert_default();
    }

    /// Answers the oldest command that waits of the server `id`.
    pub fn answer_send(&self, id: &str, answer: Result<()>) {
        let mut inner = self.lock();
        let waiting = inner.held_sends.as_mut();
        let waiting = waiting.and_then(|waiting| {
            let at = waiting.iter().position(|(of, _)| of == id)?;
            Some(waiting.remove(at).1)
        });
        if let Some(waiting) = waiting {
            let _ = waiting.send(answer);
        }
    }

    pub fn addresses_asked(&self) -> u64 {
        self.lock().addresses_asked
    }

    /// Makes `address`, asked from now on, wait for [`DemoBackend::release_address`].
    pub fn hold_address(&self) {
        self.lock().held_address = Some(watch::Sender::new(true));
    }

    pub fn release_address(&self) {
        if let Some(held) = self.lock().held_address.take() {
            held.send_replace(false);
        }
    }

    /// Makes `overview`, asked from now on, wait for [`DemoBackend::release_overview`].
    pub fn hold_overview(&self) {
        self.lock().held_overview = Some(watch::Sender::new(true));
    }

    pub fn release_overview(&self) {
        if let Some(held) = self.lock().held_overview.take() {
            held.send_replace(false);
        }
    }

    /// Makes every start from now on go on forever, as one that downloads.
    pub fn hold_starts(&self) {
        self.lock().hold_starts = true;
    }

    fn entries(&self) -> Vec<ServerEntry> {
        self.lock()
            .servers
            .iter()
            .map(|server| {
                let dir = server.dir.clone();
                match server.broken {
                    Some(why) => ServerEntry::Broken {
                        id: server.config.id.clone(),
                        dir,
                        why,
                    },
                    None => ServerEntry::Ok {
                        server: Server {
                            dir,
                            config: server.config.clone(),
                        },
                        icon: None,
                    },
                }
            })
            .collect()
    }

    /// Ends when the server has ended.
    fn ended(&self, id: &str) -> Fut<Result<()>> {
        let state = self.with_server_mut(id, |server| server.state.subscribe());
        let id = id.to_string();
        Box::pin(async move {
            let Some(mut state) = state else {
                return Err(Error::UnknownServer(id));
            };
            let _ = state.wait_for(|snapshot| !snapshot.state.is_ours()).await;
            Ok(())
        })
    }

    fn auto_stop(&self, id: &str) {
        let (auto, overdue) = {
            let inner = self.lock();
            (inner.auto, inner.overdue)
        };
        if !auto {
            return;
        }
        self.set_state(
            id,
            if overdue {
                RunState::Stopping {
                    since: SystemTime::now(),
                    overdue: true,
                }
            } else {
                RunState::Stopped
            },
        );
    }

    /// Starts once nothing is done with the backups of the server.
    fn start_with(&self, id: &str) -> Fut<Result<(), StartError>> {
        let mut jobs = self.backup_jobs.subscribe();
        if !is_backed_up(&jobs.borrow(), id) {
            return ready(start_in(&self.inner, id));
        }
        let (inner, id) = (self.inner.clone(), id.to_string());
        Box::pin(async move {
            let _ = jobs.wait_for(|jobs| !is_backed_up(jobs, &id)).await;
            start_in(&inner, &id)
        })
    }

    // Adding a server

    /// The versions of a kind from now on, read at `fetched_at`.
    pub fn set_versions(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        items: Vec<GameVersion>,
        fetched_at: SystemTime,
    ) {
        let list = Cached { items, fetched_at };
        self.lock().adding.versions.insert((kind, loader), list);
    }

    /// The builds of a version from now on. `None`: never read.
    pub fn set_builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
        builds: Option<Vec<Build>>,
    ) {
        let key = (kind, loader, game.to_string());
        self.lock().adding.builds.insert(key, builds);
    }

    /// Says that the lists changed.
    pub fn catalog_changes(&self) {
        self.catalog.send_modify(|changes| *changes += 1);
    }

    /// No list of builds is ever answered.
    pub fn hang_network(&self) {
        self.lock().adding.hangs = true;
    }

    /// What looking into `dir` finds.
    pub fn set_folder(&self, dir: &str, answer: std::result::Result<Folder, fn(PathBuf) -> Error>) {
        let mut inner = self.lock();
        inner.adding.folders_set += 1;
        let seen = Seen::stand_in(inner.adding.folders_set);
        inner.adding.folders.insert(dir.into(), (seen, answer));
    }

    /// What looking into `dir` gives to tell it by, as it was last set.
    pub fn seen_of(&self, dir: &str) -> Seen {
        let inner = self.lock();
        let set = inner.adding.folders.get(&PathBuf::from(dir));
        set.map(|(seen, _)| seen.clone()).unwrap_or_default()
    }

    /// Listing a folder again takes until the gate says `false`.
    pub fn hold_relist(&self) -> watch::Sender<bool> {
        let gate = watch::Sender::new(true);
        self.lock().adding.held_relist = Some(gate.clone());
        gate
    }

    /// Asking a Java its version takes until the gate says `false`.
    pub fn hold_probe(&self) -> watch::Sender<bool> {
        let gate = watch::Sender::new(true);
        self.lock().adding.held_probe = Some(gate.clone());
        gate
    }

    /// Folders for new servers that are looked at from now on are not told of
    /// until the gate says `false`, and are what they were when asked.
    pub fn hold_parents(&self) -> watch::Sender<bool> {
        let gate = watch::Sender::new(true);
        self.lock().adding.held_parents = Some(gate.clone());
        gate
    }

    /// Those looked at from now on are told at once again.
    pub fn stop_holding_parents(&self) {
        self.lock().adding.held_parents = None;
    }

    /// Reading builds fails from now on, or works again with `false`.
    pub fn fail_builds(&self, fail: bool) {
        self.lock().adding.builds_fail = fail;
    }

    /// Reading builds from now on takes until the gate says `false`, and ends
    /// as it would have when it was asked.
    pub fn hold_builds(&self) -> watch::Sender<bool> {
        let gate = watch::Sender::new(true);
        self.lock().adding.held_builds = Some(gate.clone());
        gate
    }

    /// Builds asked for from now on are answered at once again.
    pub fn stop_holding_builds(&self) {
        self.lock().adding.held_builds = None;
    }

    /// How many times the lines of an installer were read.
    pub fn output_reads(&self) -> usize {
        self.lock().adding.output_reads
    }

    /// Looking into `dir` takes until the gate says `false`.
    pub fn hold_folder(&self, dir: &str) -> watch::Sender<bool> {
        let gate = watch::Sender::new(true);
        self.lock().adding.held.insert(dir.into(), gate.clone());
        gate
    }

    pub fn set_memory_total(&self, mb: u32) {
        self.lock().adding.memory = Some(mb);
    }

    pub fn set_parent(&self, dir: &str, is: ParentFolder) {
        self.lock().adding.parents.insert(dir.into(), is);
    }

    /// The version of whatever Java is asked for; `None` for a file that is none.
    pub fn set_java_major(&self, major: Option<u32>) {
        self.lock().adding.java = Some(major);
    }

    /// The installs that were asked for.
    pub fn installs(&self) -> Vec<InstallRequest> {
        self.lock().adding.installs.clone()
    }

    pub fn imports(&self) -> Vec<ImportRequest> {
        self.lock().adding.imports.clone()
    }

    pub fn update_job(&self, id: u64, change: impl FnOnce(&mut JobView)) {
        self.jobs.send_modify(|jobs| {
            if let Some(job) = jobs.iter_mut().find(|job| job.id == id) {
                change(job);
            }
        });
    }

    /// Ends a job well: its server is listed from now on.
    pub fn finish_job(&self, id: u64, warnings: Vec<InstallWarning>) {
        let Some(title) = self.jobs_now().into_iter().find(|job| job.id == id) else {
            return;
        };
        let server = format!("made-{id}");
        let color = (self.lock().servers.len() % 5) as u8;
        self.add(config(&server, &title.title, ServerKind::Paper, color));
        self.update_job(id, |job| {
            job.state = JobState::Done;
            job.server_id = Some(server);
            job.warnings = warnings;
        });
    }

    pub fn fail_job(&self, id: u64, error: Error) {
        self.update_job(id, |job| job.state = JobState::Failed(Arc::new(error)));
    }

    /// The next install ends and is gone before the screens have seen its job.
    pub fn end_next_job_unseen(&self) {
        self.lock().adding.unseen = true;
    }

    /// The number of the job that was begun last.
    pub fn last_job(&self) -> u64 {
        self.lock().next_job + 100
    }

    /// The lines the installer of a job printed.
    pub fn set_output(&self, id: u64, lines: Vec<String>) {
        self.lock().adding.output.insert(id, lines);
        self.update_job(id, |_| {});
    }

    fn add_job(&self, title: &str) -> u64 {
        let id = {
            let mut inner = self.lock();
            inner.next_job += 1;
            inner.next_job + 100
        };
        self.jobs.send_modify(|jobs| {
            jobs.push(JobView {
                id,
                title: title.to_string(),
                step: Step::Java,
                done: 0,
                total: None,
                state: JobState::Active,
                server_id: None,
                warnings: Vec::new(),
            });
        });
        id
    }

    /// The data of the mockup, with servers that do as they are told.
    pub fn mockup() -> DemoBackend {
        let demo = DemoBackend::new();
        let mut oak = config("oak", "참나무 마을", ServerKind::Paper, 0);
        oak.launch = LaunchSpec::Jar {
            file: "paper-26.4.1-90.jar".to_string(),
        };
        demo.add(oak);
        demo.mockup_files("oak");
        demo.add(config("lab", "모드 실험실", ServerKind::NeoForge, 1));
        demo.add(config("build", "건축 서버", ServerKind::Vanilla, 2));
        demo.lock().auto = true;
        let started = SystemTime::now() - Duration::from_secs(3 * 3600 + 12 * 60);
        demo.set_state("oak", RunState::Running { since: started });
        demo.set_overview("oak", mockup_overview());
        let now = SystemTime::now();
        for (seconds_ago, level, text) in MOCKUP_LINES {
            let at = now - Duration::from_secs(seconds_ago);
            demo.push_line_at("oak", level, text, at);
        }
        const MB: u64 = 1024 * 1024;
        demo.set_jobs(vec![
            JobView {
                id: 1,
                title: "겨울 서버".to_string(),
                step: Step::Download,
                done: 33 * MB,
                total: Some(53 * MB),
                state: JobState::Active,
                server_id: None,
                warnings: Vec::new(),
            },
            JobView {
                id: 2,
                title: "Java 25".to_string(),
                step: Step::Finish,
                done: 0,
                total: None,
                state: JobState::Done,
                server_id: None,
                warnings: Vec::new(),
            },
        ]);
        demo.set_plans("oak", mockup_plans());
        demo.set_backups("oak", mockup_backups());
        demo
    }

    // Schedules

    pub fn set_plans(&self, id: &str, plans: Plans) {
        self.lock().schedules.plans.insert(id.to_string(), plans);
    }

    pub fn plans_now(&self, id: &str) -> Plans {
        self.lock()
            .schedules
            .plans
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_schedule_next(&self, id: &str, next: HashMap<String, SystemTime>) {
        self.lock().schedules.next.insert(id.to_string(), next);
    }

    pub fn set_running_schedules(&self, running: Vec<Running>) {
        self.running_schedules.send_replace(running);
    }

    pub fn running_schedules_now(&self) -> Vec<Running> {
        self.running_schedules.borrow().clone()
    }

    /// Reading the plans takes, from now on, until the gate says `false`.
    pub fn hold_plans(&self) -> watch::Sender<bool> {
        let gate = watch::Sender::new(true);
        self.lock().schedules.held_plans = Some(gate.clone());
        gate
    }

    /// How often the plans of any server were read.
    pub fn plans_read(&self) -> usize {
        self.lock().schedules.plans_read
    }

    pub fn fail_next_plans(&self, error: Error) {
        self.lock().schedules.plans_error = Some(error);
    }

    pub fn fail_next_schedule_change(&self, error: Error) {
        self.lock().schedules.change_error = Some(error);
    }

    pub fn fail_next_run_schedule(&self, error: Error) {
        self.lock().schedules.run_error = Some(error);
    }

    /// Schedule saves asked from now on wait for [`DemoBackend::release_next_schedule_save`].
    pub fn hold_schedule_saves(&self) {
        self.lock().schedules.hold_changes = true;
    }

    /// Lets the oldest held schedule save finish.
    pub fn release_next_schedule_save(&self) {
        if let Some(tx) = self.lock().schedules.waiting_changes.pop_front() {
            let _ = tx.send(());
        }
    }

    /// Lets all held and future schedule saves finish immediately.
    pub fn stop_holding_schedule_saves(&self) {
        let waiting: Vec<_> = {
            let mut inner = self.lock();
            inner.schedules.hold_changes = false;
            inner.schedules.waiting_changes.drain(..).collect()
        };
        for tx in waiting {
            let _ = tx.send(());
        }
    }

    /// A run failed, or a server crashes again and again.
    pub fn tell(&self, told: Told) {
        let _ = self.told.send(told);
    }

    /// Whether a schedule is due soon.
    pub fn set_schedule_due(&self, due: bool) {
        self.lock().schedules.due = due;
    }

    /// What only the schedules themselves know yet, as after a change of the clock.
    pub fn set_schedule_due_now(&self, due: bool) {
        self.lock().schedules.due_now = due;
    }

    /// The schedules answer that only once what this gives is used or gone.
    pub fn hold_schedule_due_now(&self) -> oneshot::Sender<()> {
        let (tx, rx) = oneshot::channel();
        self.lock().schedules.held_due_now = Some(rx);
        tx
    }

    pub fn set_reviving(&self, reviving: bool) {
        self.lock().schedules.reviving = reviving;
    }

    /// Whether the app has to stay for the schedules.
    pub fn set_schedules_keep_app(&self, keep: bool) {
        self.lock().schedules.keep_app = keep;
    }

    // Backups

    pub fn set_backup_jobs(&self, jobs: Vec<BackupJob>) {
        let failed = jobs
            .iter()
            .filter(|job| matches!(job.state, JobState::Failed(_)));
        for job in failed {
            let mut known = self.failed_backups();
            if known.seen.insert(job.id) {
                known.fresh.push(job.clone());
            }
        }
        self.backup_jobs.send_replace(jobs);
    }

    /// How much the backend has in hand of the backups, also what it was asked
    /// for and has not begun, which is on no list.
    pub fn set_backup_work(&self, work: usize) {
        self.backup_work.send_replace(work);
    }

    /// A start of this server has been let in, and it does not say so yet.
    pub fn set_starting(&self, id: &str) {
        self.starting.lock().unwrap().insert(id.to_string());
    }

    /// Whether the app has said that no start is let in any more.
    pub fn refuses_starts(&self) -> bool {
        self.refuses_starts.load(Ordering::SeqCst)
    }

    /// Whether the app has said that no change waits for a tidying any more.
    pub fn ends_waits(&self) -> bool {
        self.ends_waits.load(Ordering::SeqCst)
    }

    fn failed_backups(&self) -> MutexGuard<'_, FailedBackups> {
        let failed = self.failed_backups.lock();
        failed.unwrap_or_else(PoisonError::into_inner)
    }

    pub fn backup_jobs_now(&self) -> Vec<BackupJob> {
        self.backup_jobs.borrow().clone()
    }

    pub fn set_backups(&self, id: &str, overview: backup::Overview) {
        self.lock()
            .backups
            .overviews
            .insert(id.to_string(), overview);
        self.backups_changed.send_modify(|count| *count += 1);
    }

    /// From now on the end of a run is not seen to until it is let go: the
    /// server may still be backed up.
    pub fn hold_settling(&self) {
        self.lock().backups.held_settling = Some(watch::Sender::new(true));
    }

    pub fn release_settling(&self) {
        if let Some(gate) = self.lock().backups.held_settling.take() {
            gate.send_replace(false);
        }
    }

    pub fn fail_next_backup(&self, error: Error) {
        self.lock().backups.error = Some(error);
    }

    /// What the app finds of the folders in which a backup was being put back.
    pub fn set_recovered(&self, recovered: Vec<(String, Result<Vec<String>>)>) {
        let mut inner = self.lock();
        let failed = recovered.iter().filter(|(_, how)| how.is_err());
        let failed: Vec<String> = failed.map(|(id, _)| id.clone()).collect();
        inner.copying.unfinished.extend(failed);
        inner.backups.recovered = recovered;
    }

    /// What the app finds of the servers that were getting another core.
    pub fn set_core_recovered(&self, recovered: Vec<(String, Result<Vec<String>>)>) {
        self.lock().backups.core_recovered = recovered;
    }

    /// What was left of the contents of servers when they were started.
    pub fn set_content_left(&self, left: Vec<(String, Vec<Left>)>) {
        self.lock().backups.content_left = left;
    }

    /// What is said of a change of a core from now on.
    pub fn set_core_answers(&self, answers: impl Fn(&CoreWish) -> CanChange + Send + 'static) {
        self.lock().backups.answers = Some(Box::new(answers));
    }

    /// From now on what is said of a change of a core is not answered until it
    /// is let go, one answer at a time.
    pub fn hold_core_answers(&self) {
        self.lock().backups.held_core_answers = Some(VecDeque::new());
    }

    /// Lets go the oldest answer that is held back, or, with `which` 1, the one
    /// after it, and so on.
    pub fn release_core_answer(&self, which: usize) {
        let mut inner = self.lock();
        let held = inner.backups.held_core_answers.as_mut();
        if let Some(gate) = held.and_then(|held| held.remove(which)) {
            gate.send_replace(false);
        }
    }

    /// Makes what was answered so far not be of the server as it is any more.
    pub fn outdate_core_answers(&self) {
        self.lock().backups.core_changes += 1;
    }

    /// From now on a change of a core and its undo do not end until let go.
    pub fn hold_core_change(&self) {
        self.lock().backups.held_core_change = Some(watch::Sender::new(true));
    }

    pub fn release_core_change(&self) {
        if let Some(gate) = self.lock().backups.held_core_change.take() {
            gate.send_replace(false);
        }
    }

    /// From now on a reading of what a core can be changed back to is not
    /// answered until it is let go.
    pub fn hold_core_undos(&self) {
        self.lock().backups.held_core_undos = Some(VecDeque::new());
    }

    /// Lets go the newest reading that is held back, if one is.
    pub fn release_newest_core_undo(&self) -> bool {
        let mut inner = self.lock();
        let held = inner.backups.held_core_undos.as_mut();
        let Some(gate) = held.and_then(VecDeque::pop_back) else {
            return false;
        };
        gate.send_replace(false);
        true
    }

    /// Another config for a server, of which nobody is told.
    pub fn alter_config(&self, id: &str, alter: impl FnOnce(&mut ServerConfig)) {
        self.with_server_mut(id, |server| alter(&mut server.config));
    }

    /// The kinds that no server can be changed to, as if for its world.
    pub fn set_refused_kinds(&self, refused: Vec<(ServerKind, Why)>) {
        self.lock().backups.refused_kinds = refused;
    }

    /// What a server can be changed back to.
    pub fn set_core_undo(&self, id: &str, undo: Option<CoreUndo>) {
        let mut inner = self.lock();
        match undo {
            Some(undo) => inner.backups.undos.insert(id.to_string(), undo),
            None => inner.backups.undos.remove(id),
        };
        drop(inner);
        self.backups_changed.send_modify(|count| *count += 1);
    }

    /// The cores that are said to be kept.
    pub fn set_kept_cores(&self, count: usize, bytes: u64) {
        self.lock().backups.kept_cores = (count, bytes);
    }

    /// The servers that may not be saving their world.
    pub fn set_not_saving(&self, servers: Vec<String>) {
        self.lock().backups.not_saving = servers;
        self.backups_changed.send_modify(|count| *count += 1);
    }

    /// From now on the list of the backups is not given until it is let go.
    pub fn hold_backup_listing(&self) {
        self.lock().backups.held_listing = Some(watch::Sender::new(true));
    }

    /// Those that are held now stay so as long as this is kept and says `true`, and the
    /// next ones are not held.
    pub fn keep_held_backup_listings(&self) -> watch::Sender<bool> {
        self.lock().backups.held_listing.take().unwrap()
    }

    pub fn release_backup_listing(&self) {
        if let Some(gate) = self.lock().backups.held_listing.take() {
            gate.send_replace(false);
        }
    }

    /// From now on how many backups go by a plan, a plan that was written and a
    /// restore are not answered until they are let go.
    pub fn hold_backup_answers(&self) {
        self.lock().backups.held_answers = Some(watch::Sender::new(true));
    }

    pub fn release_backup_answers(&self) {
        if let Some(gate) = self.lock().backups.held_answers.take() {
            gate.send_replace(false);
        }
    }

    /// Whether a server that is on may be stopped by what is asked.
    fn stops(&self, may_stop: MayStop) -> bool {
        self.lock().leaves.push(may_stop);
        may_stop != MayStop::No
    }

    /// What was said of stopping the server by each restore, change of the
    /// world, update of a modpack and undo of one, in turn.
    pub fn leaves_to_stop(&self) -> Vec<MayStop> {
        self.lock().leaves.clone()
    }

    fn held<T: Send + 'static>(&self, answer: Fut<T>) -> Fut<T> {
        let gate = self
            .lock()
            .backups
            .held_answers
            .as_ref()
            .map(watch::Sender::subscribe);
        let held = past(gate, answer);
        Box::pin(async move { held.await.await })
    }

    /// How many automatic backups any new plan is said to delete.
    pub fn set_plan_deletes(&self, count: usize) {
        self.set_plan_doomed(made_doomed(&["oak"], count));
    }

    /// The automatic backups any new plan is said to delete.
    pub fn set_plan_doomed(&self, doomed: Vec<Doomed>) {
        self.lock().backups.plan_deletes = doomed;
    }

    /// Which backups were asked to be put back, as they were chosen.
    pub fn chosen_backups(&self) -> Vec<Chosen> {
        self.lock().backups.chosen.clone()
    }

    /// The game versions whose backups are said to be from a later one.
    pub fn set_newer_games(&self, games: &[&str]) {
        self.lock().backups.newer_games = games.iter().map(|game| game.to_string()).collect();
    }

    /// Whole backups made from now on go without this many links.
    pub fn set_links_left_out(&self, count: usize) {
        self.lock().backups.links_left_out = count;
    }

    /// What a call to the backups answers: the error that was set, or what
    /// `change` makes of the backups of the server.
    fn backed<T: Send + 'static>(
        &self,
        id: &str,
        change: impl FnOnce(&mut backup::Overview, u64) -> T,
    ) -> Fut<Result<T>> {
        let mut inner = self.lock();
        if let Some(error) = inner.backups.error.take() {
            return ready(Err(error));
        }
        inner.backups.made += 1;
        let number = inner.backups.made;
        let overview = inner.backups.overviews.entry(id.to_string()).or_default();
        let done = change(overview, number);
        drop(inner);
        self.backups_changed.send_modify(|count| *count += 1);
        ready(Ok(done))
    }

    /// The mockup with schedules currently running, for `--demo schedule-running`.
    pub fn running_schedule_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.set_running_schedules(vec![
            Running {
                server_id: "oak".to_string(),
                schedule_id: "daily-restart".to_string(),
                step: 1,
                doing: ScheduleStep::Wait { seconds: 300 },
                until: Some(SystemTime::now() + Duration::from_secs(3 * 60 + 12)),
            },
            Running {
                server_id: "oak".to_string(),
                schedule_id: AUTO_BACKUP.to_string(),
                step: 0,
                doing: ScheduleStep::Backup,
                until: None,
            },
        ]);
        demo
    }

    /// The mockup without any server or job.
    pub fn empty_mockup() -> DemoBackend {
        let demo = DemoBackend::new();
        demo.lock().auto = true;
        demo
    }

    /// The mockup with its first server started half a minute ago: its curves
    /// have the few steps there have been since.
    pub fn started_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        let since = SystemTime::now() - Duration::from_secs(30);
        demo.set_state("oak", RunState::Running { since });
        let mut overview = mockup_overview();
        let began = overview.history_now - Duration::from_secs(30);
        Arc::make_mut(&mut overview.history).retain(|of| of.at >= began);
        overview.history_run = 2;
        overview.marks = vec![Mark {
            at: overview.history_now - Duration::from_secs(20),
            kind: MarkKind::Joined("민들레".to_string()),
        }];
        demo.set_overview("oak", overview);
        demo
    }

    /// The server is read once more, as for the `reading`th time, `after` the last.
    pub fn read_again(&self, id: &str, reading: u32, after: Duration) {
        let told = self.with_server_mut(id, |server| server.overview.borrow().clone());
        let Some(mut overview) = told else { return };
        let usage = busy_usage(reading, after);
        overview.history_now += after;
        let now = overview.history_now;
        let history = Arc::make_mut(&mut overview.history);
        history.retain(|of| of.at + KEPT >= now);
        history.push(Reading {
            at: now,
            after_gap: false,
            usage,
        });
        overview.marks.retain(|mark| mark.at + metrics::KEPT >= now);
        overview.usage = Some(usage);
        if let NetState::Measuring { rate, .. } = &mut overview.net {
            *rate = usage.net;
        }
        self.set_overview(id, overview);
    }

    /// The mockup whose first server was read at the pace that is chosen for as long as
    /// readings are kept. Of several the last is chosen, and as far back as the curves
    /// reach by that, a part was read at each.
    pub fn read_mockup(paces: &[Pace]) -> DemoBackend {
        let demo = DemoBackend::mockup();
        let chosen = paces.last().copied().unwrap_or_default();
        demo.settings_lock().look_pace = chosen;
        let long = match paces.len() {
            0 | 1 => KEPT,
            _ => chosen.span(),
        };
        let mut overview = mockup_overview();
        // It has been running for longer than that.
        overview.history_now += long;
        for mark in &mut overview.marks {
            mark.at += long;
        }
        let mut history = Vec::new();
        let began = overview.history_now - long;
        let mut at = began;
        for (ix, pace) in paces.iter().map(|pace| pace.interval()).enumerate() {
            let end = began + long * (ix as u32 + 1) / paces.len() as u32;
            while at + pace <= end {
                at += pace;
                let reading = (at.as_millis() / pace.as_millis()) as u32;
                history.push(Reading {
                    at,
                    after_gap: false,
                    usage: busy_usage(reading, pace),
                });
            }
        }
        overview.history_now = at;
        overview.usage = history.last().map(|last| last.usage);
        if let NetState::Measuring { rate, .. } = &mut overview.net {
            *rate = overview.usage.and_then(|usage| usage.net);
        }
        overview.history = Arc::new(history);
        demo.set_overview("oak", overview);
        demo
    }

    /// The mockup with its first server turned off a quarter of an hour ago.
    pub fn stopped_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.turn_off_first();
        demo
    }

    /// The first server of a mockup was turned off a quarter of an hour ago.
    fn turn_off_first(&self) {
        self.push_line("oak", Level::Info, "월드 저장 중");
        self.push_line("oak", Level::Info, "서버를 껐습니다");
        self.set_state("oak", RunState::Stopped);
        self.set_overview("oak", ended(mockup_overview(), 14));
    }

    /// The mockup with a first server that an earlier run of the app left running.
    pub fn left_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        let since = SystemTime::now() - Duration::from_secs(5 * 3600);
        demo.with_server_mut("oak", |server| server.console.clear());
        demo.leave_running("oak", since);
        demo.set_overview(
            "oak",
            Overview {
                space: mockup_overview().space,
                ..Overview::default()
            },
        );
        demo
    }

    /// The mockup with its first server gone by itself a minute ago, and
    /// its report there.
    pub fn crashed_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.push_line("oak", Level::Warn, "메모리가 거의 가득 찼습니다");
        demo.push_line(
            "oak",
            Level::Error,
            "java.lang.OutOfMemoryError: Java heap space",
        );
        demo.push_line(
            "oak",
            Level::Error,
            "\tat net.minecraft.server.MinecraftServer.run",
        );
        let report = demo
            .settings_now()
            .servers_dir
            .join("참나무 마을")
            .join("crash-reports")
            .join("crash-2026-12-27_20.03.11-server.txt");
        demo.set_state(
            "oak",
            RunState::Crashed {
                code: Some(1),
                report: Some(report),
            },
        );
        let mut overview = ended(mockup_overview(), 6);
        overview.marks.push(Mark {
            at: overview.history_now - steps(6),
            kind: MarkKind::Crashed,
        });
        demo.set_overview("oak", overview);
        demo
    }

    /// The mockup with a first server whose Java cannot measure the network.
    pub fn unsupported_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        let mut overview = mockup_overview();
        overview.net = NetState::Unsupported(NoNet::Java);
        let past = Arc::make_mut(&mut overview.history).iter_mut();
        let past = past.map(|of| &mut of.usage);
        for usage in overview.usage.iter_mut().chain(past) {
            usage.net = None;
        }
        demo.set_overview("oak", overview);
        demo
    }

    /// The mockup with a server that does not end when it is told to.
    pub fn overdue_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.lock().overdue = true;
        demo
    }

    // Layout

    pub fn set_layout(&self, layout: Layout) {
        self.lock().layout.layout = layout;
    }

    pub fn layout_now(&self) -> Layout {
        let inner = self.lock();
        let listed: Vec<String> = inner.servers.iter().map(|s| s.config.id.clone()).collect();
        let mut layout = inner.layout.layout.clone();
        layout.fit(&listed);
        layout
    }

    pub fn fail_next_layout_change(&self, error: Error) {
        self.lock().layout.change_error = Some(error);
    }

    /// The next read of the layout answers only once this is sent to.
    pub fn hold_layout_read(&self) -> oneshot::Sender<()> {
        let (tx, rx) = oneshot::channel();
        self.lock().layout.held_read = Some(rx);
        tx
    }

    pub fn hold_layout_saves(&self) {
        self.lock().layout.hold_changes = true;
    }

    pub fn release_next_layout_save(&self) {
        if let Some(tx) = self.lock().layout.waiting_changes.pop_front() {
            let _ = tx.send(());
        }
    }

    pub fn stop_holding_layout_saves(&self) {
        let waiting: Vec<_> = {
            let mut inner = self.lock();
            inner.layout.hold_changes = false;
            inner.layout.waiting_changes.drain(..).collect()
        };
        for tx in waiting {
            let _ = tx.send(());
        }
    }

    /// Thirty servers with three folders, for `--demo many`.
    pub fn many() -> DemoBackend {
        let demo = DemoBackend::new();
        let specs: [(&str, ServerKind, &str); 30] = [
            ("참나무 마을", ServerKind::Paper, "26.4.1"),
            ("모드 실험실", ServerKind::NeoForge, "1.21.1"),
            ("건축 서버", ServerKind::Paper, "26.4.1"),
            ("겨울 서버", ServerKind::Fabric, "26.4.1"),
            ("생존 1기", ServerKind::Paper, "1.20.1"),
            ("생존 2기", ServerKind::Paper, "1.21.4"),
            ("생존 3기", ServerKind::Paper, "26.4.1"),
            ("생존 4기", ServerKind::Purpur, "1.21.4"),
            ("하드코어 시즌", ServerKind::Vanilla, "1.21.4"),
            ("모험 서버", ServerKind::Forge, "1.20.1"),
            ("스카이블럭", ServerKind::Purpur, "26.4.1"),
            ("미니게임", ServerKind::Paper, "26.4.1"),
            ("바다 마을", ServerKind::Paper, "26.4.1"),
            ("공장 서버", ServerKind::Forge, "1.20.1"),
            ("마법 연구소", ServerKind::NeoForge, "1.21.1"),
            ("우주 정거장", ServerKind::Fabric, "1.21.4"),
            ("기계 도시", ServerKind::Forge, "1.20.1"),
            ("던전 탐험", ServerKind::NeoForge, "1.21.1"),
            ("별빛 광장", ServerKind::Paper, "26.4.1"),
            ("사막 요새", ServerKind::Purpur, "26.4.1"),
            ("눈꽃 마을", ServerKind::Fabric, "26.4.1"),
            ("레드스톤 연구", ServerKind::Vanilla, "26.4.1"),
            ("PVP 연습장", ServerKind::Paper, "26.4.1"),
            ("시험 서버", ServerKind::Vanilla, "26.4.1"),
            ("플러그인 시험", ServerKind::Paper, "26.4.1"),
            ("업데이트 확인", ServerKind::Purpur, "26.4.1"),
            ("백업 시험", ServerKind::Paper, "26.4.1"),
            ("친구들 서버", ServerKind::Paper, "26.4.1"),
            ("주말 농장", ServerKind::Fabric, "1.21.4"),
            ("야생 탐험", ServerKind::Paper, "26.4.1"),
        ];
        for (i, (name, kind, game)) in specs.into_iter().enumerate() {
            let mut server = config(&format!("s{i}"), name, kind, (i % 5) as u8);
            server.game = game.to_string();
            demo.add(server);
        }
        demo.lock().auto = true;
        let now = SystemTime::now();
        demo.set_state(
            "s0",
            RunState::Running {
                since: now - Duration::from_secs(3 * 3600 + 12 * 60),
            },
        );
        demo.set_overview("s0", mockup_overview());
        demo.set_state(
            "s3",
            RunState::Starting {
                since: now - Duration::from_secs(20),
            },
        );
        demo.set_state(
            "s6",
            RunState::Running {
                since: now - Duration::from_secs(41 * 60),
            },
        );
        demo.set_overview("s6", mockup_overview());
        demo.set_state(
            "s11",
            RunState::Crashed {
                code: Some(1),
                report: None,
            },
        );
        demo.set_state(
            "s12",
            RunState::Running {
                since: now - Duration::from_secs(65 * 60),
            },
        );
        demo.set_overview("s12", mockup_overview());

        let ids = |range: std::ops::Range<usize>| -> Vec<String> {
            range.map(|i| format!("s{i}")).collect()
        };
        let mut items = Vec::new();
        items.extend(ids(0..4).into_iter().map(Item::Server));
        items.push(Item::Group(Group {
            id: "group-past".to_string(),
            name: "지난 시즌".to_string(),
            open: false,
            servers: ids(4..9),
        }));
        items.extend(ids(9..13).into_iter().map(Item::Server));
        items.push(Item::Group(Group {
            id: "group-mods".to_string(),
            name: "모드팩".to_string(),
            open: true,
            servers: ids(13..18),
        }));
        items.extend(ids(18..23).into_iter().map(Item::Server));
        items.push(Item::Group(Group {
            id: "group-test".to_string(),
            name: "시험".to_string(),
            open: false,
            servers: ids(23..27),
        }));
        items.extend(ids(27..30).into_iter().map(Item::Server));
        demo.set_layout(Layout { items });
        demo
    }
}

/// How many seconds ago, and what.
const MOCKUP_LINES: [(u64, Level, &str); 7] = [
    (2591, Level::Info, "민들레님이 접속했습니다"),
    (1864, Level::Info, "도토리님이 접속했습니다"),
    (735, Level::Info, "자동 백업 시작"),
    (729, Level::Warn, "Can't keep up! 2104ms 밀림"),
    (714, Level::Info, "자동 백업 완료, 38 MB"),
    (268, Level::Info, "<솔방울> 광산 입구에 횃불 좀 놔줘"),
    (0, Level::Info, "<이끼돌> 지금 가는 중"),
];

/// How long a demo keeps its readings: a little longer than the longest curve reaches.
const KEPT: Duration = metrics::KEPT.saturating_add(Duration::from_secs(10));

/// The time between so many values of the mockup, which has one every five seconds.
pub fn steps(count: u32) -> Duration {
    Duration::from_secs(5) * count
}

/// Some use of a server with people on it, as for the `reading`th time at a pace.
fn busy_usage(reading: u32, pace: Duration) -> Usage {
    let time = (pace * reading).as_secs_f32();
    // Goes up and down from reading to reading, and slower with the time.
    let jitter = |by: u32| (reading.wrapping_mul(by) ^ (reading >> 3)) % 17;
    let wave = |long: f32| (time / long).sin();
    // Now and then much is to be done at once.
    let burst = if time % 170. < 9. { 45. } else { 0. };
    let cpu = 26. + 9. * wave(37.) + 5. * wave(11.) + jitter(5) as f32 * 0.6 + burst;
    // Fills up and is swept.
    let memory = 3300. + time % 48. * 17. + jitter(3) as f32 * 4.;
    Usage {
        cpu,
        memory_mb: memory as u32,
        net: Some(Net {
            up: (420_000. + 190_000. * wave(23.) + jitter(7) as f32 * 9_000.) as u64,
            down: (70_000. + 20_000. * wave(29.) + jitter(11) as f32 * 1_500.) as u64,
        }),
    }
}

/// How a server looks that ended so many values ago: nothing since then, and no one
/// there.
fn ended(mut overview: Overview, count: u32) -> Overview {
    overview.usage = None;
    overview.players = Players::default();
    overview.net = NetState::Waiting;
    overview.history_holds = false;
    let end = overview.history_now - steps(count);
    Arc::make_mut(&mut overview.history).retain(|of| of.at <= end);
    overview
}

/// How many values the mockup has before the five minutes that were drawn for it.
const BEFORE: u32 = 302;

/// The CPU values of the mockup.
fn mockup_cpu() -> [f32; 60] {
    let mut values = std::array::from_fn(|i| {
        let mut value = 15. + (i as f32 / 5.).sin() * 5. + ((i * 7) % 5) as f32 * 2.2;
        if i >= 8 {
            value += 4.;
        }
        if (20..24).contains(&i) {
            value += 20.;
        }
        value
    });
    values[38..43].copy_from_slice(&[58., 84., 92., 80., 46.]);
    values[59] = 23.;
    values
}

fn mockup_overview() -> Overview {
    // Sizes of files and drives count in 1024, amounts of the network in 1000.
    const MIB: u64 = 1024 * 1024;
    const MB: u64 = 1_000_000;
    let cpu = mockup_cpu();
    let usage = |i: usize| Usage {
        cpu: cpu[i],
        memory_mb: ((38. + i as f32 / 5. + ((i * 3) % 7) as f32) * 81.92) as u32,
        net: Some(Net {
            up: 400_000 + (i as u64 % 7) * 40_000,
            down: 60_000 + (i as u64 % 5) * 8_000,
        }),
    };
    let now = steps(BEFORE + 60);
    let last = Usage {
        cpu: 23.,
        memory_mb: 4198,
        net: Some(Net {
            up: 640_000,
            down: 85_000,
        }),
    };
    // What was long before is as the calm part of it, and one more at the left edge of
    // it is as its first.
    let history = (0..=BEFORE + 60).map(|i| Reading {
        at: steps(i),
        after_gap: false,
        usage: match i.checked_sub(BEFORE) {
            None => usage(i as usize % 20),
            Some(60) => last,
            Some(i) => usage((i as usize).saturating_sub(1)),
        },
    });
    let joined = |ago, name: &str| Mark {
        at: now - steps(ago),
        kind: MarkKind::Joined(name.to_string()),
    };
    Overview {
        run: None,
        usage: Some(last),
        space: Space {
            folder: FolderSize {
                world: 1946 * MIB,
                server: 310 * MIB,
                content: 120 * MIB,
                logs: 85 * MIB,
                other: 0,
            },
            drive_free: Some(212 * 1024 * MIB),
            pc_memory_free_mb: 5325,
        },
        history: Arc::new(history.collect()),
        history_run: 1,
        history_now: now,
        history_holds: true,
        marks: vec![
            joined(51, "민들레"),
            joined(39, "도토리"),
            Mark {
                at: now - steps(20),
                kind: MarkKind::Backup { manual: false },
            },
        ],
        players: Players {
            online: 4,
            max: 20,
            names: ["민들레", "도토리", "솔방울", "이끼돌"]
                .map(str::to_string)
                .to_vec(),
        },
        net: NetState::Measuring {
            rate: Some(Net {
                up: 640_000,
                down: 85_000,
            }),
            total: Net {
                up: 1_800 * MB,
                down: 240 * MB,
            },
            complete: true,
        },
    }
}

// Adding a server

/// The versions every kind has, unless others were set.
const GAMES: [(&str, bool); 7] = [
    ("26.4.1", true),
    ("26.4", true),
    ("26.4-rc-2", false),
    ("1.21.11", true),
    ("1.20.1", true),
    ("1.16.5", true),
    ("1.12.2", true),
];

/// The builds of a version unless others were set. Those of 1.12.2 were never
/// read.
fn demo_builds(kind: ServerKind, game: &str) -> Option<Vec<Build>> {
    if game == "1.12.2" || !GAMES.iter().any(|(id, _)| *id == game) {
        return None;
    }
    let (ids, channel): (&[&str], _) = match kind {
        ServerKind::Vanilla => (&[game], Channel::Stable),
        ServerKind::Paper if game == "26.4.1" => (&["90", "89"], Channel::Test),
        ServerKind::Paper => (&["133", "132"], Channel::Stable),
        _ => (&["2.1", "2.0"], Channel::Stable),
    };
    let build = |id: &&str| Build {
        id: id.to_string(),
        channel,
        recommended: false,
    };
    Some(ids.iter().map(build).collect())
}

type Lists = (ServerKind, Option<ArclightLoader>);
type FolderAnswer = std::result::Result<Folder, fn(PathBuf) -> Error>;

/// What becomes of the next job by itself, for trying the app out.
#[derive(Clone, Copy)]
enum Script {
    /// It is halfway through its download.
    Downloads,
    /// The disk is full.
    Fails,
}

#[derive(Default)]
struct Adding {
    versions: HashMap<Lists, Cached<GameVersion>>,
    builds: HashMap<(ServerKind, Option<ArclightLoader>, String), Option<Vec<Build>>>,
    hangs: bool,
    folders: HashMap<PathBuf, (Seen, FolderAnswer)>,
    folders_set: u64,
    held_relist: Option<watch::Sender<bool>>,
    held_probe: Option<watch::Sender<bool>>,
    held_parents: Option<watch::Sender<bool>>,
    builds_fail: bool,
    held_builds: Option<watch::Sender<bool>>,
    output_reads: usize,
    held: HashMap<PathBuf, watch::Sender<bool>>,
    memory: Option<u32>,
    parents: HashMap<PathBuf, ParentFolder>,
    java: Option<Option<u32>>,
    installs: Vec<InstallRequest>,
    imports: Vec<ImportRequest>,
    output: HashMap<u64, Vec<String>>,
    script: Option<Script>,
    /// The next install is gone before the screens see it.
    unseen: bool,
}

/// The folder that `--demo folder` looks into.
pub const DEMO_FOLDER: &str = r"D:\minecraft\friends-server";

impl DemoBackend {
    fn scripted(&self, id: u64) {
        let script = self.lock().adding.script;
        match script {
            None => {}
            Some(Script::Downloads) => {
                const MB: u64 = 1024 * 1024;
                self.set_output(
                    id,
                    vec![
                        "Downloading server jar...".to_string(),
                        "Verifying checksum".to_string(),
                    ],
                );
                self.update_job(id, |job| {
                    job.step = Step::Download;
                    job.done = 33 * MB;
                    job.total = Some(53 * MB);
                });
            }
            Some(Script::Fails) => self.fail_job(
                id,
                Error::DiskFull {
                    need: Some(2 * 1024 * 1024 * 1024),
                },
            ),
        }
    }

    /// The mockup whose new server is halfway through its download.
    pub fn downloading_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.set_jobs(Vec::new());
        demo.lock().adding.script = Some(Script::Downloads);
        demo
    }

    /// The mockup whose new server cannot be made.
    pub fn failing_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.set_jobs(Vec::new());
        demo.lock().adding.script = Some(Script::Fails);
        demo
    }

    /// The mockup with a folder that the app added before, and a server whose
    /// start is refused for the EULA.
    pub fn saved_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.set_jobs(Vec::new());
        let mut saved = config("saved", "친구네 서버", ServerKind::Paper, 3);
        saved.game = "1.20.1".to_string();
        saved.java_major = 17;
        saved.memory_mb = 4096;
        saved.jvm_args = "-XX:+UseG1GC -javaagent:plugins/metrics-agent.jar".to_string();
        saved.java = JavaChoice::Custom {
            path: PathBuf::from(r"D:\minecraft\friends-server\runtime\bin\java.exe"),
        };
        saved.launch = LaunchSpec::Jar {
            file: "paper-1.20.1-196.jar".to_string(),
        };
        demo.set_folder(DEMO_FOLDER, Ok(Folder::Saved(saved)));
        // The first server that is started there has no yes to the EULA.
        demo.fail_next_start(StartError::Problems(vec![Problem::EulaNotAccepted]));
        demo
    }

    /// The mockup with a folder of a server made without the app.
    pub fn folder_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.set_jobs(Vec::new());
        demo.set_folder(
            DEMO_FOLDER,
            Ok(Folder::Server(Found {
                kind: Some(ServerKind::Paper),
                loader: None,
                game: Some("1.16.5".to_string()),
                build: Some("794".to_string()),
                java_major: Some(8),
                launch: vec![LaunchSpec::Jar {
                    file: "paper-1.16.5-794.jar".to_string(),
                }],
                eula_accepted: false,
            })),
        );
        demo
    }
}

impl Backend for DemoBackend {
    fn servers(&self) -> Fut<Vec<ServerEntry>> {
        let held = self.lock().held.as_ref().map(watch::Sender::subscribe);
        let entries = self.entries();
        Box::pin(async move {
            if let Some(mut held) = held {
                let _ = held.wait_for(|held| !*held).await;
            }
            entries
        })
    }

    fn list_is_late(&self) -> bool {
        self.lock().list_late
    }

    fn settings(&self) -> Fut<AppSettings> {
        ready(self.settings_now())
    }

    fn save_settings(&self, settings: AppSettings) -> Fut<Result<()>> {
        self.call(Call::SaveSettings(settings.clone()));
        let error = self.lock().settings_error.take();
        let held = self
            .lock()
            .held_saves
            .as_ref()
            .map(watch::Sender::subscribe);
        let Some(mut held) = held else {
            if let Some(error) = error {
                return ready(Err(error));
            }
            self.set_settings(settings);
            return ready(Ok(()));
        };
        let kept = self.settings.clone();
        Box::pin(async move {
            let _ = held.wait_for(|held| !*held).await;
            if let Some(error) = error {
                return Err(error);
            }
            *kept.lock().unwrap_or_else(PoisonError::into_inner) = settings;
            Ok(())
        })
    }

    fn people(&self, id: &str) -> Fut<Result<People>> {
        self.people_of(id)
    }

    fn edit_people(&self, id: &str, edit: lists::Edit) -> Fut<Result<Changed>> {
        self.change_people(id, edit)
    }

    fn undo_people(&self, id: &str, way: WayBack) -> Fut<Result<Changed>> {
        self.take_back_people(id, way)
    }

    fn kick(&self, id: &str, name: String, _: Option<String>) -> Fut<Result<Changed>> {
        self.send_player_away(id, &name)
    }

    fn ban_with_ip(&self, id: &str, who: Account, reason: Option<String>) -> Fut<Result<Changed>> {
        self.ban_with_address(id, who, reason)
    }

    fn find_player(&self, id: &str, name: String) -> Fut<Result<FoundPlayer>> {
        self.player_named(id, &name)
    }

    fn player_anew(&self, id: &str, who: Account) -> Fut<Result<FoundPlayer>> {
        self.player_of_row(id, who)
    }

    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot> {
        self.with_server_mut(id, |server| server.state.subscribe())
            .unwrap_or_else(|| watch::channel(RunSnapshot::STOPPED).1)
    }

    fn overview(&self, id: &str) -> Fut<watch::Receiver<Overview>> {
        self.lock().overview_calls.push(id.to_string());
        let overview = self
            .with_server_mut(id, |server| server.overview.subscribe())
            .unwrap_or_else(|| watch::channel(Overview::default()).1);
        let gate = self
            .lock()
            .held_overview
            .as_ref()
            .map(watch::Sender::subscribe);
        past(gate, overview)
    }

    fn sees(&self, id: Option<&str>) {
        self.lock().seen = id.map(str::to_string);
    }

    fn sees_room(&self, id: Option<&str>) {
        self.lock().seen_room = id.map(str::to_string);
    }

    fn console(&self, id: &str) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>) {
        self.lock().console_calls.push(id.to_string());
        self.with_server_mut(id, |server| {
            (server.console.clone(), server.lines.subscribe())
        })
        .unwrap_or_else(|| (Vec::new(), broadcast::channel(1).1))
    }

    fn world(&self, _: &str) -> Option<String> {
        None
    }

    fn recount(&self, id: &str) {
        self.call(Call::Recount(id.to_string()));
    }

    fn start(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>> {
        self.call(Call::Start(id.to_string(), ignore_low_memory));
        if self.lock().hold_starts {
            return Box::pin(std::future::pending());
        }
        self.start_with(id)
    }

    fn restart(&self, id: &str, run: Option<u64>) -> Fut<Result<(), StartError>> {
        self.call(Call::Restart(id.to_string()));
        self.lock().rights.restart_runs.push(run);
        // As the core: asked about before the server is stopped.
        if let Some(refused) = self.refused_for_rights() {
            return ready(Err(StartError::Other(refused)));
        }
        self.start_with(id)
    }

    fn stop(&self, id: &str) -> Fut<Result<()>> {
        self.call(Call::Stop(id.to_string()));
        self.auto_stop(id);
        self.ended(id)
    }

    fn kill_stopping(&self, id: &str, since: SystemTime) -> Fut<Result<()>> {
        self.call(Call::KillStopping(id.to_string(), since));
        let (error, auto) = {
            let mut inner = self.lock();
            (inner.kill_error.take(), inner.auto)
        };
        if let Some(error) = error {
            return ready(Err(error));
        }
        if auto {
            self.set_state(id, RunState::Stopped);
        }
        ready(Ok(()))
    }

    fn send(&self, id: &str, run: Option<u64>, command: &str) -> Fut<Result<()>> {
        self.call(Call::Send(id.to_string(), command.to_string()));
        if let Some(error) = self.lock().send_error.take() {
            return ready(Err(error));
        }
        if run.is_none() || run != self.with_server_mut(id, |server| server.run).flatten() {
            return ready(Err(Error::NotRunning(id.to_string())));
        }
        if let Some(waiting) = &mut self.lock().held_sends {
            let (answer, answered) = oneshot::channel();
            waiting.push((id.to_string(), answer));
            return Box::pin(async move { answered.await.unwrap_or(Ok(())) });
        }
        // As the core writes what is typed into the console.
        self.push_line(id, Level::Input, command);
        ready(Ok(()))
    }

    fn end_waits(&self, ends: bool) {
        self.ends_waits.store(ends, Ordering::SeqCst);
    }

    fn take_starts(&self, takes: bool) {
        self.end_waits(!takes);
        self.refuses_starts.store(!takes, Ordering::SeqCst);
        self.let_games_in(takes);
    }

    fn starting(&self) -> HashSet<String> {
        self.starting.lock().unwrap().clone()
    }

    fn end_starts_unless(&self, in_the_way: &mut dyn FnMut() -> bool) -> bool {
        self.let_games_in(false);
        let ends = !in_the_way();
        self.take_starts(!ends);
        ends
    }

    fn stop_all(&self, _: Duration) -> Fut<()> {
        self.call(Call::StopAll);
        ready(())
    }

    fn session_goes_on(&self) {
        self.call(Call::SessionGoesOn);
    }

    fn settled(&self, _: &str) -> Fut<()> {
        let inner = self.lock();
        let gate = inner.backups.held_settling.as_ref();
        past(gate.map(watch::Sender::subscribe), ())
    }

    fn versions(&self, kind: ServerKind, loader: Option<ArclightLoader>) -> Cached<GameVersion> {
        let set = self.lock().adding.versions.get(&(kind, loader)).cloned();
        set.unwrap_or_else(|| Cached {
            items: GAMES
                .into_iter()
                .map(|(id, stable)| GameVersion {
                    id: id.to_string(),
                    stable,
                })
                .collect(),
            fetched_at: SystemTime::now(),
        })
    }

    fn builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Option<Cached<Build>> {
        let key = (kind, loader, game.to_string());
        let set = self.lock().adding.builds.get(&key).cloned();
        let items = set.unwrap_or_else(|| demo_builds(kind, game))?;
        Some(Cached {
            items,
            fetched_at: SystemTime::now(),
        })
    }

    fn catalog_changed(&self) -> watch::Receiver<u64> {
        self.catalog.subscribe()
    }

    fn refresh_builds(
        &self,
        kind: ServerKind,
        _: Option<ArclightLoader>,
        game: &str,
    ) -> Fut<Result<()>> {
        self.call(Call::RefreshBuilds(kind, game.to_string()));
        if self.lock().adding.hangs {
            return Box::pin(std::future::pending());
        }
        let (fails, held) = {
            let inner = self.lock();
            let held = inner.adding.held_builds.as_ref();
            (inner.adding.builds_fail, held.map(watch::Sender::subscribe))
        };
        let answer = if fails { Err(Error::Offline) } else { Ok(()) };
        Box::pin(async move {
            if let Some(mut held) = held {
                let _ = held.wait_for(|held| !*held).await;
            }
            answer
        })
    }

    fn refresh_catalog(&self) {
        self.call(Call::RefreshCatalog);
    }

    fn start_agreeing(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>> {
        self.call(Call::StartAgreeing(id.to_string(), ignore_low_memory));
        self.start_with(id)
    }

    fn inspect_folder(&self, dir: PathBuf) -> Fut<Result<(Seen, Folder)>> {
        self.call(Call::InspectFolder(dir.clone()));
        let (answer, held) = {
            let inner = self.lock();
            let answer = inner.adding.folders.get(&dir).cloned();
            let held = inner.adding.held.get(&dir).map(watch::Sender::subscribe);
            (answer, held)
        };
        let seen = answer
            .as_ref()
            .map_or_else(Seen::default, |(seen, _)| seen.clone());
        let answer = match answer.map(|(_, answer)| answer) {
            Some(Ok(folder)) => Ok(folder),
            Some(Err(error)) => Err(error(dir)),
            None => Ok(Folder::Server(Found {
                kind: None,
                loader: None,
                game: None,
                build: None,
                java_major: None,
                launch: Vec::new(),
                eula_accepted: false,
            })),
        };
        Box::pin(async move {
            if let Some(mut held) = held {
                let _ = held.wait_for(|held| !*held).await;
            }
            answer.map(|answer| (seen, answer))
        })
    }

    fn relist(&self, dir: PathBuf, seen: Seen) -> Fut<Result<Server>> {
        self.call(Call::Relist(dir.clone()));
        if let Some(refused) = self.refused_for_rights() {
            return ready(Err(refused));
        }
        let (saved, held) = {
            let inner = self.lock();
            let held = inner
                .adding
                .held_relist
                .as_ref()
                .map(watch::Sender::subscribe);
            (inner.adding.folders.get(&dir).cloned(), held)
        };
        let listed = match saved {
            Some((now, Ok(Folder::Saved(config)))) if now == seen => Ok(config),
            Some((_, Ok(Folder::Saved(_)))) => Err(Error::ChangedOnDisk(dir.join("server.json"))),
            _ => Err(Error::NotAServer(dir.clone())),
        };
        let listed = listed.map(|config| {
            self.add(config.clone());
            Server { dir, config }
        });
        Box::pin(async move {
            if let Some(mut held) = held {
                let _ = held.wait_for(|held| !*held).await;
            }
            listed
        })
    }

    fn import(&self, request: ImportRequest) -> u64 {
        self.call(Call::Import(request.name.clone()));
        let id = self.add_job(&request.name);
        self.lock().adding.imports.push(request);
        self.scripted(id);
        id
    }

    fn install(&self, request: InstallRequest) -> u64 {
        self.call(Call::Install(request.name.clone()));
        let id = self.add_job(&request.name);
        self.lock().adding.installs.push(request);
        self.scripted(id);
        if std::mem::take(&mut self.lock().adding.unseen) {
            self.jobs
                .send_modify(|jobs| jobs.retain(|job| job.id != id));
        }
        id
    }

    fn jobs(&self) -> watch::Receiver<Vec<JobView>> {
        self.jobs.subscribe()
    }

    fn job_output(&self, id: u64) -> Vec<String> {
        self.lock().adding.output_reads += 1;
        let output = self.lock().adding.output.get(&id).cloned();
        output.unwrap_or_default()
    }

    fn cancel_job(&self, id: u64) {
        self.call(Call::CancelJob(id));
        if self.lock().auto {
            self.jobs.send_modify(|jobs| {
                for job in jobs.iter_mut().filter(|job| job.id == id) {
                    job.state = JobState::Cancelled;
                }
            });
        }
    }

    fn retry_job(&self, id: u64) -> Option<u64> {
        self.call(Call::RetryJob(id));
        // As the core: a job that ended badly gets a new try.
        let title = self
            .jobs
            .borrow()
            .iter()
            .find(|job| {
                job.id == id && matches!(job.state, JobState::Failed(_) | JobState::Cancelled)
            })
            .map(|job| job.title.clone());
        title.map(|title| self.add_job(&title))
    }

    fn clear_finished_jobs(&self) {
        self.call(Call::ClearFinishedJobs);
        self.jobs
            .send_modify(|jobs| jobs.retain(|job| matches!(job.state, JobState::Active)));
    }

    fn copy_server(&self, request: CopyRequest) -> u64 {
        self.call(Call::Copy(request.from.clone()));
        let id = self.add_job(&request.name);
        self.update_job(id, |job| job.step = Step::Copy);
        self.lock().copying.asked.push(request);
        id
    }

    fn copy_sizes(&self, id: &str) -> Fut<Result<CopySizes>> {
        let none = CopySizes { world: 0, all: 0 };
        let inner = self.lock();
        let sizes = inner.copying.sizes.get(id).copied().unwrap_or(none);
        let held = inner.copying.held_sizes.as_ref();
        past(held.map(watch::Sender::subscribe), Ok(sizes))
    }

    fn config_files(&self, id: &str) -> Fut<Vec<ConfigFile>> {
        ready(self.settings_files(id))
    }

    fn config_links(&self, id: &str) -> Fut<bool> {
        ready(self.lock().linked_configs.contains(id))
    }

    fn read_config(&self, id: &str, file: &ConfigFile) -> Fut<Result<Document>> {
        let read = self.read_settings(id, file);
        let gate = self.lock().held_reads.back().map(watch::Sender::subscribe);
        past(gate, read)
    }

    fn save_config(
        &self,
        id: &str,
        file: &ConfigFile,
        changes: Vec<Change>,
    ) -> Fut<Result<Document>> {
        let saved = self.save_settings_file(id, file, changes);
        let gate = self
            .lock()
            .held_config
            .as_ref()
            .map(watch::Sender::subscribe);
        past(gate, saved)
    }

    fn save_config_raw(
        &self,
        id: &str,
        file: &ConfigFile,
        original: String,
        edited: String,
    ) -> Fut<Result<Document>> {
        let saved = self.save_settings_text(id, file, &original, &edited);
        let gate = self
            .lock()
            .held_config
            .as_ref()
            .map(watch::Sender::subscribe);
        past(gate, saved)
    }

    fn files(&self, id: &str) -> Arc<dyn FilesApi> {
        self.files_of(id)
    }

    fn update(&self, id: &str, changes: ServerChanges) -> Fut<Result<()>> {
        self.call(Call::Update(id.to_string()));
        let found = self.with_server_mut(id, |server| changes.apply(&mut server.config));
        ready(found.ok_or_else(|| Error::UnknownServer(String::new())))
    }

    fn forget(&self, id: &str) -> Fut<Result<()>> {
        self.call(Call::Forget(id.to_string()));
        self.lock().servers.retain(|server| server.config.id != id);
        ready(Ok(()))
    }

    fn trash(&self, id: &str) -> Fut<Result<()>> {
        self.call(Call::Trash(id.to_string()));
        if let Some(error) = self.lock().trash_error.take() {
            return ready(Err(error));
        }
        // As the core: a folder it cannot read as this server is left alone.
        let broken = self.lock().servers.iter().find_map(|server| {
            let why = server.broken.filter(|_| server.config.id == id)?;
            Some((why, server.dir.clone()))
        });
        match broken {
            Some((BrokenWhy::Unreadable | BrokenWhy::Hangs, dir)) => {
                let path = dir.join("server.json");
                let source = std::io::ErrorKind::InvalidData.into();
                return ready(Err(Error::Io { path, source }));
            }
            Some((BrokenWhy::OtherServer, dir)) => return ready(Err(Error::OtherServer(dir))),
            Some((BrokenWhy::Missing, _)) | None => {}
        }
        self.lock().servers.retain(|server| server.config.id != id);
        let gate = self
            .lock()
            .held_trash
            .as_ref()
            .map(watch::Sender::subscribe);
        past(gate, Ok(()))
    }

    fn probe_java(&self, exe: PathBuf) -> Fut<Result<u32>> {
        self.call(Call::ProbeJava(exe));
        let held = self
            .lock()
            .adding
            .held_probe
            .as_ref()
            .map(watch::Sender::subscribe);
        past(held, self.probe())
    }

    fn installed_java(&self, vendor: JavaVendor, major: u32) -> Fut<Option<JavaHome>> {
        ready(self.installed(vendor, major))
    }

    fn memory_total(&self) -> Fut<u32> {
        ready(self.lock().adding.memory.unwrap_or(16384))
    }

    fn check_parent(&self, dir: PathBuf) -> Fut<ParentFolder> {
        let mut inner = self.lock();
        inner.checked_folders.push(dir.clone());
        let is = inner.adding.parents.get(&dir).copied();
        let gate = inner.held_checks.get(&dir).and_then(VecDeque::back);
        let gate = gate
            .or(inner.adding.held_parents.as_ref())
            .map(watch::Sender::subscribe);
        past(
            gate,
            is.unwrap_or(ParentFolder {
                writable: true,
                one_drive: false,
                own: false,
                rights: Need::Nothing,
            }),
        )
    }

    fn open_logs(&self) -> Fut<std::result::Result<(), OpenError>> {
        self.call(Call::OpenLogs);
        ready(self.lock().open_error.take().map_or(Ok(()), Err))
    }

    fn open_notices(&self) -> Fut<std::result::Result<(), OpenError>> {
        self.call(Call::OpenNotices);
        ready(self.lock().open_error.take().map_or(Ok(()), Err))
    }

    fn address(&self, id: &str) -> Fut<std::result::Result<String, NoAddress>> {
        // As from the core: what was found to work outside goes before.
        let outside = self.confirmed_outside(id);
        let mut inner = self.lock();
        inner.addresses_asked += 1;
        let address = inner.address.clone();
        let gate = inner.held_address.as_ref().map(watch::Sender::subscribe);
        let address = address.unwrap_or_else(|| Ok("192.168.0.12:25565".to_string()));
        let address = match address {
            Err(NoAddress::OnlyThisPc) => address,
            other => outside.map_or(other, Ok),
        };
        past(gate, address)
    }

    fn address_news(&self) -> broadcast::Receiver<AddressNews> {
        self.address_news.subscribe()
    }

    fn ports_held(&self, id: &str) -> Fut<Vec<Held>> {
        reach::ports_held(self, id)
    }

    fn connection(&self, id: &str) -> Fut<Result<Connection>> {
        reach::connection(self, id)
    }

    fn check_outside(&self, id: &str) -> Fut<Result<FoundOutside>> {
        reach::check_outside(self, id)
    }

    fn note_check(&self, id: &str, found: FoundOutside) -> Fut<Result<()>> {
        reach::note_check(self, id, found)
    }

    fn change_connection(&self, id: &str, change: ConnectionChange) -> Fut<Result<()>> {
        reach::change(self, id, change)
    }

    fn allow_in_firewall(
        &self,
        id: &str,
        asked: Asked,
        over_block: bool,
        _: Option<isize>,
    ) -> Fut<Result<()>> {
        reach::rules(self, id, &asked, reach::Wish::Allow { over_block })
    }

    fn close_in_firewall(
        &self,
        id: &str,
        asked: Asked,
        port: PortKey,
        _: Option<isize>,
    ) -> Fut<Result<()>> {
        reach::rules(self, id, &asked, reach::Wish::Close(port))
    }

    fn check_folder_rights(&self, folder: PathBuf, what: Use) -> Fut<Result<()>> {
        let checked = self.checked_rights(&folder, what);
        past(self.check_gate(), checked)
    }

    fn allow_folder(&self, folder: PathBuf, what: Use, _: Option<isize>) -> Fut<Result<()>> {
        self.prompted(folder, what)
    }

    fn check_backup_folder(&self, id: &str) -> Fut<Result<()>> {
        let listed = self.lock().servers.iter().any(|one| one.config.id == id);
        let checked = match listed {
            true => self.refused_for_rights().map_or(Ok(()), Err),
            // As the core: there is no folder of a server that is not there.
            false => Err(Error::UnknownServer(id.to_string())),
        };
        past(self.check_gate(), checked)
    }

    fn take_backup_cause(&self, job: u64) -> Option<Cause> {
        self.lock().rights.causes.remove(&job)
    }

    fn open(&self, id: &str, place: Place) -> Fut<std::result::Result<(), OpenError>> {
        self.call(Call::Open(id.to_string(), place));
        ready(self.lock().open_error.take().map_or(Ok(()), Err))
    }

    fn clean_leftovers(&self) -> Fut<()> {
        self.call(Call::CleanLeftovers);
        ready(())
    }

    fn orphans(&self) -> Fut<Vec<Orphan>> {
        self.call(Call::Orphans);
        ready(self.lock().orphans.clone())
    }

    fn look_for_update(&self) -> Fut<Result<Option<Release>>> {
        self.call(Call::LookForUpdate);
        let mut inner = self.lock();
        ready(match inner.look_error.take() {
            Some(error) => Err(error),
            None => Ok(inner.update.clone()),
        })
    }

    fn fetch_update(&self, release: &Release) -> (watch::Receiver<u64>, Fut<Result<()>>) {
        self.call(Call::FetchUpdate(release.version.to_string()));
        let mut inner = self.lock();
        let fetched = inner.fetch_error.take().map_or(Ok(()), Err);
        match &inner.held_fetch {
            Some((done, gate)) => (done.subscribe(), past(Some(gate.subscribe()), fetched)),
            None => (watch::channel(release.size).1, ready(fetched)),
        }
    }

    fn cancel_update(&self) {
        self.call(Call::CancelUpdate);
    }

    fn arm_update(&self, release: &Release) {
        self.call(Call::ArmUpdate(release.version.to_string()));
    }

    fn kept_in(&self) -> Fut<[KeptIn; 2]> {
        ready(self.lock().kept.clone())
    }

    fn move_place(&self, kind: Kind, to: PathBuf) -> Fut<Result<()>> {
        self.call(Call::MovePlace(kind, to));
        if let Some(refused) = self.refused_for_rights() {
            return ready(Err(refused));
        }
        let mut inner = self.lock();
        let moved = inner.move_error.take().map_or(Ok(()), Err);
        past(
            inner.held_move.as_ref().map(watch::Sender::subscribe),
            moved,
        )
    }

    fn arm_restart(&self) {
        self.call(Call::ArmRestart);
    }

    fn kill_orphan(&self, orphan: &Orphan) -> Fut<Result<()>> {
        self.call(Call::KillOrphan(orphan.server_id.clone()));
        let error = self.lock().kill_error.take();
        if let Some(error) = error {
            return ready(Err(error));
        }
        let left = |snapshot: &RunSnapshot| matches!(snapshot.state, RunState::Left { .. });
        if self.with_server_mut(&orphan.server_id, |server| left(&server.state.borrow()))
            == Some(true)
        {
            self.lock().orphans.retain(|other| other != orphan);
            self.set_state(&orphan.server_id, RunState::Stopped);
        }
        ready(Ok(()))
    }

    // Schedules

    fn plans(&self, id: &str) -> Fut<Result<Plans>> {
        let mut inner = self.lock();
        inner.schedules.plans_read += 1;
        if let Some(error) = inner.schedules.plans_error.take() {
            return ready(Err(error));
        }
        let plans = inner.schedules.plans.get(id).cloned().unwrap_or_default();
        let Some(mut held) = inner
            .schedules
            .held_plans
            .as_ref()
            .map(watch::Sender::subscribe)
        else {
            return ready(Ok(plans));
        };
        Box::pin(async move {
            let _ = held.wait_for(|held| !*held).await;
            Ok(plans)
        })
    }

    fn change_schedules(&self, id: &str, change: ScheduleChange) -> Fut<Result<Plans>> {
        self.call(Call::ChangeSchedules(id.to_string(), change.clone()));
        let wait = {
            let mut inner = self.lock();
            if inner.schedules.hold_changes {
                let (tx, rx) = oneshot::channel();
                inner.schedules.waiting_changes.push_back(tx);
                Some(rx)
            } else {
                None
            }
        };
        let inner_arc = self.inner.clone();
        let running = self.running_schedules.clone();
        let id = id.to_string();
        let apply = move || {
            let mut inner = inner_arc.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(error) = inner.schedules.change_error.take() {
                return Err(error);
            }
            let mut plans = inner.schedules.plans.get(&id).cloned().unwrap_or_default();
            apply_schedule_change(&mut plans, change)?;
            if plans.schedules.len() > 32 {
                return Err(Error::BadSchedule(BadSchedule::TooMany));
            }
            plans.schedules.iter().try_for_each(Schedule::check)?;
            inner.schedules.plans.insert(id.clone(), plans.clone());
            drop(inner);
            // Runs of schedules that were deleted or switched off end.
            running.send_modify(|running| {
                running.retain(|run| {
                    run.server_id != id
                        || plans
                            .schedules
                            .iter()
                            .any(|one| one.id == run.schedule_id && one.on)
                });
            });
            Ok(plans)
        };
        match wait {
            None => ready(apply()),
            Some(rx) => Box::pin(async move {
                let _ = rx.await;
                apply()
            }),
        }
    }

    fn schedule_next(&self, id: &str) -> HashMap<String, SystemTime> {
        let inner = self.lock();
        let plans = inner.schedules.plans.get(id);
        let on: HashSet<&str> = plans
            .into_iter()
            .flat_map(|plans| &plans.schedules)
            .filter(|one| one.on)
            .map(|one| one.id.as_str())
            .collect();
        if let Some(custom) = inner.schedules.next.get(id) {
            return custom
                .iter()
                .filter(|(sched, _)| on.contains(sched.as_str()))
                .map(|(sched, at)| (sched.clone(), *at))
                .collect();
        }
        let now = SystemTime::now();
        plans
            .into_iter()
            .flat_map(|plans| &plans.schedules)
            .filter(|one| one.on)
            .map(|one| (one.id.clone(), next_schedule(&one.when, now, &WindowsClock)))
            .collect()
    }

    fn run_schedule(&self, id: &str, schedule: &str) -> Fut<Result<()>> {
        self.call(Call::RunSchedule(id.to_string(), schedule.to_string()));
        let mut inner = self.lock();
        if let Some(error) = inner.schedules.run_error.take() {
            return ready(Err(error));
        }
        let found = inner
            .schedules
            .plans
            .get(id)
            .and_then(|plans| plans.schedules.iter().find(|one| one.id == schedule))
            .cloned();
        drop(inner);
        let Some(found) = found else {
            return ready(Ok(()));
        };
        if let Err(error) = found.check() {
            return ready(Err(error));
        }
        let Some(doing) = found.steps.first().cloned() else {
            return ready(Err(Error::BadSchedule(BadSchedule::NoSteps)));
        };
        let until = match doing {
            ScheduleStep::Wait { seconds } => {
                Some(SystemTime::now() + Duration::from_secs(u64::from(seconds)))
            }
            _ => None,
        };
        self.running_schedules.send_modify(|running| {
            if !running
                .iter()
                .any(|one| one.server_id == id && one.schedule_id == schedule)
            {
                running.push(Running {
                    server_id: id.to_string(),
                    schedule_id: schedule.to_string(),
                    step: 0,
                    doing,
                    until,
                });
            }
        });
        ready(Ok(()))
    }

    fn stop_schedule(&self, id: &str, schedule: &str) {
        self.call(Call::StopSchedule(id.to_string(), schedule.to_string()));
        self.running_schedules.send_modify(|running| {
            running.retain(|one| !(one.server_id == id && one.schedule_id == schedule));
        });
    }

    fn running_schedules(&self) -> watch::Receiver<Vec<Running>> {
        self.running_schedules.subscribe()
    }

    fn schedules_told(&self) -> broadcast::Receiver<Told> {
        self.told.subscribe()
    }

    fn schedule_due(&self, _: Duration) -> bool {
        self.lock().schedules.due
    }

    fn schedule_due_now(&self, _: Duration) -> Fut<bool> {
        let mut state = self.lock();
        let held = state.schedules.held_due_now.take();
        let due = state.schedules.due || state.schedules.due_now;
        Box::pin(async move {
            if let Some(held) = held {
                let _ = held.await;
            }
            due
        })
    }

    fn is_reviving(&self) -> bool {
        self.lock().schedules.reviving
    }

    fn schedules_keep_app(&self) -> bool {
        self.lock().schedules.keep_app
    }

    // Backups

    fn recovered(&self) -> Fut<Vec<(String, Result<Vec<String>>)>> {
        ready(std::mem::take(&mut self.lock().backups.recovered))
    }

    fn core_changes_recovered(&self) -> Fut<Vec<(String, Result<Vec<String>>)>> {
        ready(std::mem::take(&mut self.lock().backups.core_recovered))
    }

    fn can_change_core(&self, id: &str, wish: CoreWish) -> Fut<CanChange> {
        self.call(Call::CanChangeCore(id.to_string(), wish.clone()));
        let mut inner = self.lock();
        let backups = &mut inner.backups;
        let mut answer = match (backups.error.take(), &backups.answers) {
            (Some(error), _) => CanChange::No(error),
            (None, Some(answers)) => answers(&wish),
            (None, None) => CanChange::Yes {
                concerns: Vec::new(),
                may_exceed: false,
                seen: CoreSeen::stand_in(backups.core_changes),
            },
        };
        // Whatever a test has set, it is said of the server as it is now.
        if let CanChange::Yes { seen, .. } = &mut answer {
            *seen = CoreSeen::stand_in(backups.core_changes);
        }
        let gate = backups.held_core_answers.as_mut().map(|held| {
            let gate = watch::Sender::new(true);
            held.push_back(gate.clone());
            gate.subscribe()
        });
        past(gate, answer)
    }

    fn refused_core_kinds(&self, id: &str) -> Fut<Vec<(ServerKind, Error)>> {
        let now = self.with_server_mut(id, |server| server.config.kind);
        let refused = self.lock().backups.refused_kinds.clone();
        let refused = refused.into_iter().filter(|(kind, _)| Some(*kind) != now);
        ready(
            refused
                .map(|(kind, why)| (kind, Error::CoreChangeRefused(why)))
                .collect(),
        )
    }

    fn change_core(
        &self,
        id: &str,
        wish: CoreWish,
        seen: CoreSeen,
        may_stop: MayStop,
    ) -> Fut<Result<()>> {
        self.call(Call::ChangeCore(id.to_string(), wish.clone(), seen.clone()));
        self.call(Call::CoreMayStop(id.to_string(), may_stop));
        if let Some(refused) = self.refused_for_rights() {
            return ready(Err(refused));
        }
        let mut inner = self.lock();
        let held = inner.backups.held_core_change.as_ref();
        let gate = held.map(watch::Sender::subscribe);
        inner.backups.core_stopped.remove(id);
        if let Some(error) = inner.backups.error.take() {
            drop(inner);
            let (inner, id) = (self.inner.clone(), id.to_string());
            // One that is off by then was stopped for it, unless it is refused.
            return content::later(gate, move || {
                let mut inner = inner.lock().unwrap_or_else(PoisonError::into_inner);
                let server = inner.servers.iter().find(|one| one.config.id == id);
                let is_off = server.is_some_and(|one| one.state.borrow().state.is_off());
                let refused = matches!(error, Error::RunSince(_) | Error::AlreadyRunning(_));
                if is_off && !refused && may_stop != MayStop::No {
                    inner.backups.core_stopped.insert(id);
                }
                Err(error)
            });
        }
        // Only the server that the user was told of.
        if seen != CoreSeen::stand_in(inner.backups.core_changes) {
            return past(gate, Err(Error::Changing(id.to_string())));
        }
        drop(inner);
        let (inner, id) = (self.inner.clone(), id.to_string());
        // Once the core is there it is looked at what the server is by then.
        let change = move || {
            let mut inner = inner.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(server) = inner.servers.iter_mut().find(|one| one.config.id == id) else {
                return Err(Error::UnknownServer(id));
            };
            if is_another_run(server, may_stop) {
                return Err(Error::RunSince(id));
            }
            let undo = CoreUndo {
                kind: server.config.kind,
                loader: server.config.loader,
                game: server.config.game.clone(),
                backup: "before the change".to_string(),
                at: SystemTime::now(),
                reachable: true,
            };
            server.config.kind = wish.kind;
            server.config.loader = wish.loader;
            server.config.game = wish.game;
            if let Some(build) = wish.build {
                server.config.build = build;
            }
            inner.backups.core_changes += 1;
            inner.backups.undos.insert(id, undo);
            Ok(())
        };
        match gate {
            Some(gate) => content::later(Some(gate), change),
            None => ready(change()),
        }
    }

    fn was_stopped_for_core(&self, id: &str) -> bool {
        self.lock().backups.core_stopped.contains(id)
    }

    fn undo_of_core(&self, id: &str) -> Fut<Option<CoreUndo>> {
        let mut inner = self.lock();
        let undo = inner.backups.undos.get(id).cloned();
        let gate = inner.backups.held_core_undos.as_mut().map(|held| {
            let gate = watch::Sender::new(true);
            held.push_back(gate.clone());
            gate.subscribe()
        });
        past(gate, undo)
    }

    fn undo_core(&self, id: &str, agreed: CoreUndo, leave: Leave) -> Fut<Result<()>> {
        let may_stop = leave.may_stop;
        self.call(Call::UndoCore(id.to_string()));
        self.call(Call::CoreMayStop(id.to_string(), may_stop));
        let mut inner = self.lock();
        if let Some(error) = inner.backups.error.take() {
            let held = inner.backups.held_core_change.as_ref();
            return past(held.map(watch::Sender::subscribe), Err(error));
        }
        let another = inner.servers.iter().find(|one| one.config.id == id);
        if another.is_some_and(|server| is_another_run(server, may_stop)) {
            return ready(Err(Error::RunSince(id.to_string())));
        }
        drop(inner);
        if let Err(error) = self.goes_with_files(id, &leave) {
            return ready(Err(error));
        }
        let mut inner = self.lock();
        // Only what the user was told of.
        if inner.backups.undos.get(id) != Some(&agreed) {
            return ready(Err(Error::Changing(id.to_string())));
        }
        let Some(undo) = inner.backups.undos.remove(id) else {
            return ready(Err(Error::Changing(id.to_string())));
        };
        inner.backups.core_changes += 1;
        if let Some(server) = inner.servers.iter_mut().find(|one| one.config.id == id) {
            server.config.kind = undo.kind;
            server.config.loader = undo.loader;
            server.config.game = undo.game;
        }
        let gate = inner.backups.held_core_change.as_ref();
        past(gate.map(watch::Sender::subscribe), Ok(()))
    }

    fn kept_cores(&self) -> Fut<(usize, u64)> {
        ready(self.lock().backups.kept_cores)
    }

    fn empty_cores(&self) -> Fut<Result<()>> {
        self.call(Call::EmptyCores);
        self.lock().backups.kept_cores = (0, 0);
        ready(Ok(()))
    }

    fn maybe_not_saving(&self) -> Fut<Vec<String>> {
        ready(self.lock().backups.not_saving.clone())
    }

    fn restore_unfinished(&self, id: &str) -> Fut<bool> {
        ready(self.lock().copying.unfinished.contains(id))
    }

    fn backups(&self, id: &str) -> Fut<Result<backup::Overview>> {
        let mut inner = self.lock();
        *inner.backups.read.entry(id.to_string()).or_default() += 1;
        if let Some(error) = inner.backups.error.take() {
            return ready(Err(error));
        }
        let overview = inner.backups.overviews.get(id);
        let overview = overview.cloned().unwrap_or_default();
        let gate = inner.backups.held_listing.as_ref();
        past(gate.map(watch::Sender::subscribe), Ok(overview))
    }

    fn backup_jobs(&self) -> watch::Receiver<Vec<BackupJob>> {
        self.backup_jobs.subscribe()
    }

    fn take_failed_backups(&self) -> Vec<BackupJob> {
        std::mem::take(&mut self.failed_backups().fresh)
    }

    fn take_content_left(&self) -> Vec<(String, Vec<Left>)> {
        std::mem::take(&mut self.lock().backups.content_left)
    }

    fn contents(&self, id: &str, kind: ContentKind) -> Fut<Result<Vec<ContentItem>>> {
        self.listed(id, kind)
    }

    fn look_for_content_updates(&self, id: &str) -> Fut<Result<()>> {
        ready(self.looked(id))
    }

    fn content_updates(&self, id: &str) -> usize {
        self.updates_of(id)
    }

    fn content_changed(&self) -> watch::Receiver<u64> {
        self.content_watch()
    }

    fn content_waiting(&self, id: &str) -> Fut<usize> {
        ready(self.waiting_of(id))
    }

    fn content_waits(&self, id: &str) -> Fut<(usize, Option<ChangeId>)> {
        ready(self.waits_of(id))
    }

    fn search_content(&self, query: Query) -> Fut<Result<SearchPage>> {
        if matches!(query.what, SearchWhat::Pack { .. }) {
            return self.packs_searched(query);
        }
        self.searched(query)
    }

    fn content_projects(&self, id: &str, kind: ContentKind) -> Fut<Result<HashSet<String>>> {
        ready(Ok(self.projects_in(id, kind)))
    }

    fn content_versions(&self, id: &str, item: ItemId) -> Fut<Result<Vec<Version>>> {
        self.versions_for(id, &item)
    }

    fn content_icon(&self, url: String) -> Fut<Result<Vec<u8>>> {
        self.icon_of(url)
    }

    fn modpack_versions(&self, project: &str) -> Fut<Result<Vec<Version>>> {
        self.versions_of_pack(project)
    }

    fn look_at_pack(&self, source: Source) -> Fut<Result<PackRead>> {
        self.pack_looked_at(source)
    }

    fn make_pack(&self, request: PackRequest) -> u64 {
        self.made_of_pack(request)
    }

    fn pack_about(&self, id: &str) -> Fut<Option<PackAbout>> {
        self.about_of(id)
    }

    fn newer_pack(&self, id: &str) -> Fut<Result<Option<Version>>> {
        self.newer_of(id)
    }

    fn can_update_pack(&self, id: &str, _: Source, gives_up: Option<ChangeId>) -> Fut<CanUpdate> {
        if let Some(refused) = self.refused_for_rights() {
            return ready(CanUpdate::No(refused));
        }
        self.can_update(id, gives_up)
    }

    fn update_pack(
        &self,
        id: &str,
        to: Source,
        agreed: Vec<Concern>,
        leave: Leave,
    ) -> Fut<Result<PackChanged>> {
        if let Some(refused) = self.refused_for_rights() {
            return ready(Err(refused));
        }
        self.updated(id, to, agreed, leave)
    }

    fn pack_undo(&self, id: &str) -> Fut<Option<PackUndo>> {
        ready(self.undo_of(id))
    }

    fn undo_pack(&self, id: &str, undo: PackUndo, leave: Leave) -> Fut<Result<()>> {
        ready(self.undone(id, undo, leave))
    }

    fn kept_files(&self, id: &str) -> Fut<Vec<String>> {
        ready(self.kept_of(id))
    }

    fn forget_kept_files(&self, id: &str, asked: Vec<String>) -> Fut<Result<()>> {
        ready(self.forgot_kept(id, &asked))
    }

    fn read_kept(&self, id: &str, name: &str) -> Fut<Result<TextFile>> {
        self.kept_text(id, name)
    }

    fn choose_content(
        &self,
        id: &str,
        kind: ContentKind,
        project: String,
        version: Option<String>,
    ) -> Fut<Result<Choice>> {
        self.chosen_new(id, kind, project, version)
    }

    fn choose_content_over(
        &self,
        id: &str,
        kind: ContentKind,
        item: ItemId,
        version: String,
    ) -> Fut<Result<Choice>> {
        self.chosen_over(id, kind, &item, &version)
    }

    fn choose_updates(&self, id: &str, items: Vec<ItemId>) -> Fut<Result<Choice>> {
        self.chosen(id, &items)
    }

    fn change_content(&self, id: &str, edits: Vec<Edit>) -> Fut<Result<Done>> {
        if let Some(refused) = self.refused_for_rights() {
            return ready(Err(refused));
        }
        self.changed_by(id, edits)
    }

    fn take_back_content(&self, id: &str, change: ChangeId) -> Fut<Result<ContentTold>> {
        if let Some(refused) = self.refused_for_rights() {
            return ready(Err(refused));
        }
        self.taken_back(id, change)
    }

    fn content_failed_after(&self, id: &str) -> Fut<Option<ChangeId>> {
        self.failed_change(id)
    }

    fn drop_content_waiting(&self, id: &str) -> Fut<Result<()>> {
        self.dropped_waiting(id)
    }

    fn content_settings(&self, id: &str, item: ItemId) -> Fut<Result<Option<Settings>>> {
        self.settings_of(id, &item)
    }

    fn is_folder(&self, path: PathBuf) -> Fut<bool> {
        ready(self.folder_at(&path))
    }

    fn look_at(
        &self,
        id: &str,
        own: Own,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Fut<Result<Looked>> {
        self.looked_at(id, own, on, cancel)
    }

    fn watch_downloads(&self) -> watch::Receiver<Vec<WebFile>> {
        self.watch_came()
    }

    fn gone_files(&self, files: Vec<PathBuf>) -> Fut<Vec<PathBuf>> {
        ready(self.gone_downloads(files))
    }

    fn must_warn(&self, id: &str) -> Fut<bool> {
        ready(!self.warned_of(id))
    }

    fn warned(&self, id: &str) -> Fut<()> {
        self.note_warned(id);
        ready(())
    }

    fn worlds(&self, id: &str) -> Fut<Result<Vec<World>>> {
        let worlds = Ok(self.worlds_of(id));
        let gate = self.lock().held_worlds.back().map(watch::Sender::subscribe);
        past(gate, worlds)
    }

    fn world_size(&self, id: &str, world: World, _: CancellationToken) -> Fut<Result<u64>> {
        self.size_of_world(id, &world.name)
    }

    fn worlds_in(&self, source: PathBuf) -> Fut<Result<Vec<FoundWorld>>> {
        ready(self.found_in(&source))
    }

    fn put_world(
        &self,
        id: &str,
        source: PathBuf,
        at: String,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Fut<Result<PutWorld>> {
        self.world_put(id, &source, &at, on, cancel)
    }

    fn use_world(&self, id: &str, name: &str, may_stop: MayStop) -> Fut<Result<()>> {
        if let Some(refused) = self.refused_for_rights() {
            return ready(Err(refused));
        }
        self.world_used(id, name, may_stop)
    }

    fn trash_world(&self, id: &str, world: World) -> Fut<Result<()>> {
        self.world_trashed(id, &world)
    }

    fn backups_changed(&self) -> watch::Receiver<u64> {
        self.backups_changed.subscribe()
    }

    fn backup_work(&self) -> watch::Receiver<usize> {
        self.backup_work.subscribe()
    }

    fn back_up(&self, id: &str, note: String) -> Fut<Result<FullMade>> {
        self.call(Call::BackUp(id.to_string(), note.clone()));
        if let Some(refused) = self.refused_for_rights() {
            return ready(Err(refused));
        }
        let links = self.lock().backups.links_left_out;
        self.backed(id, |overview, number| {
            let info = made_up(number, Cause::Manual, note);
            overview.manual.backups.insert(0, info.clone());
            FullMade {
                info,
                links_left_out: vec!["link".to_string(); links],
                left_out: Vec::new(),
            }
        })
    }

    fn back_up_auto(&self, id: &str, cause: Cause) -> Fut<Result<Auto>> {
        self.call(Call::BackUpAuto(id.to_string(), cause.clone()));
        let failed = self.lock().rights.auto_backup_fails.take();
        if let Some(refused) = failed.or_else(|| self.refused_for_rights()) {
            return ready(Err(refused));
        }
        self.backed(id, |overview, number| {
            let info = made_up(number, cause, String::new());
            overview.auto.backups.insert(0, info.clone());
            Auto::Made(info)
        })
    }

    fn cancel_backup(&self, job: u64) {
        self.call(Call::CancelBackup(job));
        self.backup_jobs.send_modify(|jobs| {
            for one in jobs.iter_mut().filter(|one| one.id == job) {
                one.state = JobState::Cancelled;
            }
        });
    }

    fn delete_backup(&self, id: &str, tab: Tab, backup: &str) -> Fut<Result<()>> {
        self.call(Call::DeleteBackup(id.to_string(), tab, backup.to_string()));
        self.backed(id, |overview, _| {
            let listing = match tab {
                Tab::Auto => &mut overview.auto,
                Tab::Manual => &mut overview.manual,
            };
            listing.backups.retain(|one| one.id != backup);
        })
    }

    fn keep_backup(&self, id: &str, backup: &str, kept: bool) -> Fut<Result<()>> {
        self.call(Call::KeepBackup(id.to_string(), backup.to_string(), kept));
        self.backed(id, |overview, _| {
            let mut all = overview.auto.backups.iter_mut();
            if let Some(one) = all.find(|one| one.id == backup) {
                one.kept = kept;
            }
        })
    }

    fn note_backup(&self, id: &str, backup: &str, note: String) -> Fut<Result<()>> {
        let call = Call::NoteBackup(id.to_string(), backup.to_string(), note.clone());
        self.call(call);
        self.backed(id, |overview, _| {
            let mut all = overview.manual.backups.iter_mut();
            if let Some(one) = all.find(|one| one.id == backup) {
                one.note = note;
            }
        })
    }

    fn export_backup(&self, id: &str, backup: &str, to: PathBuf) -> Fut<Result<()>> {
        self.call(Call::ExportBackup(id.to_string(), backup.to_string(), to));
        self.backed(id, |_, _| ())
    }

    fn restore_backup(
        &self,
        id: &str,
        tab: Tab,
        backup: Chosen,
        what: What,
        leave: Leave,
    ) -> Fut<Result<()>> {
        let may_stop = leave.may_stop;
        let stops = self.stops(may_stop);
        let call = Call::RestoreBackup(id.to_string(), tab, backup.id.clone(), what, stops);
        self.call(call);
        self.lock().backups.chosen.push(backup);
        let on = self
            .lock()
            .servers
            .iter()
            .any(|server| server.config.id == id && !server.state.borrow().state.is_off());
        if on && !stops {
            return self.held(ready(Err(Error::AlreadyRunning(id.to_string()))));
        }
        if what == What::Whole
            && let Err(error) = self.goes_with_files(id, &leave)
        {
            return self.held(ready(Err(error)));
        }
        let (inner, id) = (self.inner.clone(), id.to_string());
        let done = self.held(self.backed(&id, |_, _| ()));
        Box::pin(async move {
            let done = done.await;
            refuse_another_run(&inner, &id, may_stop)?;
            done
        })
    }

    fn backup_plan_deletes(&self, id: &str, plan: BackupPlan) -> Fut<Result<Vec<Doomed>>> {
        self.call(Call::BackupPlanDeletes(id.to_string(), plan));
        let mut inner = self.lock();
        let answer = match inner.backups.error.take() {
            Some(error) => Err(error),
            None => Ok(inner.backups.plan_deletes.clone()),
        };
        drop(inner);
        self.held(ready(answer))
    }

    fn manual_would_exceed(&self, id: &str) -> Fut<Result<bool>> {
        let mut inner = self.lock();
        if let Some(error) = inner.backups.error.take() {
            return ready(Err(error));
        }
        let overview = inner.backups.overviews.get(id);
        ready(Ok(overview.is_some_and(backup::Overview::is_over)))
    }

    fn set_backup_plan(&self, id: &str, plan: BackupPlan, take_along: bool) -> Fut<Result<()>> {
        self.call(Call::SetBackupPlan(
            id.to_string(),
            plan.clone(),
            take_along,
        ));
        // As the core: only a folder that is chosen is asked about.
        if plan.dir.is_some()
            && let Some(refused) = self.refused_for_rights()
        {
            return self.held(ready(Err(refused)));
        }
        let mut inner = self.lock();
        if let Some(error) = inner.backups.error.take() {
            drop(inner);
            return self.held(ready(Err(error)));
        }
        let limit = plan.limit_gb.map(|gb| u64::from(gb) << 30);
        if let Some(overview) = inner.backups.overviews.get_mut(id) {
            overview.limit = limit;
        }
        let saved = &mut inner
            .schedules
            .plans
            .entry(id.to_string())
            .or_default()
            .backup;
        // Without a folder the one there is stays, as in the core.
        let dir = plan.dir.clone().or_else(|| saved.dir.take());
        *saved = BackupPlan { dir, ..plan };
        drop(inner);
        self.backups_changed.send_modify(|count| *count += 1);
        self.held(ready(Ok(())))
    }

    fn show_backup(&self, id: &str, backup: &str) -> Fut<std::result::Result<(), OpenError>> {
        self.call(Call::ShowBackup(id.to_string(), backup.to_string()));
        ready(self.lock().open_error.take().map_or(Ok(()), Err))
    }

    fn open_backup_folder(&self, id: &str) -> Fut<std::result::Result<(), OpenError>> {
        self.call(Call::OpenBackupFolder(id.to_string()));
        ready(self.lock().open_error.take().map_or(Ok(()), Err))
    }

    fn newer_game(&self, backup: &str, now: &str) -> Fut<bool> {
        self.call(Call::NewerGame(backup.to_string(), now.to_string()));
        let games = self.lock().backups.newer_games.clone();
        self.newer_answered(games.iter().any(|game| game == backup))
    }

    fn starts_with_windows(&self) -> Fut<Result<bool>> {
        let inner = self.lock();
        let gate = inner.cards.held_autostart.as_ref();
        let gate = gate.map(watch::Sender::subscribe);
        let answer = if inner.cards.autostart_unreadable {
            Err(Error::Io {
                path: PathBuf::new(),
                source: std::io::ErrorKind::PermissionDenied.into(),
            })
        } else {
            Ok(inner.backups.starts_with_windows)
        };
        past(gate, answer)
    }

    fn set_starts_with_windows(&self, on: bool) -> Fut<Result<()>> {
        self.call(Call::StartWithWindows(on));
        let mut inner = self.lock();
        if let Some(error) = inner.backups.error.take() {
            return ready(Err(error));
        }
        inner.backups.starts_with_windows = on;
        ready(Ok(()))
    }

    // Layout

    fn layout(&self) -> Fut<Layout> {
        let read = self.layout_now();
        let held = self.lock().layout.held_read.take();
        match held {
            Some(held) => Box::pin(async move {
                let _ = held.await;
                read
            }),
            None => ready(read),
        }
    }

    fn change_layout(&self, change: LayoutChange) -> Fut<Result<Layout>> {
        self.call(Call::ChangeLayout(change.clone()));
        let wait = {
            let mut inner = self.lock();
            if inner.layout.hold_changes {
                let (tx, rx) = oneshot::channel();
                inner.layout.waiting_changes.push_back(tx);
                Some(rx)
            } else {
                None
            }
        };
        let inner_arc = self.inner.clone();
        let apply = move || {
            let mut inner = inner_arc.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(error) = inner.layout.change_error.take() {
                return Err(error);
            }
            check_change(&change)?;
            let listed: Vec<String> = inner.servers.iter().map(|s| s.config.id.clone()).collect();
            let mut next = inner.layout.layout.clone();
            next.fit(&listed);
            next.apply(&change);
            inner.layout.layout = next.clone();
            Ok(next)
        };
        match wait {
            None => ready(apply()),
            Some(rx) => Box::pin(async move {
                let _ = rx.await;
                apply()
            }),
        }
    }

    fn total_backup_bytes(&self) -> Fut<Result<u64>> {
        ready(Ok(self.lock().cards.total_bytes))
    }

    fn total_backup_deletes(&self, limit_gb: u32) -> Fut<Result<Vec<Doomed>>> {
        self.call(Call::TotalBackupDeletes(limit_gb));
        let mut inner = self.lock();
        let gate = inner.cards.holds_deletes.then(|| {
            let gate = watch::Sender::new(true);
            let held = gate.subscribe();
            inner.cards.held_deletes.push_back(gate);
            held
        });
        past(gate, Ok(inner.cards.total_deletes.clone()))
    }

    fn invite_link(&self) -> Fut<Result<String>> {
        ready(Ok(self.friends.link()))
    }

    fn renew_link(&self) -> Fut<Result<String>> {
        self.friends.renew()
    }

    fn friends(&self) -> watch::Receiver<usize> {
        self.friends.count.subscribe()
    }

    fn cut_off_by_end(&self) -> HashSet<Who> {
        self.friends.cut_off()
    }

    fn cut_off_by_new_link(&self) -> HashSet<Who> {
        self.friends.cut_off()
    }

    fn let_games_in(&self, may: bool) {
        self.friends.let_games_in(may);
    }

    fn asked(&self, id: &str) -> Fut<Vec<Unlisted>> {
        self.friends.asked(id)
    }

    fn forget_asked(&self, id: &str, name: &str) -> Fut<Result<Option<WayBack>>> {
        self.forgot_asked(id, name)
    }

    fn launcher_shown(&self) -> bool {
        self.friends.shown_app()
    }

    fn shown_to_friends(&self) -> Fut<usize> {
        self.shown_count()
    }

    fn choices(&self, id: &str) -> Fut<Result<Choices>> {
        self.choices_of(id)
    }

    fn sent_to_friends(&self, id: &str) -> Fut<Result<Sent>> {
        self.sent_of(id)
    }

    fn show_to_friends(&self, id: &str, shown: bool) -> Fut<Result<()>> {
        self.show(id, shown)
    }

    fn asks_for_friends(
        &self,
        id: &str,
        place: FilePlace,
        file: PathBuf,
    ) -> Fut<Result<Option<AskFirst>>> {
        self.asks_of_own_file(id, place, &file)
    }

    fn put_for_friends(&self, id: &str, place: FilePlace, file: PathBuf) -> Fut<Result<Put>> {
        self.put_own_file(id, place, &file)
    }

    fn put_found_for_friends(
        &self,
        id: &str,
        place: FilePlace,
        project: String,
        title: String,
    ) -> Fut<Result<Vec<Put>>> {
        self.put_found(id, place, project, title)
    }

    fn unput_for_friends(&self, id: &str, puts: Vec<Put>) -> Fut<Result<()>> {
        self.unput(id, puts)
    }

    fn take_from_friends(&self, id: &str, place: FilePlace, name: String) -> Fut<Result<Added>> {
        self.take(id, place, &name)
    }

    fn give_back_to_friends(&self, id: &str, gone: Added) -> Fut<Result<()>> {
        self.give_back(id, gone)
    }

    fn friends_must(
        &self,
        id: &str,
        place: FilePlace,
        name: String,
        must: bool,
    ) -> Fut<Result<()>> {
        self.set_must(id, place, &name, must)
    }

    fn set_friends_defaults(&self, id: &str, defaults: Defaults) -> Fut<Result<()>> {
        self.set_defaults(id, defaults)
    }

    fn allow_proxies(&self, id: &str) -> Fut<Result<()>> {
        self.lift_proxies(id)
    }

    fn link_trouble(&self) -> Fut<Option<Error>> {
        ready(self.friends.trouble())
    }
}

/// `count` backups that a limit is said to delete, the oldest first: of the
/// servers in turn, one every seven hours up to now.
fn made_doomed(servers: &[&str], count: usize) -> Vec<Doomed> {
    let now = SystemTime::now();
    let of = servers.iter().cycle().take(count).enumerate();
    of.map(|(ix, server)| Doomed {
        server: server.to_string(),
        id: format!("gone-{ix}"),
        at: now - Duration::from_secs((count - ix) as u64 * 7 * 3600),
    })
    .collect()
}

/// A backup as the demo makes one: of nothing.
fn made_up(number: u64, cause: Cause, note: String) -> BackupInfo {
    BackupInfo {
        id: format!("demo-{number}"),
        at: SystemTime::now(),
        cause,
        note,
        kind: ServerKind::Paper,
        game: "26.4.1".to_string(),
        new_bytes: 0,
        whole_bytes: 0,
        left_out: 0,
        kept: false,
        stamp: number.to_string(),
    }
}

/// The schedules of the mockup (`docs/design/backup-schedule.html`).
fn mockup_plans() -> Plans {
    let local_at = |days_offset: i64, hour: u8, minute: u8| -> SystemTime {
        let now = SystemTime::now();
        let day = if days_offset >= 0 {
            now + Duration::from_secs(days_offset as u64 * 24 * 3600)
        } else {
            now - Duration::from_secs(days_offset.unsigned_abs() * 24 * 3600)
        };
        let local = Local {
            hour,
            minute,
            second: 0,
            ..WindowsClock.local(day)
        };
        WindowsClock.system(&local).unwrap_or(day)
    };
    let today = WindowsClock.local(SystemTime::now());
    // Most recent Saturday (weekday 5, where 0 is Monday).
    let since_sat = (i64::from(today.weekday) - 5).rem_euclid(7);
    Plans {
        schedules: vec![
            Schedule {
                id: "daily-restart".to_string(),
                name: "매일 다시 시작".to_string(),
                on: true,
                when: When::Daily {
                    at: TimeOfDay { hour: 6, minute: 0 },
                },
                steps: vec![
                    ScheduleStep::Say {
                        text: "5분 뒤 서버를 다시 시작합니다".to_string(),
                    },
                    ScheduleStep::Wait { seconds: 300 },
                    ScheduleStep::Power {
                        action: Power::Restart,
                    },
                ],
                only_running: true,
                last: Some(LastRun {
                    at: local_at(0, 6, 0),
                    result: RunResult::Done,
                }),
            },
            Schedule {
                id: AUTO_BACKUP.to_string(),
                name: "자동 백업".to_string(),
                on: true,
                when: When::Every { minutes: 180 },
                steps: vec![ScheduleStep::Backup],
                only_running: true,
                last: Some(LastRun {
                    at: local_at(0, 18, 0),
                    result: RunResult::Done,
                }),
            },
            Schedule {
                id: "weekend-start".to_string(),
                name: "주말 저녁에 켜기".to_string(),
                on: true,
                when: When::Weekly {
                    days: Days((1 << 4) | (1 << 5)),
                    at: TimeOfDay {
                        hour: 19,
                        minute: 0,
                    },
                },
                steps: vec![
                    ScheduleStep::Power {
                        action: Power::Start,
                    },
                    ScheduleStep::Wait { seconds: 60 },
                    ScheduleStep::Command {
                        text: "weather clear".to_string(),
                    },
                ],
                only_running: false,
                last: Some(LastRun {
                    at: local_at(-since_sat, 19, 0),
                    result: RunResult::Done,
                }),
            },
        ],
        backup: BackupPlan {
            dir: Some(PathBuf::from(r"D:\minecraft-backup\참나무 마을")),
            on_stop: true,
            ..BackupPlan::default()
        },
    }
}

impl DemoBackend {
    /// The mockup with an automatic backup currently copying, for `--demo backup-running`.
    pub fn running_backup_mockup() -> DemoBackend {
        const MIB: u64 = 1024 * 1024;
        let demo = DemoBackend::mockup();
        demo.set_backup_jobs(vec![BackupJob {
            id: 1,
            server_id: "oak".to_string(),
            work: backup::Work::Auto,
            stage: backup::Stage::Copying,
            done: 18 * MIB,
            total: Some(38 * MIB),
            state: JobState::Active,
        }]);
        demo
    }

    /// The mockup with the newest builds of the first server's version, one of
    /// which is older than the newest, as the window that changes its core has
    /// them (`docs/design/core-copy.html`).
    pub fn core_mockup() -> DemoBackend {
        let demo = DemoBackend::settings_mockup();
        let builds = ["95", "94", "93"].map(|id| Build {
            id: id.to_string(),
            channel: Channel::Stable,
            recommended: false,
        });
        let builds = Some(builds.to_vec());
        demo.set_builds(ServerKind::Paper, None, "26.4.1", builds);
        demo.with_server_mut("oak", |oak| oak.config.build = "93".to_string());
        demo
    }

    /// [`DemoBackend::core_mockup`] after a change from Vanilla 26.3, made
    /// yesterday evening.
    pub fn changed_core_mockup() -> DemoBackend {
        let demo = DemoBackend::core_mockup();
        let yesterday = SystemTime::now() - Duration::from_secs(24 * 3600);
        let evening = Local {
            hour: 21,
            minute: 10,
            second: 0,
            ..WindowsClock.local(yesterday)
        };
        let undo = CoreUndo {
            kind: ServerKind::Vanilla,
            loader: None,
            game: "26.3".to_string(),
            backup: "before the change".to_string(),
            at: WindowsClock.system(&evening).unwrap_or(yesterday),
            reachable: true,
        };
        demo.set_core_undo("oak", Some(undo));
        demo
    }

    /// The mockup with no backups yet, for `--demo backup-empty`.
    pub fn empty_backup_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.set_backups("oak", backup::Overview::default());
        demo
    }
}

/// The backups of the mockup (`docs/design/backup-schedule.html`).
fn mockup_backups() -> backup::Overview {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    let local_at = |days_offset: i64, hour: u8, minute: u8| -> SystemTime {
        let now = SystemTime::now();
        let day = if days_offset >= 0 {
            now + Duration::from_secs(days_offset as u64 * 24 * 3600)
        } else {
            now - Duration::from_secs(days_offset.unsigned_abs() * 24 * 3600)
        };
        let local = Local {
            hour,
            minute,
            second: 0,
            ..WindowsClock.local(day)
        };
        WindowsClock.system(&local).unwrap_or(day)
    };
    let auto_item =
        |id: &str, days: i64, hour: u8, minute: u8, cause: Cause, bytes: u64, kept: bool| {
            BackupInfo {
                id: id.to_string(),
                at: local_at(days, hour, minute),
                cause,
                note: String::new(),
                kind: ServerKind::Paper,
                game: "26.4.1".to_string(),
                new_bytes: bytes,
                whole_bytes: (1.5 * GIB as f64) as u64,
                left_out: 0,
                kept,
                stamp: String::new(),
            }
        };
    let manual_item =
        |id: &str, days: i64, hour: u8, minute: u8, note: &str, bytes: u64| BackupInfo {
            id: id.to_string(),
            at: local_at(days, hour, minute),
            cause: Cause::Manual,
            note: note.to_string(),
            kind: ServerKind::Paper,
            game: "26.4.1".to_string(),
            new_bytes: bytes,
            whole_bytes: bytes,
            left_out: 0,
            kept: false,
            stamp: String::new(),
        };
    let every_3h = || Cause::Every { minutes: 180 };
    backup::Overview {
        auto: backup::Listing {
            backups: vec![
                auto_item("a1", 0, 18, 0, every_3h(), 38 * MIB, false),
                auto_item("a2", 0, 15, 0, every_3h(), 21 * MIB, false),
                auto_item("a3", 0, 12, 0, every_3h(), 44 * MIB, false),
                auto_item("a4", -1, 23, 48, Cause::OnStop, 64 * MIB, true),
                auto_item("a5", -1, 21, 10, Cause::BeforeRestore, 12 * MIB, false),
                auto_item("a6", -1, 18, 0, every_3h(), 47 * MIB, false),
                auto_item(
                    "a7",
                    -2,
                    22,
                    2,
                    Cause::OnStop,
                    (1.4 * GIB as f64) as u64,
                    false,
                ),
            ],
            bytes: (1.6 * GIB as f64) as u64,
            unreadable: 0,
        },
        manual: backup::Listing {
            backups: vec![
                manual_item("m1", 0, 13, 20, "네더 원정 전", (1.8 * GIB as f64) as u64),
                manual_item("m2", -6, 20, 0, "모드 바꾸기 전", (1.7 * GIB as f64) as u64),
                manual_item("m3", -13, 21, 33, "", (1.6 * GIB as f64) as u64),
            ],
            bytes: (5.1 * GIB as f64) as u64,
            unreadable: 0,
        },
        free: Some(312 * GIB),
        limit: Some(20 * GIB),
    }
}
