//! A backend that touches no disk, no network and no server: what it was asked
//! is remembered, and what it says comes from whoever holds it.
//!
//! [`DemoBackend::mockup`] is what `--demo` shows, the data of
//! `docs/design/manager.html`. The tests start from [`DemoBackend::new`] and
//! change states themselves.

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use mcsm_core::{
    Error, Result,
    catalog::Cached,
    config::{Change, ConfigFile, Document, Format},
    files::{FileEntry, Imported, OnConflict, RelPath, TextFile, Undo},
    import::{Folder, Found, ImportRequest, Seen},
    install::{InstallRequest, InstallWarning, Step},
    jobs::{JobState, JobView},
    metrics::{FolderSize, Mark, MarkKind, Net, Overview, Space, Usage},
    model::{ArclightLoader, JavaChoice, LaunchSpec, Server, ServerConfig, ServerKind},
    net_agent::NetState,
    ping::Players,
    provider::{Build, Channel, GameVersion},
    run::{ConsoleLine, Level, Orphan, Problem, RunState, StartError},
    store::{AppSettings, CloseBehavior},
};
use tokio::sync::{broadcast, watch};

use crate::backend::{Backend, FilesApi, Fut, ParentFolder, ServerEntry};

/// What the backend was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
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
}

struct DemoServer {
    config: ServerConfig,
    /// `Some(missing)` for one that cannot be read.
    broken: Option<bool>,
    state: watch::Sender<RunState>,
    overview: watch::Sender<Overview>,
    console: Vec<ConsoleLine>,
    lines: broadcast::Sender<ConsoleLine>,
}

#[derive(Default)]
struct Inner {
    servers: Vec<DemoServer>,
    calls: Vec<Call>,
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
}

pub struct DemoBackend {
    inner: Arc<Mutex<Inner>>,
    settings: Arc<Mutex<AppSettings>>,
    jobs: watch::Sender<Vec<JobView>>,
    catalog: watch::Sender<u64>,
}

