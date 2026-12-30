//! Installs and runs real servers of every kind, which are downloaded for that:
//!
//!     MCSM_ACCEPT_EULA=yes cargo test -p mcsm-core --release --test live -- --ignored --test-threads=2
//!
//! Whoever sets `MCSM_ACCEPT_EULA=yes` accepts the Minecraft EULA
//! (<https://aka.ms/MinecraftEULA>) for these servers. Without it every test fails.
//!
//! The servers listen on 127.0.0.1 only and are removed with all that was
//! downloaded. With `MCSM_LIVE_DIR` set to a folder everything is made there: the
//! Java stays for the next run, `results` holds what was measured and printed, and
//! the servers of a test that failed stay to be looked at.
//!
//! BuildTools, which makes Spigot, also writes to `.m2` in the user's folder.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use mcsm_core::catalog::Catalog;
use mcsm_core::config::{self, ConfigFile, Format, Value, discover};
use mcsm_core::content::modrinth::Modrinth;
use mcsm_core::http::{Fetch, Http};
use mcsm_core::import::{Folder, inspect};
use mcsm_core::install::{InstallRequest, Progress, install};
use mcsm_core::java::{JavaNeed, JavaStore, probe};
use mcsm_core::jobs::Jobs;
use mcsm_core::model::{
    ArclightLoader, JavaChoice, JavaVendor, LaunchSpec, Server, ServerConfig, ServerKind,
};
use mcsm_core::net_agent::NetState;
use mcsm_core::paths::Paths;
use mcsm_core::ping::ping;
use mcsm_core::plans::PlanStore;
use mcsm_core::provider::{default_build, provider};
use mcsm_core::run::{Level, Options, Problem, RunState, StartError, Supervisor};
use mcsm_core::store::{Listed, Store};
use mcsm_core::{CoreCtx, Error};
use tempfile::TempDir;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::unbounded_channel;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::IsProcessInJob;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};

/// The trials of backups and schedules.
#[path = "live/stage2.rs"]
mod stage2;

/// The trials of kept cores, the change of a core and the copy of a server.
#[path = "live/stage25.rs"]
mod stage25;

/// The trials of players and the connection from outside.
#[path = "live/stage4.rs"]
mod stage4;

/// The trials of mods, plugins, data packs and modpacks.
#[path = "live/stage3.rs"]
mod stage3;

/// How long a server may take to get ready, which can include making a world.
const START_LIMIT: Duration = Duration::from_secs(5 * 60);
const STOP_LIMIT: Duration = Duration::from_secs(2 * 60);
/// How much memory of the PC, in MB, has to be free before a server is started, and
/// how long that is waited for: others work on this PC too.
const FREE_MEMORY: u64 = 3584;
const MEMORY_LIMIT: Duration = Duration::from_secs(5 * 60);
/// How long everything else that has to happen is waited for.
const PATIENCE: Duration = Duration::from_secs(45);
/// How many pings are counted. They are so many that the core's own, one every two
/// seconds, do not come near them within `PATIENCE`.
const BURST: u32 = 500;
/// How long the client of the tests waits for a server that does not go on.
const CLIENT_LIMIT: Duration = Duration::from_secs(10);
/// The ports of the servers.
const PORTS: std::ops::Range<u16> = 26_000..30_000;
const POLL: Duration = Duration::from_millis(100);
/// How many entries a server from 1.14 on has to list before its first start.
const ENOUGH: usize = 40;

const MOTD: &str = "참나무 마을";
const OWN_ENTRY: (&str, &str) = ("mcsm-own-entry", "stays as it is");
const OWN_NOTE: &str = "# a note of the user";
const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

fn accepted() {
    let yes = std::env::var("MCSM_ACCEPT_EULA").is_ok_and(|value| value == "yes");
    assert!(
        yes,
        "these tests run Minecraft servers: set MCSM_ACCEPT_EULA=yes if you accept \
         https://aka.ms/MinecraftEULA"
    );
}

// ---- Where everything is

/// What all tests of this run share. The last one to let go removes it.
struct Common {
    dir: PathBuf,
    /// `None` if the user chose the folder.
    _own: Option<TempDir>,
    java_dir: PathBuf,
    /// One for all: two would get in each other's way.
    java: Arc<JavaStore>,
}

impl Common {
    fn get() -> Arc<Common> {
        static SHARED: Mutex<Weak<Common>> = Mutex::new(Weak::new());
        let mut shared = SHARED.lock().unwrap();
        if let Some(common) = shared.upgrade() {
            return common;
        }
        let chosen = std::env::var_os("MCSM_LIVE_DIR").map(PathBuf::from);
        let own = chosen.is_none().then(|| tempfile::tempdir().unwrap());
        let dir = chosen.unwrap_or_else(|| own.as_ref().unwrap().path().to_path_buf());
        let dir = std::path::absolute(dir).unwrap();
        std::fs::create_dir_all(dir.join("results")).unwrap();
        let java_dir = dir.join("자바 모음");
        let mut paths = Paths::with_roots(&dir, &dir);
        paths.java = java_dir.clone();
        let common = Arc::new(Common {
            java: Arc::new(JavaStore::new(&paths)),
            java_dir,
            dir,
            _own: own,
        });
        *shared = Arc::downgrade(&common);
        common
    }
}

/// A port no program uses. Never 25565, and not one Windows picks.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    // The number of a process is a multiple of four.
    let first = (std::process::id() / 4 % 400 * 10) as u16;
    loop {
        let next = first + NEXT.fetch_add(1, Ordering::SeqCst);
        let port = PORTS.start + next % PORTS.len() as u16;
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return port;
        }
    }
}

/// One app with a data folder of its own.
struct World {
    name: String,
    root: PathBuf,
    ctx: CoreCtx,
    supervisor: Arc<Supervisor>,
    /// Whether a Vanilla server was asked for to list the settings of another.
    vanilla_asked: Arc<AtomicBool>,
    common: Arc<Common>,
    /// The processes and the ports there were, none of which may be left.
    used: Mutex<(BTreeSet<u32>, BTreeSet<u16>)>,
}

impl World {
    /// The app whose folders are below `root`. Its user has a name with a space
    /// and Korean letters, unless it is `plain`.
    fn open(name: &str, root: PathBuf, plain: bool) -> World {
        World::open_sharing(name, root, plain, None)
    }

    /// `open`, with a cache of its own if none is given: that is where cores are
    /// kept.
    fn open_sharing(name: &str, root: PathBuf, plain: bool, cache: Option<PathBuf>) -> World {
        World::open_asking(name, root, plain, cache, None)
    }

