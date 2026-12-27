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
    config::{Change, ConfigFile, Document},
    import::{Folder, Found, ImportRequest},
    install::{InstallRequest, Step},
    java::JavaHome,
    jobs::{JobState, JobView},
    metrics::{FolderSize, Mark, MarkKind, Net, Overview, Space, Usage},
    model::{ArclightLoader, JavaChoice, JavaVendor, LaunchSpec, Server, ServerConfig, ServerKind},
    net_agent::{NetState, NoNet},
    ping::Players,
    provider::{Build, GameVersion},
    run::{ConsoleLine, Level, Orphan, RunSnapshot, RunState, StartError},
    store::{AppSettings, CloseBehavior},
};
use tokio::sync::{broadcast, oneshot, watch};

use crate::{
    backend::{Backend, FilesApi, Fut, NoAddress, ParentFolder, ServerChanges, ServerEntry},
    open::{OpenError, Place},
};

mod config;
mod files;

pub use config::ConfigCall;
pub use files::FileCall;

/// What the backend was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    CleanLeftovers,
    Orphans,
    RefreshCatalog,
    SaveSettings(AppSettings),
    Start(String, bool),
    Restart(String),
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
    ProbeJava(PathBuf),
}

struct DemoServer {
    config: ServerConfig,
    /// Where it is: a change of the folder for new servers moves none.
    dir: PathBuf,
    /// `Some(missing)` for one that cannot be read.
    broken: Option<bool>,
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
    /// Holds what is asked to watch back in the same way.
    held_overview: Option<watch::Sender<bool>>,
    /// What the settings files were asked for, by server.
    settings_calls: HashMap<String, Vec<ConfigCall>>,
    /// What the next save of a settings file answers, by server and path.
    failing_saves: HashMap<(String, String), Error>,
    /// What the next move to the Recycle Bin answers.
    trash_error: Option<Error>,
    /// What the next save of the app's settings answers.
    settings_error: Option<Error>,
    /// The version of a Java that is asked, if not 25.
    probed_java: Option<Option<u32>>,
    installed_java: Vec<(JavaVendor, u32)>,
    folder_checks: HashMap<PathBuf, ParentFolder>,
    /// Holds the answers to saves of settings files back.
    held_config: Option<watch::Sender<bool>>,
    /// The same for reads of them, which answer what the file held when asked.
    held_reads: VecDeque<watch::Sender<bool>>,
    held_probes: Option<watch::Sender<bool>>,
    held_trash: Option<watch::Sender<bool>>,
    /// Holds the checks of one folder back.
    held_checks: HashMap<PathBuf, watch::Sender<bool>>,
    /// The folders that were checked, in the order they were asked.
    checked_folders: Vec<PathBuf>,
}

pub struct DemoBackend {
    inner: Arc<Mutex<Inner>>,
    settings: Arc<Mutex<AppSettings>>,
    jobs: watch::Sender<Vec<JobView>>,
    catalog: watch::Sender<u64>,
    /// The folders of the servers.
    trees: files::Shared,
}

fn ready<T: Send + 'static>(value: T) -> Fut<T> {
    Box::pin(std::future::ready(value))
}