fn ready<T: Send + 'static>(value: T) -> Fut<T> {
    Box::pin(std::future::ready(value))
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
            })),
            jobs: watch::Sender::new(Vec::new()),
            catalog: watch::Sender::new(0),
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

    fn add(&self, config: ServerConfig) {
        self.lock().servers.push(DemoServer {
            config,
            broken: None,
            state: watch::Sender::new(RunState::Stopped),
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
        self.with_server_mut(id, |server| server.state.send_replace(state));
    }

    pub fn set_overview(&self, id: &str, overview: Overview) {
        self.with_server_mut(id, |server| server.overview.send_replace(overview));
    }

    pub fn push_line(&self, id: &str, level: Level, text: &str) {
        self.with_server_mut(id, |server| {
            let line = ConsoleLine {
                seq: server.console.last().map_or(1, |line| line.seq + 1),
                time: SystemTime::now(),
                level,
                text: text.to_string(),
            };
            server.console.push(line.clone());
            let _ = server.lines.send(line);
        });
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

    pub fn fail_next_start(&self, error: StartError) {
        self.lock().start_errors.push_back(error);
    }

    /// Lists a server as one that cannot be read.
    pub fn break_server(&self, id: &str, missing: bool) {
        self.with_server_mut(id, |server| server.broken = Some(missing));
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

    pub fn fail_next_kill(&self, error: Error) {
        self.lock().kill_error = Some(error);
    }

    fn entries(&self) -> Vec<ServerEntry> {
        let dir = self.settings_now().servers_dir;
        self.lock()
            .servers
            .iter()
            .map(|server| {
                let dir = dir.join(&server.config.name);
                match server.broken {
                    Some(missing) => ServerEntry::Broken {
                        id: server.config.id.clone(),
                        dir,
                        missing,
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
            let _ = state
                .wait_for(|s| matches!(s, RunState::Stopped | RunState::Crashed { .. }))
                .await;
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

    fn start_with(&self, id: &str) -> Result<(), StartError> {
        let (error, auto) = {
            let mut inner = self.lock();
            (inner.start_errors.pop_front(), inner.auto)
        };
        if let Some(error) = error {
            return Err(error);
        }
        if auto {
            self.set_state(
                id,
                RunState::Running {
                    since: SystemTime::now(),
                },
            );
        }
        Ok(())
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
        demo.add(config("oak", "참나무 마을", ServerKind::Paper, 0));
        demo.add(config("lab", "모드 실험실", ServerKind::NeoForge, 1));
        demo.add(config("build", "건축 서버", ServerKind::Vanilla, 2));
        demo.lock().auto = true;
        let started = SystemTime::now() - Duration::from_secs(3 * 3600 + 12 * 60);
        demo.set_state("oak", RunState::Running { since: started });
        demo.set_overview("oak", mockup_overview());
        for (level, text) in MOCKUP_LINES {
            demo.push_line("oak", level, text);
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
        demo
    }

    /// The mockup without any server or job.
    pub fn empty_mockup() -> DemoBackend {
        let demo = DemoBackend::new();
        demo.lock().auto = true;
        demo
    }

    /// The mockup with a server that does not end when it is told to.
    pub fn overdue_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.lock().overdue = true;
        demo
    }
}

const MOCKUP_LINES: [(Level, &str); 7] = [
    (Level::Info, "민들레님이 접속했습니다"),
    (Level::Info, "도토리님이 접속했습니다"),
    (Level::Info, "자동 백업 시작"),
    (Level::Warn, "Can't keep up! 2104ms 밀림"),
    (Level::Info, "자동 백업 완료, 38 MB"),
    (Level::Info, "<솔방울> 광산 입구에 횃불 좀 놔줘"),
    (Level::Info, "<이끼돌> 지금 가는 중"),
];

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
    const MB: u64 = 1024 * 1024;
    let cpu = mockup_cpu();
    let history = std::array::from_fn(|i| {
        Some(Usage {
            cpu: cpu[i],
            memory_mb: ((38. + i as f32 / 5. + ((i * 3) % 7) as f32) * 81.92) as u32,
            net: Some(Net {
                up: 400_000 + (i as u64 % 7) * 40_000,
                down: 60_000 + (i as u64 % 5) * 8_000,
            }),
        })
    });
    let joined = |minutes_ago, name: &str| Mark {
        minutes_ago,
        kind: MarkKind::Joined(name.to_string()),
    };
    Overview {
        usage: Some(Usage {
            cpu: 23.,
            memory_mb: 4198,
            net: Some(Net {
                up: 640_000,
                down: 85_000,
            }),
        }),
        space: Space {
            folder: FolderSize {
                world: 1946 * MB,
                server: 310 * MB,
                content: 120 * MB,
                logs: 85 * MB,
                other: 0,
            },
            drive_free: 212 * 1024 * MB,
            pc_memory_free_mb: 5325,
        },
        history,
        marks: vec![joined(51, "민들레"), joined(39, "도토리")],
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
                up: 1_932_735_283,
                down: 251_658_240,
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

/// An empty server folder, which can be changed but holds nothing.
struct DemoFiles;

impl FilesApi for DemoFiles {
    fn list(&self, _: RelPath) -> Fut<Result<Vec<FileEntry>>> {
        ready(Ok(Vec::new()))
    }

    fn search(&self, _: String, _: usize) -> Fut<Result<Vec<(RelPath, FileEntry)>>> {
        ready(Ok(Vec::new()))
    }

    fn create_dir(&self, _: RelPath) -> Fut<Result<()>> {
        ready(Ok(()))
    }

    fn rename(&self, _: RelPath, _: String) -> Fut<Result<()>> {
        ready(Ok(()))
    }

    fn trash(&self, paths: Vec<RelPath>, _: bool) -> Fut<Result<Undo>> {
        let name = paths.first().map_or_else(String::new, |p| p.name().into());
        ready(Err(Error::NoRecycleBin { name }))
    }

    fn delete_for_good(&self, _: Vec<RelPath>, _: bool) -> Fut<Result<()>> {
        ready(Ok(()))
    }

    fn undo(&self, _: Undo) -> Fut<Result<()>> {
        ready(Ok(()))
    }

    fn import(&self, _: Vec<PathBuf>, _: RelPath, _: OnConflict) -> Fut<Result<Imported>> {
        ready(Ok(Imported::Done {
            added: Vec::new(),
            skipped: Vec::new(),
        }))
    }

    fn read_text(&self, path: RelPath) -> Fut<Result<TextFile>> {
        ready(Err(Error::NotText {
            name: path.name().into(),
        }))
    }

    fn write_text(&self, _: RelPath, original: TextFile, _: String) -> Fut<Result<TextFile>> {
        ready(Ok(original))
    }
}

fn empty_document() -> Result<Document> {
    Document::parse(Format::Properties, "").map_err(|source| Error::Parse {
        file: "server.properties".to_string(),
        source,
    })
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

    fn settings(&self) -> Fut<AppSettings> {
        ready(self.settings_now())
    }

    fn save_settings(&self, settings: AppSettings) -> Fut<Result<()>> {
        self.call(Call::SaveSettings(settings.clone()));
        let held = self
            .lock()
            .held_saves
            .as_ref()
            .map(watch::Sender::subscribe);
        let Some(mut held) = held else {
            self.set_settings(settings);
            return ready(Ok(()));
        };
        let kept = self.settings.clone();
        Box::pin(async move {
            let _ = held.wait_for(|held| !*held).await;
            *kept.lock().unwrap_or_else(PoisonError::into_inner) = settings;
            Ok(())
        })
    }

    fn state(&self, id: &str) -> watch::Receiver<RunState> {
        self.with_server_mut(id, |server| server.state.subscribe())
            .unwrap_or_else(|| watch::channel(RunState::Stopped).1)
    }

    fn overview(&self, id: &str) -> Fut<watch::Receiver<Overview>> {
        let overview = self
            .with_server_mut(id, |server| server.overview.subscribe())
            .unwrap_or_else(|| watch::channel(Overview::default()).1);
        ready(overview)
    }

    fn console(&self, id: &str) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>) {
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
        ready(self.start_with(id))
    }

    fn restart(&self, id: &str) -> Fut<Result<(), StartError>> {
        self.call(Call::Restart(id.to_string()));
        ready(self.start_with(id))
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

    fn send(&self, id: &str, command: &str) -> Fut<Result<()>> {
        self.call(Call::Send(id.to_string(), command.to_string()));
        ready(Ok(()))
    }

    fn stop_all(&self, _: Duration) -> Fut<()> {
        self.call(Call::StopAll);
        ready(())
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
        ready(self.start_with(id))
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

    fn config_files(&self, _: &str) -> Fut<Vec<ConfigFile>> {
        ready(Vec::new())
    }

    fn read_config(&self, _: &str, _: &ConfigFile) -> Fut<Result<Document>> {
        ready(empty_document())
    }

    fn save_config(&self, _: &str, _: &ConfigFile, _: Vec<Change>) -> Fut<Result<Document>> {
        ready(empty_document())
    }

    fn save_config_raw(
        &self,
        _: &str,
        _: &ConfigFile,
        _: String,
        _: String,
    ) -> Fut<Result<Document>> {
        ready(empty_document())
    }

    fn files(&self, _: &str) -> Arc<dyn FilesApi> {
        Arc::new(DemoFiles)
    }

    fn update(&self, config: ServerConfig) -> Fut<Result<()>> {
        self.call(Call::Update(config.id.clone()));
        let found = self.with_server_mut(&config.id.clone(), |server| server.config = config);
        ready(found.ok_or_else(|| Error::UnknownServer(String::new())))
    }

    fn forget(&self, id: &str) -> Fut<Result<()>> {
        self.call(Call::Forget(id.to_string()));
        self.lock().servers.retain(|server| server.config.id != id);
        ready(Ok(()))
    }

    fn trash(&self, id: &str) -> Fut<Result<()>> {
        self.call(Call::Trash(id.to_string()));
        self.lock().servers.retain(|server| server.config.id != id);
        ready(Ok(()))
    }

    fn probe_java(&self, exe: PathBuf) -> Fut<Result<u32>> {
        let (major, held) = {
            let inner = self.lock();
            let held = inner
                .adding
                .held_probe
                .as_ref()
                .map(watch::Sender::subscribe);
            (inner.adding.java.unwrap_or(Some(25)), held)
        };
        let answer = major.ok_or(Error::NotJava(exe));
        Box::pin(async move {
            if let Some(mut held) = held {
                let _ = held.wait_for(|held| !*held).await;
            }
            answer
        })
    }

    fn memory_total(&self) -> Fut<u32> {
        ready(self.lock().adding.memory.unwrap_or(16384))
    }

    fn check_parent(&self, dir: PathBuf) -> Fut<ParentFolder> {
        let (set, held) = {
            let inner = self.lock();
            let held = inner
                .adding
                .held_parents
                .as_ref()
                .map(watch::Sender::subscribe);
            (inner.adding.parents.get(&dir).copied(), held)
        };
        let is = set.unwrap_or(ParentFolder {
            writable: true,
            one_drive: false,
        });
        Box::pin(async move {
            if let Some(mut held) = held {
                let _ = held.wait_for(|held| !*held).await;
            }
            is
        })
    }

    fn clean_leftovers(&self) -> Fut<()> {
        self.call(Call::CleanLeftovers);
        ready(())
    }

    fn orphans(&self) -> Fut<Vec<Orphan>> {
        self.call(Call::Orphans);
        ready(self.lock().orphans.clone())
    }

    fn kill_orphan(&self, orphan: &Orphan) -> Fut<Result<()>> {
        self.call(Call::KillOrphan(orphan.server_id.clone()));
        ready(Ok(()))
    }
}