    /// `open_sharing` for an app that asks Modrinth through `ask`. Without one
    /// it cannot reach Modrinth at all.
    fn open_asking(
        name: &str,
        root: PathBuf,
        plain: bool,
        cache: Option<PathBuf>,
        ask: Option<Arc<dyn Fetch>>,
    ) -> World {
        let common = Common::get();
        let local = root.join(if plain { "data" } else { "내 자료" });
        let mut paths = Paths::with_roots(&root.join("우리 집"), &local);
        paths.java = common.java_dir.clone();
        if let Some(cache) = cache {
            paths.cache = cache;
        }
        let shared = root.join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let http = Arc::new(Http::new(&paths).unwrap());
        let vanilla_asked = Arc::new(AtomicBool::new(false));
        let asked = vanilla_asked.clone();
        let jobs = Jobs::new().with_providers(move |kind, loader| {
            asked.fetch_or(kind == ServerKind::Vanilla, Ordering::SeqCst);
            provider(kind, loader)
        });
        let store = Arc::new(Store::open(&paths).unwrap());
        let modrinth = match ask {
            Some(ask) => Modrinth::new(ask),
            None => Modrinth::at(http.clone(), "http://127.0.0.1:1".into()),
        };
        let ctx = CoreCtx {
            contents: mcsm_core::content::Contents::new(
                &paths,
                store.clone(),
                http.clone(),
                modrinth,
            ),
            store,
            java: common.java.clone(),
            catalog: Catalog::open(&paths, http.clone()),
            jobs: Arc::new(jobs),
            layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: mcsm_core::cores::Cores::open(&paths),
            reach: mcsm_core::reach::Reach::open(&paths),
            http,
            paths,
        };
        let options = Options {
            // Not the one all users of this PC share.
            program_data: Some(shared),
            look_interval: Duration::from_secs(2),
            ..Options::default()
        };
        World {
            name: name.to_string(),
            root,
            supervisor: Supervisor::with_options(ctx.clone(), options),
            ctx,
            vanilla_asked,
            common,
            used: Mutex::default(),
        }
    }

    fn result(&self, kind: &str) -> PathBuf {
        let results = self.common.dir.join("results");
        results.join(format!("{}{kind}.txt", self.name))
    }

    fn note(&self, text: impl AsRef<str>) {
        note(&self.common, &self.name, text.as_ref());
    }

    async fn install(&self, order: Order) -> Installed {
        let Order {
            kind,
            loader,
            game,
            name,
            parent_dir,
            memory_mb,
        } = order;
        accepted();
        room().await;
        let source = provider(kind, loader);
        let http = self.ctx.http.as_ref();
        let builds = source.builds(http, &game).await.unwrap();
        let build = default_build(&builds).clone();
        self.note(format!(
            "{kind:?} {loader:?} {game} build {} ({:?})",
            build.id, build.channel
        ));

        let (tx, mut rx) = unbounded_channel();
        let log = self.result("-install");
        let watching = tokio::spawn(async move {
            let mut log = std::fs::File::create(log).unwrap();
            let (mut steps, mut warnings) = (Vec::new(), Vec::new());
            while let Some(progress) = rx.recv().await {
                match progress {
                    Progress::Step(step) => {
                        writeln!(log, "== {step:?}").unwrap();
                        steps.push((step, Instant::now()));
                    }
                    Progress::Log(line) => writeln!(log, "{line}").unwrap(),
                    Progress::Warning(warning) => warnings.push(warning),
                    Progress::Bytes { .. } => {}
                }
            }
            steps.push((mcsm_core::install::Step::Finish, Instant::now()));
            (steps, warnings)
        });
        let request = InstallRequest {
            name,
            kind,
            loader,
            game: game.clone(),
            build: None,
            memory_mb,
            java: JavaChoice::Auto,
            parent_dir,
            eula_accepted: true,
        };
        let start = Instant::now();
        let server = install(&self.ctx, request, tx, CancellationToken::new()).await;
        let took = start.elapsed();
        let (steps, warnings) = watching.await.unwrap();
        let server = server.unwrap_or_else(|error| panic!("not installed: {error:?}"));
        let steps: Vec<String> = steps
            .windows(2)
            .map(|pair| format!("{:?} {}", pair[0].0, seconds(pair[1].1 - pair[0].1)))
            .collect();
        self.note(format!(
            "installed in {} ({})",
            seconds(took),
            steps.join(", ")
        ));
        self.note(format!("warnings {warnings:?}"));
        self.note(format!("launch {:?}", server.config.launch));
        assert_eq!(server.config.build, build.id);
        assert!(
            !self
                .root
                .join("우리 집/MinecraftServers/.installing")
                .exists()
        );

        let source = match (
            server.config.settings_ready,
            self.vanilla_asked.load(Ordering::SeqCst),
        ) {
            (true, false) => "Own",
            (true, true) => "VanillaCopy",
            (false, _) => "NotYet",
        };
        let entries = properties(&server.dir).len();
        self.note(format!(
            "settings {source}, {entries} entries before the first start"
        ));
        Installed {
            server,
            source,
            entries,
            mute: None,
        }
    }

    /// Has the server listen on this PC only, at a port of its own, which it keeps.
    /// Comes before everything that may start it.
    fn keep_local(&self, id: &str) -> SocketAddr {
        let servers = self.ctx.store.servers().into_iter();
        let mut servers = servers.filter_map(|listed| match listed {
            Listed::Ok(server) if server.config.id == id => Some(server),
            _ => None,
        });
        let Server { dir, config } = servers.next().unwrap();
        let (port, _) = self.supervisor.listening(id).unwrap();
        let port = if PORTS.contains(&port) {
            port
        } else {
            free_port()
        };
        let changes = [
            entry("server-ip", Value::Text("127.0.0.1".to_string())),
            entry("server-port", Value::Int(port.into())),
        ];
        config::save(&dir, &properties_file(&dir, config.kind), &changes).unwrap();
        self.used.lock().unwrap().1.insert(port);
        let told = self.supervisor.listening(id).unwrap();
        assert_eq!(told, (port, Some(Ipv4Addr::LOCALHOST.into())));
        (Ipv4Addr::LOCALHOST, port).into()
    }

    /// Starts a server and waits until it is ready.
    async fn start(&self, id: &str) -> Duration {
        room().await;
        self.keep_local(id);
        let start = Instant::now();
        let started = tokio::time::timeout(START_LIMIT, self.supervisor.start(id, false));
        started.await.expect("it is not started in time").unwrap();
        self.until_running(id).await;
        start.elapsed()
    }

    /// The same for one that runs.
    async fn restart(&self, id: &str) -> Duration {
        self.keep_local(id);
        // The core looks for itself whether there is memory once the old process is gone.
        let start = Instant::now();
        let started = tokio::time::timeout(START_LIMIT, self.supervisor.restart(id));
        started.await.expect("it is not started in time").unwrap();
        self.until_running(id).await;
        start.elapsed()
    }

    /// Has a start refused, from which nothing could be reached either if it was not.
    async fn refused(&self, id: &str) -> StartError {
        self.keep_local(id);
        self.supervisor.start(id, false).await.unwrap_err()
    }

    async fn until_running(&self, id: &str) {
        let mut state = self.supervisor.state(id);
        let done = |state: &RunState| !matches!(state, RunState::Starting { .. });
        let reached = tokio::time::timeout(START_LIMIT, state.wait_for(|now| done(&now.state)));
        let reached = match reached.await {
            Ok(found) => found.unwrap().state.clone(),
            Err(_) => panic!("not ready in time:\n{}", self.tail(id)),
        };
        assert!(
            matches!(reached, RunState::Running { .. }),
            "{reached:?}:\n{}",
            self.tail(id)
        );
        self.used.lock().unwrap().0.insert(self.pid(id));
    }