/// `value`, once `gate` says `false` if there is one.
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
            trees: files::Shared::default(),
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
        self.with_server_mut(id, |server| {
            if matches!(state, RunState::Stopped | RunState::Crashed { .. }) {
                server.run = None;
            } else if server.run.is_none() {
                server.runs += 1;
                server.run = Some(server.runs);
            }
            server.state.send_replace(RunSnapshot {
                state,
                run: server.run,
            });
        });
    }

    /// The server has another process, of which no state has told yet.
    pub fn begin_run(&self, id: &str) {
        self.with_server_mut(id, |server| {
            server.runs += 1;
            server.run = Some(server.runs);
        });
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

    /// Lets the reads of the oldest [`DemoBackend::hold_config_reads`] answer.
    pub fn release_config_reads(&self) {
        if let Some(held) = self.lock().held_reads.pop_front() {
            held.send_replace(false);
        }
    }

    pub fn hold_probes(&self) {
        self.lock().held_probes = Some(watch::Sender::new(true));
    }

    pub fn release_probes(&self) {
        if let Some(held) = self.lock().held_probes.take() {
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

    /// Makes checks of the folder `dir` wait for [`DemoBackend::release_check`].
    pub fn hold_check(&self, dir: impl Into<PathBuf>) {
        let held = watch::Sender::new(true);
        self.lock().held_checks.insert(dir.into(), held);
    }

    pub fn release_check(&self, dir: impl Into<PathBuf>) {
        if let Some(held) = self.lock().held_checks.remove(&dir.into()) {
            held.send_replace(false);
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
                .wait_for(|snapshot| {
                    matches!(snapshot.state, RunState::Stopped | RunState::Crashed { .. })
                })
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
        demo
    }

    /// The mockup without any server or job.
    pub fn empty_mockup() -> DemoBackend {
        let demo = DemoBackend::new();
        demo.lock().auto = true;
        demo
    }

    /// The mockup with its first server turned off a quarter of an hour ago.
    pub fn stopped_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.push_line("oak", Level::Info, "월드 저장 중");
        demo.push_line("oak", Level::Info, "서버를 껐습니다");
        demo.set_state("oak", RunState::Stopped);
        demo.set_overview("oak", ended(mockup_overview(), 14));
        demo
    }

    /// The mockup with its first server gone by itself some minutes ago, and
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
            minutes_ago: 6,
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
        for usage in overview
            .usage
            .iter_mut()
            .chain(overview.history.iter_mut().flatten())
        {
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

/// How a server looks that ended `minutes_ago`: nothing since then, and no one
/// there.
fn ended(mut overview: Overview, minutes_ago: usize) -> Overview {
    overview.usage = None;
    overview.players = Players::default();
    overview.net = NetState::Waiting;
    let gone = overview.history.len() - minutes_ago;
    overview.history[gone..].fill(None);
    overview
}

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
        run: None,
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
                world: 1946 * MIB,
                server: 310 * MIB,
                content: 120 * MIB,
                logs: 85 * MIB,
                other: 0,
            },
            drive_free: Some(212 * 1024 * MIB),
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
                up: 1_800 * MB,
                down: 240 * MB,
            },
            complete: true,
        },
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

    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot> {
        self.with_server_mut(id, |server| server.state.subscribe())
            .unwrap_or_else(|| watch::channel(RunSnapshot::STOPPED).1)
    }

    fn overview(&self, id: &str) -> Fut<watch::Receiver<Overview>> {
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
        if self.lock().hold_starts {
            return Box::pin(std::future::pending());
        }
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

    fn stop_all(&self, _: Duration) -> Fut<()> {
        self.call(Call::StopAll);
        ready(())
    }

    fn versions(&self, _: ServerKind, _: Option<ArclightLoader>) -> Cached<GameVersion> {
        Cached {
            items: vec![GameVersion {
                id: "26.4.1".to_string(),
                stable: true,
            }],
            fetched_at: SystemTime::now(),
        }
    }

    fn builds(&self, _: ServerKind, _: Option<ArclightLoader>, _: &str) -> Option<Cached<Build>> {
        None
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
        ready(Ok(()))
    }

    fn refresh_catalog(&self) {
        self.call(Call::RefreshCatalog);
    }

    fn inspect_folder(&self, dir: PathBuf) -> Fut<Result<Folder>> {
        self.call(Call::InspectFolder(dir));
        ready(Ok(Folder::Server(Found {
            kind: None,
            loader: None,
            game: None,
            build: None,
            java_major: None,
            launch: Vec::new(),
            eula_accepted: false,
        })))
    }

    fn relist(&self, dir: PathBuf) -> Fut<Result<Server>> {
        self.call(Call::Relist(dir.clone()));
        ready(Err(Error::NotAServer(dir)))
    }

    fn import(&self, request: ImportRequest) -> u64 {
        self.call(Call::Import(request.name.clone()));
        self.add_job(&request.name)
    }

    fn install(&self, request: InstallRequest) -> u64 {
        self.call(Call::Install(request.name.clone()));
        self.add_job(&request.name)
    }

    fn jobs(&self) -> watch::Receiver<Vec<JobView>> {
        self.jobs.subscribe()
    }

    fn job_output(&self, _: u64) -> Vec<String> {
        Vec::new()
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

    fn retry_job(&self, id: u64) {
        self.call(Call::RetryJob(id));
        let title = self
            .jobs
            .borrow()
            .iter()
            .find(|job| job.id == id)
            .map(|job| job.title.clone());
        if let (true, Some(title)) = (self.lock().auto, title) {
            self.add_job(&title);
        }
    }

    fn clear_finished_jobs(&self) {
        self.call(Call::ClearFinishedJobs);
        self.jobs
            .send_modify(|jobs| jobs.retain(|job| matches!(job.state, JobState::Active)));
    }

    fn config_files(&self, id: &str) -> Fut<Vec<ConfigFile>> {
        ready(self.settings_files(id))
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
        let probed = self.probe();
        let gate = self
            .lock()
            .held_probes
            .as_ref()
            .map(watch::Sender::subscribe);
        past(gate, probed)
    }

    fn installed_java(&self, vendor: JavaVendor, major: u32) -> Fut<Option<JavaHome>> {
        ready(self.installed(vendor, major))
    }

    fn memory_total(&self) -> Fut<u32> {
        ready(16384)
    }

    fn check_parent(&self, dir: PathBuf) -> Fut<ParentFolder> {
        let fine = ParentFolder {
            writable: true,
            one_drive: false,
        };
        let mut inner = self.lock();
        inner.checked_folders.push(dir.clone());
        let is = inner.folder_checks.get(&dir).copied().unwrap_or(fine);
        let gate = inner.held_checks.get(&dir).map(watch::Sender::subscribe);
        past(gate, is)
    }

    fn open_logs(&self) -> Fut<std::result::Result<(), OpenError>> {
        self.call(Call::OpenLogs);
        ready(self.lock().open_error.take().map_or(Ok(()), Err))
    }

    fn address(&self, _: &str) -> Fut<std::result::Result<String, NoAddress>> {
        let inner = self.lock();
        let address = inner.address.clone();
        let gate = inner.held_address.as_ref().map(watch::Sender::subscribe);
        past(
            gate,
            address.unwrap_or_else(|| Ok("192.168.0.12:25565".to_string())),
        )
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

    fn kill_orphan(&self, orphan: &Orphan) -> Fut<Result<()>> {
        self.call(Call::KillOrphan(orphan.server_id.clone()));
        ready(Ok(()))
    }
}