    /// Stops a server, which has to end by itself and with code 0.
    async fn stop(&self, id: &str) -> Duration {
        let start = Instant::now();
        let stopped = tokio::time::timeout(STOP_LIMIT, self.supervisor.stop(id)).await;
        let tail = || self.tail(id);
        assert!(stopped.is_ok(), "it does not stop:\n{}", tail());
        let state = self.supervisor.state(id).borrow().state.clone();
        // Told to stop, anything but code 0 would be a crash.
        assert_eq!(state, RunState::Stopped, "{}", tail());
        start.elapsed()
    }

    /// The last lines of its console.
    fn tail(&self, id: &str) -> String {
        let (lines, _) = self.supervisor.console(id);
        let from = lines.len().saturating_sub(60);
        let lines = lines[from..].iter().map(|line| line.text.as_str());
        lines.collect::<Vec<_>>().join("\n")
    }

    fn keep_console(&self, id: &str) {
        let (lines, _) = self.supervisor.console(id);
        let lines = lines
            .iter()
            .map(|line| format!("{:?} {}\n", line.level, line.text));
        std::fs::write(self.result("-console"), lines.collect::<String>()).unwrap();
    }

    /// Types a command and waits for the server to print a line that ends so.
    async fn prints(&self, id: &str, command: &str, end: &str) -> String {
        let (before, _) = self.supervisor.console(id);
        let last = before.last().map_or(0, |line| line.seq);
        self.supervisor.send(id, command).unwrap();
        let start = Instant::now();
        loop {
            let (lines, _) = self.supervisor.console(id);
            let found = lines.into_iter().find(|line| {
                let text = line.text.replace("§r", "");
                line.seq > last && line.level != Level::Input && text.ends_with(end)
            });
            if let Some(line) = found {
                return line.text;
            }
            let late = start.elapsed() > PATIENCE;
            assert!(!late, "no line ends with {end:?}:\n{}", self.tail(id));
            tokio::time::sleep(POLL).await;
        }
    }

    /// The process `run.json` names for a server.
    fn pid(&self, id: &str) -> u32 {
        let records = std::fs::read(self.ctx.paths.state.join("run.json")).unwrap();
        let records: serde_json::Value = serde_json::from_slice(&records).unwrap();
        let records = records.as_array().unwrap();
        let record = records.iter().find(|record| record["server_id"] == id);
        record.unwrap()["pid"].as_u64().unwrap() as u32
    }

    /// What the server uses, once it was looked at after now.
    async fn memory(&self, id: &str) -> u32 {
        let mut overview = self.supervisor.overview(id);
        let used = async {
            loop {
                overview.changed().await.unwrap();
                if let Some(usage) = overview.borrow_and_update().usage {
                    return usage.memory_mb;
                }
            }
        };
        tokio::time::timeout(PATIENCE, used).await.unwrap()
    }

    /// Whether what the agent counts holds what a client sees.
    async fn counts_pings(&self, id: &str, address: SocketAddr) {
        let mut overview = self.supervisor.overview(id);
        let last = overview.clone();
        let measuring = |net: &NetState| match net {
            NetState::Measuring {
                total, complete, ..
            } => Some((*total, *complete)),
            _ => None,
        };
        let first = tokio::time::timeout(
            PATIENCE,
            overview.wait_for(|now| measuring(&now.net).is_some()),
        );
        let (before, _) = match first.await {
            Ok(found) => measuring(&found.unwrap().net).unwrap(),
            Err(_) => panic!("nothing counts: {:?}", last.borrow().net),
        };
        let (mut sent, mut received) = (0, 0);
        for _ in 0..BURST {
            let status = status(address).await;
            sent += status.sent;
            received += status.received;
        }
        let enough = |net: &NetState| {
            measuring(net).is_some_and(|(total, _)| {
                total.up >= before.up + received && total.down >= before.down + sent
            })
        };
        let counted = tokio::time::timeout(PATIENCE, overview.wait_for(|now| enough(&now.net)));
        let (after, complete) = match counted.await {
            Ok(found) => measuring(&found.unwrap().net).unwrap(),
            Err(_) => panic!("{BURST} pings are not counted: {:?}", last.borrow().net),
        };
        self.note(format!(
            "network: {BURST} pings, {received} bytes from and {sent} to the server; counted {} up, {} \
             down (with the core's own pings), complete {complete}",
            after.up - before.up,
            after.down - before.down,
        ));
        assert!(complete);
    }

    /// Notes which processes a server has. They have to listen at its address, none may
    /// be reached from outside, and none has a window. Gives its own.
    fn look_at_processes(&self, id: &str, address: SocketAddr) -> u32 {
        let pid = self.pid(id);
        let below = descendants(pid);
        self.note(format!(
            "process {pid} of {}, below it {below:?}",
            image(pid).display()
        ));
        let mut all: BTreeSet<u32> = below.iter().map(|(pid, _)| *pid).collect();
        all.insert(pid);
        let found = listeners(&all);
        self.note(format!("listens at {found:?}"));
        assert!(found.iter().any(|(at, _)| *at == address.to_string()));
        for (at, _) in &found {
            assert!(at.starts_with("127.0.0.1:"), "{at}");
        }
        assert_eq!(windows(&all), 0, "it has a window");
        pid
    }

    /// Ends what is left of a test, however it went, and gives what could not be.
    async fn clean_up(&self) -> Vec<String> {
        let mut left = Vec::new();
        let limit = Duration::from_secs(90);
        if tokio::time::timeout(limit, self.supervisor.stop_all())
            .await
            .is_err()
        {
            for id in self.supervisor.running() {
                self.note(format!("had to be ended: {id}"));
                let _ = self.supervisor.kill(&id);
            }
            let ended = tokio::time::timeout(limit, self.supervisor.stop_all()).await;
            if ended.is_err() {
                left.push(format!("servers {:?}", self.supervisor.running()));
            }
        }
        for orphan in self.supervisor.orphans() {
            self.note(format!("had to be ended: {orphan:?}"));
            if let Err(error) = self.supervisor.kill_orphan(&orphan) {
                left.push(format!("{orphan:?}: {error}"));
            }
        }
        let (pids, ports) = self.used.lock().unwrap().clone();
        for (pid, _, name) in processes() {
            // Its number may be another program's by now.
            if pids.contains(&pid) && name == "java.exe" {
                left.push(format!("process {pid}"));
            }
        }
        for port in ports {
            if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err() {
                left.push(format!("port {port}"));
            }
        }
        left
    }
}

fn note(common: &Common, name: &str, text: &str) {
    println!("[{name}] {text}");
    let file = common.dir.join("results").join(format!("{name}.txt"));
    let mut file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(file)
        .unwrap();
    writeln!(file, "{text}").unwrap();
}

/// Runs a test in a world of its own. Whatever becomes of it, its servers end.
async fn live<F>(name: &str, plain: bool, body: impl FnOnce(Arc<World>) -> F)
where
    F: Future<Output = ()> + Send + 'static,
{
    live_sharing(name, plain, None, body).await;
}

/// `live` with a cache that is not the world's own.
async fn live_sharing<F>(
    name: &str,
    plain: bool,
    cache: Option<PathBuf>,
    body: impl FnOnce(Arc<World>) -> F,
) where
    F: Future<Output = ()> + Send + 'static,
{
    live_asking(name, plain, cache, None, body).await;
}

/// `live_sharing` for an app that asks Modrinth through `ask`.
async fn live_asking<F>(
    name: &str,
    plain: bool,
    cache: Option<PathBuf>,
    ask: Option<Arc<dyn Fetch>>,
    body: impl FnOnce(Arc<World>) -> F,
) where
    F: Future<Output = ()> + Send + 'static,
{
    accepted();
    // However many threads the tests have.
    static TWO: Semaphore = Semaphore::const_new(2);
    let _one = TWO.acquire().await.unwrap();
    let common = Common::get();
    let root = common.dir.join(name);
    let _ = std::fs::remove_file(common.dir.join("results").join(format!("{name}.txt")));
    assert!(!root.exists(), "{} is left", root.display());
    let world = Arc::new(World::open_asking(name, root.clone(), plain, cache, ask));
    let ended = tokio::spawn(body(world.clone())).await;
    let left = world.clean_up().await;
    drop(world);
    if !left.is_empty() {
        note(&common, name, &format!("FAILED, and still there: {left:?}"));
        panic!("still there: {left:?}, after {ended:?}");
    }
    if let Err(error) = ended {
        note(&common, name, "FAILED");
        std::panic::resume_unwind(error.into_panic());
    }
    let start = Instant::now();
    while let Err(error) = std::fs::remove_dir_all(&root) {
        assert!(start.elapsed() < PATIENCE, "{error}");
        tokio::time::sleep(POLL).await;
    }
    note(&common, name, "PASSED");
}

struct Order {
    kind: ServerKind,
    loader: Option<ArclightLoader>,
    game: String,
    name: String,
    parent_dir: Option<PathBuf>,
    memory_mb: u32,
}

struct Installed {
    server: Server,
    source: &'static str,
    entries: usize,
    /// Its answer to a ping, if that lacks the text it was given.
    mute: Option<String>,
}

/// The newest finished game version that has a build.
async fn newest(http: &Http, kind: ServerKind, loader: Option<ArclightLoader>) -> String {
    let provider = provider(kind, loader);
    let versions = provider.versions(http).await.unwrap();
    for version in versions.into_iter().filter(|version| version.stable) {
        if provider.builds(http, &version.id).await.is_ok() {
            return version.id;
        }
    }
    panic!("no version of {kind:?}");
}

/// The Java Mojang names for a version. Read here anew, not by the core.
async fn java_of(http: &Http, game: &str) -> u64 {
    let read = async |url: &str| -> serde_json::Value {
        serde_json::from_slice(&http.get(url).await.unwrap()).unwrap()
    };
    let list = read(MANIFEST).await;
    let versions = list["versions"].as_array().unwrap();
    let version = versions.iter().find(|version| version["id"] == game);
    let file = read(version.unwrap()["url"].as_str().unwrap()).await;
    file["javaVersion"]["majorVersion"].as_u64().unwrap()
}

// ---- What the files say

fn entry(key: &str, value: Value) -> (Vec<String>, Value) {
    (vec![key.to_string()], value)
}

fn properties_file(dir: &Path, kind: ServerKind) -> ConfigFile {
    let files = discover(dir, kind);
    let found = files.into_iter().find(|f| f.path == "server.properties");
    found.unwrap()
}

/// What `server.properties` holds.
fn properties(dir: &Path) -> BTreeMap<String, Value> {
    let document = config::read(dir, &properties_file(dir, ServerKind::Vanilla)).unwrap();
    let entries = document.entries().into_iter();
    entries
        .map(|entry| (entry.path.join("."), entry.value))
        .collect()
}

/// The files that look like settings, without those of the world and the program.
fn settings_files(dir: &Path) -> BTreeSet<String> {
    const SKIPPED: [&str; 9] = [
        "libraries",
        "versions",
        "logs",
        "cache",
        "world",
        "world_nether",
        "world_the_end",
        "bundler",
        "crash-reports",
    ];
    const ENDS: [&str; 7] = ["properties", "yml", "yaml", "toml", "json", "conf", "txt"];
    let mut found = BTreeSet::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(folder) = open.pop() {
        for item in std::fs::read_dir(folder).unwrap().flatten() {
            let path = item.path();
            let name = path.strip_prefix(dir).unwrap().to_string_lossy();
            let name = name.replace('\\', "/");
            if path.is_dir() {
                if !SKIPPED.contains(&name.as_str()) && !name.starts_with('.') {
                    open.push(path);
                }
            } else if ENDS.iter().any(|end| name.ends_with(&format!(".{end}"))) {
                found.insert(name);
            }
        }
    }
    found
}

/// Reads every settings file as the settings page does, and turns one switch in it
/// there and back, which has to leave the rest as it was.
fn try_settings_files(world: &World, server: &Server) {
    for file in discover(&server.dir, server.config.kind) {
        let path = server.dir.join(&file.path);
        let before = std::fs::read(&path).unwrap();
        let document = config::read(&server.dir, &file)
            .unwrap_or_else(|error| panic!("{} cannot be read: {error}", file.path));
        let entries = document.entries();
        let switch = entries.iter().find_map(|entry| match entry.value {
            Value::Bool(on) => Some((entry.path.clone(), on)),
            _ => None,
        });
        world.note(format!(
            "file {}: {} entries, {} with help",
            file.path,
            entries.len(),
            entries.iter().filter(|entry| entry.help.is_some()).count()
        ));
        let Some((key, on)) = switch.filter(|_| file.format != Format::Raw) else {
            continue;
        };
        for value in [!on, on] {
            config::save(&server.dir, &file, &[(key.clone(), Value::Bool(value))]).unwrap();
            let now = std::fs::read(&path).unwrap();
            let differ = differing_lines(&before, &now);
            assert_eq!(differ, usize::from(value != on), "{} {key:?}", file.path);
        }
        assert!(std::fs::read(&path).unwrap() == before, "{}", file.path);
    }
}

/// How many lines are not the same. All of them if there are more or fewer.
fn differing_lines(before: &[u8], after: &[u8]) -> usize {
    let [before, after] = [before, after].map(|text| text.split(|byte| *byte == b'\n'));
    let [before, after]: [Vec<&[u8]>; 2] = [before.collect(), after.collect()];
    if before.len() != after.len() {
        return usize::MAX;
    }
    before.iter().zip(&after).filter(|(a, b)| a != b).count()
}

// ---- The client of the tests

struct Status {
    motd: String,
    /// The start of the whole answer.
    raw: String,
    sent: u64,
    received: u64,
}

fn number(mut value: u32, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn packet(body: &[u8]) -> Vec<u8> {
    let mut packet = Vec::new();
    number(body.len() as u32, &mut packet);
    packet.extend(body);
    packet
}

/// Says hello. `next` is 1 to ask for the status and 2 to log in.
fn hello(address: SocketAddr, protocol: u32, next: u8) -> Vec<u8> {
    let host = address.ip().to_string();
    let mut body = vec![0];
    number(protocol, &mut body);
    number(host.len() as u32, &mut body);
    body.extend(host.as_bytes());
    body.extend(address.port().to_be_bytes());
    body.push(next);
    packet(&body)
}

/// Asks a server for its status, and counts the bytes of it. The core's own ping
/// does not give the text.
///
/// A server says that it is done a moment before it answers, so this tries again.
async fn status(address: SocketAddr) -> Status {
    // It says that it is ready some ticks before its answer names the players.
    let start = Instant::now();
    while ping(address).await.is_err() && start.elapsed() < PATIENCE {
        tokio::time::sleep(POLL).await;
    }
    let start = Instant::now();
    loop {
        match ask_status(address).await {
            Ok(status) => return status,
            Err(error) => assert!(start.elapsed() < PATIENCE, "no answer: {error}"),
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn ask_status(address: SocketAddr) -> std::io::Result<Status> {
    let asked = tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect_timeout(&address, CLIENT_LIMIT)?;
        stream.set_read_timeout(Some(CLIENT_LIMIT))?;
        let mut request = hello(address, 0, 1);
        request.extend(packet(&[0]));
        stream.write_all(&request)?;
        let mut received = 0;
        let mut next = |stream: &mut TcpStream| -> std::io::Result<u32> {
            let mut value = 0;
            for shift in (0..35).step_by(7) {
                let mut byte = [0];
                stream.read_exact(&mut byte)?;
                received += 1;
                value |= u32::from(byte[0] & 0x7f) << shift;
                if byte[0] & 0x80 == 0 {
                    break;
                }
            }
            Ok(value)
        };
        next(&mut stream)?;
        assert_eq!(next(&mut stream)?, 0);
        let length = next(&mut stream)?;
        let mut text = vec![0; length as usize];
        stream.read_exact(&mut text)?;
        received += u64::from(length);
        let answer: serde_json::Value = serde_json::from_slice(&text)?;
        Ok(Status {
            motd: plain(&answer["description"]),
            raw: answer.to_string().chars().take(600).collect(),
            sent: request.len() as u64,
            received,
        })
    });
    asked.await.unwrap()
}

/// The text of a server as it tells it to a client older than 1.7, which every
/// version still does.
async fn old_motd(address: SocketAddr) -> String {
    let asked = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
        let mut stream = TcpStream::connect_timeout(&address, CLIENT_LIMIT)?;
        stream.set_read_timeout(Some(CLIENT_LIMIT))?;
        stream.write_all(&[0xfe, 1])?;
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer)?;
        // A byte and the length come first.
        let (units, _) = answer.get(3..).unwrap_or_default().as_chunks::<2>();
        let units: Vec<u16> = units.iter().map(|unit| u16::from_be_bytes(*unit)).collect();
        let text = String::from_utf16_lossy(&units);
        Ok(text.split('\0').nth(3).unwrap_or_default().to_string())
    });
    asked.await.unwrap().unwrap()
}

/// The text of a message of the game.
fn plain(message: &serde_json::Value) -> String {
    match message {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(parts) => parts.iter().map(plain).collect(),
        serde_json::Value::Object(parts) => {
            let parts = ["text", "extra"].iter().filter_map(|key| parts.get(*key));
            parts.map(plain).collect()
        }
        _ => String::new(),
    }
}

/// Begins to log in to a 1.20.1 server and leaves, which it writes to its log.
async fn knock(address: SocketAddr) {
    let knocking = tokio::task::spawn_blocking(move || knock_and_wait(address));
    knocking.await.unwrap();
}

fn knock_and_wait(address: SocketAddr) {
    const PROTOCOL: u32 = 763;
    let name = b"mcsm_test";
    let mut login = vec![0, name.len() as u8];
    login.extend(name);
    login.push(0);
    let mut stream = TcpStream::connect_timeout(&address, CLIENT_LIMIT).unwrap();
    stream.set_read_timeout(Some(CLIENT_LIMIT)).unwrap();
    let mut request = hello(address, PROTOCOL, 2);
    request.extend(packet(&login));
    stream.write_all(&request).unwrap();
    // It asks for encryption, which is where this ends.
    let _ = stream.read(&mut [0; 16]);
}

// ---- What Windows says

/// Waits while the file that `MCSM_LIVE_HOLD` names is there: someone else on
/// this PC has a server on then.
async fn held() {
    let Some(hold) = std::env::var_os("MCSM_LIVE_HOLD").map(PathBuf::from) else {
        return;
    };
    while hold.exists() {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Waits until the PC has memory for one more server or installer.
async fn room() {
    held().await;
    let start = Instant::now();
    loop {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `status` says how large it is.
        assert_ne!(unsafe { GlobalMemoryStatusEx(&mut status) }, 0);
        // What can be given out counts too, not only what is in no use.
        let free = status.ullAvailPhys.min(status.ullAvailPageFile) / (1024 * 1024);
        if free >= FREE_MEMORY {
            return;
        }
        assert!(start.elapsed() < MEMORY_LIMIT, "only {free} MB are free");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn processes() -> Vec<(u32, u32, String)> {
    // SAFETY: takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = Vec::new();
    // SAFETY: the snapshot is open, and `entry` says how large it is.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let name = entry.szExeFile.iter().take_while(|unit| **unit != 0);
        let name = String::from_utf16_lossy(&name.copied().collect::<Vec<_>>());
        found.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    // SAFETY: it is not used any more.
    unsafe { CloseHandle(snapshot) };
    found
}

/// The processes that a process started, and those that they did.
fn descendants(of: u32) -> Vec<(u32, String)> {
    let all = processes();
    let mut found: Vec<(u32, String)> = Vec::new();
    let mut open = vec![of];
    while let Some(parent) = open.pop() {
        for (pid, above, name) in &all {
            if *above == parent && *pid != of && !found.iter().any(|(known, _)| known == pid) {
                found.push((*pid, name.clone()));
                open.push(*pid);
            }
        }
    }
    found
}

/// The program a process runs.
fn image(pid: u32) -> PathBuf {
    let mut path = vec![0u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the path is as long as is said, and the handle is closed once.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        assert!(!process.is_null(), "no process {pid}");
        let named =
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut length);
        CloseHandle(process);
        assert_ne!(named, 0);
    }
    PathBuf::from(String::from_utf16(&path[..length as usize]).unwrap())
}

fn is_running(pid: u32) -> bool {
    processes().iter().any(|(running, ..)| *running == pid)
}

/// Whether a process is in a job of any kind.
fn is_in_job(pid: u32) -> bool {
    let mut inside = 0;
    // SAFETY: `inside` outlives the call, and the handle is closed once.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        assert!(!process.is_null(), "no process {pid}");
        let told = IsProcessInJob(process, std::ptr::null_mut(), &mut inside);
        CloseHandle(process);
        assert_ne!(told, 0);
    }
    inside != 0
}

/// Where these processes listen for TCP, each with its process.
fn listeners(pids: &BTreeSet<u32>) -> Vec<(String, u32)> {
    let told = Command::new("netstat.exe")
        .args(["-a", "-n", "-o"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .unwrap();
    let told = String::from_utf8_lossy(&told.stdout);
    let lines = told.lines().filter_map(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let ["TCP", at, "0.0.0.0:0" | "[::]:0", _, pid] = words[..] else {
            return None;
        };
        let pid = pid.parse().ok()?;
        pids.contains(&pid).then(|| (at.to_string(), pid))
    });
    lines.collect()
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(each: unsafe extern "system" fn(HWND, isize) -> i32, given: isize) -> i32;
    fn GetWindowThreadProcessId(window: HWND, pid: *mut u32) -> u32;
    fn IsWindowVisible(window: HWND) -> i32;
}

/// How many windows these processes show.
fn windows(pids: &BTreeSet<u32>) -> usize {
    unsafe extern "system" fn each(window: HWND, given: isize) -> i32 {
        // SAFETY: `given` is the list below, which outlives the call.
        unsafe {
            let shown = &mut *(given as *mut Vec<u32>);
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            if IsWindowVisible(window) != 0 {
                shown.push(pid);
            }
        }
        1
    }
    let mut shown: Vec<u32> = Vec::new();
    // SAFETY: the list outlives the call.
    unsafe { EnumWindows(each, &raw mut shown as isize) };
    shown.iter().filter(|pid| pids.contains(pid)).count()
}

fn seconds(time: Duration) -> String {
    format!("{:.1} s", time.as_secs_f64())
}

// ---- One server, from its install to its end

/// All a kind has to do. Gives the server, stopped and still listed.
async fn whole(world: &World, order: Order) -> (Installed, SocketAddr) {
    let (kind, game) = (order.kind, order.game.clone());
    let mut installed = world.install(order).await;
    let Server { dir, config } = &installed.server;
    let id = config.id.as_str();

    let wanted = java_of(&world.ctx.http, &game).await;
    world.note(format!(
        "Java {}, and Mojang names {wanted} for {game}",
        config.java_major
    ));
    assert_eq!(u64::from(config.java_major), wanted);

    // The yes of the user is asked for, and written as the app does.
    std::fs::write(dir.join("eula.txt"), "eula=false\n").unwrap();
    let refused = world.refused(id).await;
    assert!(
        matches!(&refused, StartError::Problems(problems)
            if problems.contains(&Problem::EulaNotAccepted)),
        "{refused:?}"
    );
    accepted();
    world.ctx.store.accept_eula(id).unwrap();

    let address = world.keep_local(id);
    let file = dir.join("server.properties");
    let mut text = std::fs::read(&file).unwrap();
    let (own, value) = OWN_ENTRY;
    text.extend(format!("{own}={value}\n").bytes());
    std::fs::write(&file, text).unwrap();
    let files_before = settings_files(dir);

    let first = world.start(id).await;
    let ready = world.memory(id).await;
    let pid = world.look_at_processes(id, address);
    assert!(image(pid).starts_with(&world.common.java_dir));
    assert_eq!(probe(&image(pid)).await.unwrap(), config.java_major);
    let answer = status(address).await;
    assert_ne!(answer.motd, MOTD);
    world.note(format!("answers {}", answer.raw));
    let players = ping(address).await.unwrap();
    assert_eq!((players.online, players.max), (0, 20));

    let said = world.prints(id, "say 안녕하세요", "] 안녕하세요").await;
    world.note(format!("said {said:?}"));
    world.counts_pings(id, address).await;

    // What the server and the user wrote stays when one entry is changed.
    let mut before = std::fs::read(&file).unwrap();
    before.extend(format!("{OWN_NOTE}\n").bytes());
    std::fs::write(&file, &before).unwrap();
    let motd = [entry("motd", Value::Text(MOTD.to_string()))];
    config::save(dir, &properties_file(dir, kind), &motd).unwrap();
    let after = std::fs::read(&file).unwrap();
    assert_eq!(differing_lines(&before, &after), 1);
    let after = String::from_utf8(after).unwrap();
    assert!(after.lines().any(|line| line == OWN_NOTE));
    assert!(after.lines().any(|line| line == format!("{own}={value}")));

    let later = world.memory(id).await;
    let again = world.restart(id).await;
    let restarted = world.look_at_processes(id, address);
    assert_ne!(restarted, pid);
    let answer = status(address).await;
    let old = old_motd(address).await;
    world.note(format!(
        "its text is {:?}, for old clients {old:?}",
        answer.motd
    ));
    let mute = (answer.motd != MOTD).then_some(answer.raw);
    let stop = world.stop(id).await;
    world.keep_console(id);
    assert!(!is_running(pid) && !is_running(restarted));
    world.note(format!(
        "first start {}, restart {}, stop {}",
        seconds(first),
        seconds(again),
        seconds(stop)
    ));
    world.note(format!(
        "memory {ready} MB when ready, {later} MB later, of {} MB for its heap",
        config.memory_mb
    ));

    // The unknown entry stays. The comment does not, which is an exception that was
    // agreed to: Minecraft itself writes the file anew at each start and leaves out
    // what is no entry. Our save kept it, as was seen above.
    let entries = properties(dir);
    assert_eq!(entries[own], Value::Text(value.to_string()));
    assert_eq!(entries["motd"], Value::Text(MOTD.to_string()));
    let text = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
    world.note(format!(
        "{} entries after the runs; the user's note is {}",
        entries.len(),
        if text.contains(OWN_NOTE) {
            "still there"
        } else {
            "gone, as the server wrote the file anew"
        }
    ));
    let files_after = settings_files(dir);
    let new: Vec<_> = files_after.difference(&files_before).collect();
    world.note(format!("new settings files {new:?}"));
    world.note(format!("settings files there before {files_before:?}"));
    try_settings_files(world, &installed.server);
    installed.mute = mute;
    (installed, address)
}

/// Takes the server off the list and looks at its folder as if it were not ours.
fn look_into(world: &World, server: &Server) {
    let Server { dir, config } = server;
    let store = &world.ctx.store;
    store.forget(&config.id).unwrap();
    let look = || inspect(&world.ctx.paths, store, dir).unwrap().1;
    assert!(matches!(look(), Folder::Saved(saved) if saved.id == config.id));
    std::fs::rename(dir.join("server.json"), dir.join("server.json.aside")).unwrap();
    let Folder::Server(found) = look() else {
        panic!("it is not ours any more");
    };
    world.note(format!("inspected: {found:?}"));
    assert_eq!(found.kind, Some(config.kind));
    assert_eq!(found.loader, config.loader);
    // Vanilla before 1.14 says nowhere which version it is: the user has to.
    let told = (config.kind, config.game.as_str()) != (ServerKind::Vanilla, "1.12.2");
    assert_eq!(found.game.as_ref(), told.then_some(&config.game));
    // Nor does the outer jar of Spigot name its Java, which adding asks Mojang for.
    let named = told && config.kind != ServerKind::Spigot;
    assert_eq!(found.java_major, named.then_some(config.java_major));
    assert_eq!(found.launch.first(), Some(&config.launch));
    assert!(found.eula_accepted);
}

fn order(kind: ServerKind, game: &str, memory_mb: u32) -> Order {
    Order {
        kind,
        loader: None,
        game: game.to_string(),
        name: format!("{kind:?} 우리 서버"),
        parent_dir: None,
        memory_mb,
    }
}

/// The newest version of a kind, in every way.
async fn newest_whole(world: &World, kind: ServerKind, loader: Option<ArclightLoader>) {
    let game = newest(&world.ctx.http, kind, loader).await;
    // After a build of Spigot there may be less memory left than before.
    let memory_mb = if kind == ServerKind::Spigot {
        1536
    } else {
        2048
    };
    let order = Order {
        loader,
        ..order(kind, &game, memory_mb)
    };
    let (installed, _) = whole(world, order).await;
    assert!(installed.entries >= ENOUGH, "{}", installed.entries);
    assert_ne!(installed.source, "NotYet");
    look_into(world, &installed.server);
    assert_eq!(installed.mute, None, "its answer lacks its text");
}

// ---- Vanilla

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_vanilla_1_12_2() {
    live("vanilla-1.12.2", false, async |world| {
        let order = order(ServerKind::Vanilla, "1.12.2", 1024);
        let (installed, _) = whole(&world, order).await;
        let Server { dir, config } = &installed.server;
        assert_eq!(installed.source, "NotYet");
        // The app's file against the hole in Log4j is there and does its work: a text
        // to be looked up is only a text.
        assert!(dir.join("oli-log4j2-1.12.xml").is_file());
        world.start(&config.id).await;
        let harmless = "${date:yyyy}";
        let said = world
            .prints(&config.id, &format!("say {harmless}"), harmless)
            .await;
        world.note(format!("not looked up: {said:?}"));
        world.stop(&config.id).await;
        look_into(&world, &installed.server);
        assert_eq!(installed.mute, None, "its answer lacks its text");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_vanilla_1_20_1() {
    live("vanilla-1.20.1", false, async |world| {
        let order = order(ServerKind::Vanilla, "1.20.1", 1024);
        let (installed, address) = whole(&world, order).await;
        assert!(installed.entries >= ENOUGH, "{}", installed.entries);
        assert_eq!(installed.source, "Own");
        outlives_the_app(&world, &installed.server, address).await;
        runs_in_long_folders(&world, &installed.server).await;
        look_into(&world, &installed.server);
        assert_eq!(installed.mute, None, "its answer lacks its text");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_vanilla_26_4_1() {
    live("vanilla-26.4.1", false, async |world| {
        let order = order(ServerKind::Vanilla, "26.4.1", 2048);
        let (installed, _) = whole(&world, order).await;
        assert!(installed.entries >= ENOUGH, "{}", installed.entries);
        assert_eq!(installed.source, "Own");
        look_into(&world, &installed.server);
        assert_eq!(installed.mute, None, "its answer lacks its text");
    })
    .await;
}

/// What tells this program to be the app of another test: the folder of its world
/// and the id of the server.
const APP: &str = "MCSM_LIVE_APP";

/// The app that dies in `live_vanilla_1_20_1`. By itself this does nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "is started by another test"]
async fn the_app_of_another_test() {
    accepted();
    let Ok(told) = std::env::var(APP) else {
        return;
    };
    let (id, root) = told.split_once('|').unwrap();
    let world = World::open("app", PathBuf::from(root), false);
    world.start(id).await;
    println!("runs as {}", world.pid(id));
    // Until it is ended. If the test ends before that, so does the server.
    let mut end = Vec::new();
    tokio::task::spawn_blocking(move || std::io::stdin().read_to_end(&mut end))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(world.clean_up().await, [""; 0]);
}

/// The process of the app, which ends with this at the latest.
struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The app is ended from outside while its server runs.
async fn outlives_the_app(world: &World, server: &Server, address: SocketAddr) {
    let id = server.config.id.as_str();
    let app = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "the_app_of_another_test", "--ignored"])
        .arg("--nocapture")
        .env(APP, format!("{id}|{}", world.root.display()))
        .env("MCSM_LIVE_DIR", &world.common.dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut app = App(app);
    let _stdin = app.0.stdin.take();
    let printed = app.0.stdout.take().unwrap();
    let pid = tokio::task::spawn_blocking(move || {
        let mut lines = BufReader::new(printed).lines().map_while(Result::ok);
        let line = lines.find_map(|line| Some(line.split_once("runs as ")?.1.to_string()));
        line.map(|pid| pid.trim().parse::<u32>().unwrap())
    });
    // With no word from it the app is ended, and what it started is cleaned up.
    let pid = tokio::time::timeout(2 * START_LIMIT, pid).await;
    let pid = pid.expect("the app says nothing").unwrap();
    let pid = pid.expect("the app started its server");
    world.used.lock().unwrap().0.insert(pid);
    let jobs = (is_in_job(app.0.id()), is_in_job(pid));
    drop(app);
    let ended = Instant::now();
    world.note(format!(
        "the app was ended; in a job: app {}, server {}",
        jobs.0, jobs.1
    ));
    // The server has no job the app did not have itself.
    assert_eq!(jobs.0, jobs.1);

    // It goes on, also when it prints to the pipe no one reads any more.
    let log = server.dir.join("logs/latest.log");
    let lost = || {
        let log = std::fs::read(&log).unwrap();
        String::from_utf8_lossy(&log)
            .matches("lost connection")
            .count()
    };
    let before = lost();
    for _ in 0..20 {
        knock(address).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(is_running(pid), "it ended {}", seconds(ended.elapsed()));
    }
    let printed = lost() - before;
    assert_eq!(status(address).await.motd, MOTD);
    let own = BTreeSet::from([pid]);
    assert_eq!(windows(&own), 0);
    world.note(format!(
        "{} after the app the server answers and has logged {printed} lines more",
        seconds(ended.elapsed())
    ));
    assert!(printed > 0);

    // The app is started anew.
    let anew = World::open(&world.name, world.root.clone(), false);
    let orphans = anew.supervisor.orphans();
    assert_eq!(orphans.len(), 1, "{orphans:?}");
    assert_eq!((orphans[0].server_id.as_str(), orphans[0].pid), (id, pid));
    let refused = anew.refused(id).await;
    assert!(
        matches!(refused, StartError::Other(Error::AlreadyRunning(_))),
        "{refused:?}"
    );
    assert!(anew.ctx.store.forget(id).is_err());
    anew.supervisor.kill_orphan(&orphans[0]).unwrap();
    assert!(!is_running(pid));
    assert_eq!(anew.supervisor.orphans(), []);
    let start = anew.start(id).await;
    let stop = anew.stop(id).await;
    world.note(format!(
        "found again and ended; then started in {} and stopped in {}",
        seconds(start),
        seconds(stop)
    ));
}

/// A folder whose whole path has this many UTF-16 units.
fn folder_of(below: &Path, length: usize) -> PathBuf {
    let units = |path: &Path| path.to_str().unwrap().encode_utf16().count();
    let mut folder = below.to_path_buf();
    loop {
        let left = length - units(&folder) - 1;
        // Names of some length, and never nothing for the last one.
        let take = if left > 60 { 40 } else { left };
        folder.push("길".repeat(take));
        if take == left {
            assert_eq!(units(&folder), length);
            return folder;
        }
    }
}

/// Java opens the jar in a folder of 248 units, whose path has 259 then. A longer one
/// is told before anything is started.
async fn runs_in_long_folders(world: &World, server: &Server) {
    for length in [248, 249, 258] {
        let dir = folder_of(&world.root, length);
        let config = ServerConfig {
            id: format!("long-{length}"),
            ..server.config.clone()
        };
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        world.ctx.store.add(&dir, &config).unwrap();
        let LaunchSpec::Jar { file } = &config.launch else {
            panic!("Vanilla is a jar");
        };
        for name in [file, "server.properties"] {
            std::fs::copy(server.dir.join(name), dir.join(name)).unwrap();
        }
        world.ctx.store.accept_eula(&config.id).unwrap();
        if length == 248 {
            let start = world.start(&config.id).await;
            world.stop(&config.id).await;
            let start = seconds(start);
            world.note(format!("starts in a folder of {length} in {start}"));
        } else {
            let refused = world.refused(&config.id).await;
            assert!(
                matches!(refused, StartError::Other(Error::PathTooLong(_))),
                "{length}: {refused:?}"
            );
        }
        world.ctx.store.forget(&config.id).unwrap();
    }
}

// ---- Java

async fn live_java(name: &str, vendor: JavaVendor, majors: &[u32]) {
    accepted();
    let common = Common::get();
    let _ = std::fs::remove_file(common.dir.join("results").join(format!("{name}.txt")));
    let paths = Paths::with_roots(&common.dir, &common.dir);
    let http = Http::new(&paths).unwrap();
    for &major in majors {
        let start = Instant::now();
        let cancel = CancellationToken::new();
        let on = |_, _| {};
        let java = common
            .java
            .ensure(&http, vendor, major, JavaNeed::Run, &on, &cancel)
            .await
            .unwrap();
        let took = seconds(start.elapsed());
        assert_eq!((java.vendor, java.major), (vendor, major));
        assert_eq!(probe(&java.exe).await.unwrap(), major);
        let home = java.exe.parent().unwrap().parent().unwrap();
        let release = std::fs::read_to_string(home.join("release")).unwrap_or_default();
        let version = release
            .lines()
            .find_map(|line| line.strip_prefix("JAVA_VERSION="))
            .unwrap_or("?");
        note(
            &common,
            name,
            &format!("{vendor:?} {major}: {version}, {took}"),
        );
    }
    note(&common, name, "PASSED");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn live_mojang_java() {
    live_java("java-mojang", JavaVendor::Mojang, &[8, 17, 21, 25]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads Java"]
async fn live_adoptium_java() {
    live_java("java-adoptium", JavaVendor::Adoptium, &[8, 25]).await;
}

// ---- The other kinds

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_paper() {
    live("paper", false, async |world| {
        newest_whole(&world, ServerKind::Paper, None).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_purpur() {
    live("purpur", false, async |world| {
        newest_whole(&world, ServerKind::Purpur, None).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_fabric() {
    live("fabric", false, async |world| {
        newest_whole(&world, ServerKind::Fabric, None).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_quilt() {
    live("quilt", false, async |world| {
        newest_whole(&world, ServerKind::Quilt, None).await;
    })
    .await;
}

/// Forge and NeoForge, whose libraries lie deepest, in the longest folder they can
/// be installed to.
async fn forge_like(world: Arc<World>, kind: ServerKind) {
    const NAME: usize = 40;
    let game = newest(&world.ctx.http, kind, None).await;
    let source = provider(kind, None);
    let builds = source.builds(world.ctx.http.as_ref(), &game).await.unwrap();
    let build = &default_build(&builds).id;
    let file = match kind {
        ServerKind::Forge => format!("minecraftforge/forge/{game}-{build}"),
        _ => format!("neoforged/neoforge/{build}"),
    };
    let file = format!("libraries/net/{file}/win_args.txt");
    // Java opens a path of 259, and there has to be room for ` (99)`.
    let longest = 259 - file.len() - 1 - " (99)".len();
    let order = |parent: usize| Order {
        name: format!("{} 마을", "숲".repeat(NAME - 3)),
        parent_dir: Some(folder_of(&world.root, parent)),
        ..order(kind, &game, 2048)
    };
    let (installed, _) = whole(&world, order(longest - NAME - 1)).await;
    let Server { dir, config } = &installed.server;
    assert_eq!(dir.to_str().unwrap().encode_utf16().count(), longest);
    assert!(matches!(&config.launch, LaunchSpec::ArgFiles { files } if files.contains(&file)));
    assert!(installed.entries >= ENOUGH, "{}", installed.entries);
    assert_ne!(installed.source, "NotYet");
    world.note(format!("in a folder of {longest}"));
    look_into(&world, &installed.server);
    assert_eq!(installed.mute, None, "its answer lacks its text");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_forge() {
    live("forge", false, |world| forge_like(world, ServerKind::Forge)).await;
}

/// Old Forge runs with the app's file against the hole in Log4j, gets ready with it
/// and does not look a text up: that file drops a line with one.
async fn old_forge(world: Arc<World>, game: &'static str) {
    let (installed, _) = whole(&world, order(ServerKind::Forge, game, 2048)).await;
    let Server { dir, config } = &installed.server;
    assert!(dir.join("oli-log4j2-1.7.xml").is_file());
    world.start(&config.id).await;
    let supervisor = &world.supervisor;
    supervisor
        .send(&config.id, "say ${date:yyyy} 찾기")
        .unwrap();
    world.prints(&config.id, "say 다음", "] 다음").await;
    let (lines, _) = supervisor.console(&config.id);
    let mut printed = lines.iter().filter(|line| line.level != Level::Input);
    assert!(!printed.any(|line| line.text.ends_with("찾기")));
    world.note("a text to be looked up is dropped");
    world.stop(&config.id).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_forge_1_7_10() {
    live("forge-1.7.10", false, |world| old_forge(world, "1.7.10")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_forge_1_11_2() {
    live("forge-1.11.2", false, |world| old_forge(world, "1.11.2")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_neoforge() {
    live("neoforge", false, |world| {
        forge_like(world, ServerKind::NeoForge)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn live_arclight() {
    live("arclight", false, async |world| {
        // The loader that has the newest game version.
        let mut best: Option<(Vec<u32>, ArclightLoader)> = None;
        for loader in [
            ArclightLoader::Forge,
            ArclightLoader::NeoForge,
            ArclightLoader::Fabric,
        ] {
            // To try only one of them.
            let wanted = std::env::var("MCSM_LIVE_LOADER");
            if wanted.is_ok_and(|wanted| !format!("{loader:?}").eq_ignore_ascii_case(&wanted)) {
                continue;
            }
            let game = newest(&world.ctx.http, ServerKind::Arclight, Some(loader)).await;
            world.note(format!("{loader:?} has {game}"));
            let numbers = game.split('.').map(|part| part.parse().unwrap()).collect();
            if best.as_ref().is_none_or(|(most, _)| *most < numbers) {
                best = Some((numbers, loader));
            }
        }
        newest_whole(&world, ServerKind::Arclight, best.map(|(_, loader)| loader)).await;
    })
    .await;
}

/// Takes long and needs the PC's Git or downloads one. A user whose folder has a
/// space or Korean letters gets the build in a folder all users share: that is
/// tried when `ProgramData` names a folder in `MCSM_LIVE_DIR`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads, builds and runs a real server"]
async fn live_spigot() {
    let shared = std::env::var_os("ProgramData").map(PathBuf::from);
    let own = shared.is_some_and(|shared| shared.starts_with(&Common::get().dir));
    live("spigot", !own, async move |world| {
        world.note(format!("builds in the folder of all users: {own}"));
        newest_whole(&world, ServerKind::Spigot, None).await;
    })
    .await;
}
