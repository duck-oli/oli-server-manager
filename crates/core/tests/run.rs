//! Running servers. In place of Java runs `examples/fake_server.rs`: no real
//! server is ever started.

mod fake;

use std::cell::RefCell;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use mcsm_core::catalog::Catalog;
use mcsm_core::config::discover;
use mcsm_core::files::{CopiedIn, Import, OnConflict, RelPath, ServerFiles};
use mcsm_core::http::Http;
use mcsm_core::import::{ImportRequest, import};
use mcsm_core::install::{Log4jFix, log4j_fix};
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::Jobs;
use mcsm_core::metrics::{FolderSize, MarkKind, Overview};
use mcsm_core::model::{JAVA_OWN_MB, JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::places::{self, Kind};
use mcsm_core::plans::PlanStore;
use mcsm_core::reach::Proto;
use mcsm_core::run::{
    ConsoleLine, Holders, Level, Options, Orphan, Problem, RunSnapshot, RunState, RunsWith,
    StartError, Step, Supervisor, command_line, split_args,
};
use mcsm_core::store::{Listed, Pace, Store};
use mcsm_core::{CoreCtx, Error, Result};
use tempfile::TempDir;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use fake::{config, fake_server, free_port, java_exe, stand_in};

/// How long a test waits for what has to happen. Beside other test programs that take all
/// processors, one start or end of a process took 34 seconds. Less than the two minutes after
/// which the server of the tests ends by itself.
const PATIENCE: Duration = Duration::from_secs(90);

/// Something that is held until this is opened or dropped.
struct Gate {
    reached: mpsc::Receiver<()>,
    open: mpsc::Sender<()>,
}

impl Gate {
    fn wait(&self) {
        self.reached.recv_timeout(PATIENCE).unwrap();
    }

    fn open(self) {
        self.open.send(()).unwrap();
    }
}

struct World {
    http: MockServer,
    ctx: CoreCtx,
    paths: Paths,
    supervisor: Arc<Supervisor>,
    free_mb: Arc<AtomicU32>,
    servers: Mutex<Vec<PathBuf>>,
    dir: TempDir,
}

impl World {
    async fn new() -> World {
        World::with_stop_limit(PATIENCE).await
    }

    async fn with_stop_limit(stop_limit: Duration) -> World {
        World::with(Options {
            stop_limit,
            ..options()
        })
        .await
    }

    /// A world whose first server to come to `step` is held there.
    async fn held_at(step: Step) -> (World, Gate) {
        World::held_with(step, options()).await
    }

    async fn held_with(step: Step, options: Options) -> (World, Gate) {
        let (tell, reached) = mpsc::channel();
        let (open, opened) = mpsc::channel::<()>();
        let once = Mutex::new(Some((tell, opened)));
        let on_step = move |at| {
            if at == step
                && let Some((tell, opened)) = once.lock().unwrap().take()
            {
                tell.send(()).unwrap();
                // Also opened when the test fails and lets go of the gate.
                let _ = opened.recv();
            }
        };
        let on_step = Arc::new(on_step);
        let world = World::with(Options { on_step, ..options }).await;
        (world, Gate { reached, open })
    }

    /// The free memory is the world's own in any case.
    async fn with(options: Options) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let server = MockServer::start().await;
        let http = Arc::new(
            Http::new(&paths)
                .unwrap()
                .with_retry_delays([Duration::ZERO; 3]),
        );
        let java = JavaStore::new(&paths).with_sources(
            &format!("{}/all.json", server.uri()),
            &format!("{}/adoptium", server.uri()),
        );
        let store = Arc::new(Store::open(&paths).unwrap());
        let ctx = CoreCtx {
            paths: paths.clone(),
            contents: mcsm_core::content::Contents::new(
                &paths,
                store.clone(),
                http.clone(),
                mcsm_core::content::modrinth::Modrinth::at(
                    http.clone(),
                    "http://127.0.0.1:1".into(),
                ),
            ),
            store,
            java: Arc::new(java),
            catalog: Catalog::open(&paths, http.clone()),
            jobs: Arc::new(Jobs::new()),
            layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: mcsm_core::cores::Cores::open(&paths),
            reach: mcsm_core::reach::Reach::open(&paths),
            http,
        };
        let exe = java_exe(&paths);
        stand_in(&exe, fake_server());
        let free_mb = Arc::new(AtomicU32::new(64_000));
        let supervisor = supervisor(&ctx, &free_mb, options);
        World {
            http: server,
            ctx,
            paths,
            supervisor,
            free_mb,
            servers: Mutex::default(),
            dir,
        }
    }

    /// Lists a server that is ready to be started, with a port of its own.
    fn add(&self, id: &str, jvm_args: &str) -> PathBuf {
        self.add_with(id, jvm_args, free_port())
    }

    fn add_with(&self, id: &str, jvm_args: &str, port: u16) -> PathBuf {
        self.add_config(&config(id, jvm_args), port)
    }

    fn add_config(&self, config: &ServerConfig, port: u16) -> PathBuf {
        let dir = self.paths.servers.join(&config.id);
        self.add_at(&dir, config, port);
        dir
    }

    fn add_at(&self, dir: &Path, config: &ServerConfig, port: u16) {
        self.ctx.store.add(dir, config).unwrap();
        self.servers.lock().unwrap().push(dir.to_path_buf());
        std::fs::write(dir.join("server.jar"), "").unwrap();
        std::fs::write(dir.join("eula.txt"), "#By Mojang\neula=true\n").unwrap();
        let settings = format!("server-ip=127.0.0.1\nserver-port={port}\n");
        std::fs::write(dir.join("server.properties"), settings).unwrap();
    }

    async fn start(&self, id: &str) -> Result<(), StartError> {
        self.supervisor.start(id, false).await
    }

    /// Starts a server and waits until it runs.
    async fn run(&self, id: &str) {
        self.start(id).await.unwrap();
        self.until(id, |state| matches!(state, RunState::Running { .. }))
            .await;
    }

    async fn until(&self, id: &str, done: impl FnMut(&RunState) -> bool) -> RunState {
        until(&mut self.supervisor.state(id), done).await
    }

    fn now(&self, id: &str) -> RunState {
        self.supervisor.state(id).borrow().state.clone()
    }

    async fn problems(&self, id: &str) -> Vec<Problem> {
        match self.start(id).await {
            Err(StartError::Problems(problems)) => problems,
            other => panic!("{other:?}"),
        }
    }

    /// Waits for a line of the console with this text.
    async fn line(&self, id: &str, text: &str) -> ConsoleLine {
        let waiting = async {
            'read: loop {
                let (lines, mut more) = self.supervisor.console(id);
                if let Some(line) = lines.into_iter().rfind(|line| line.text == text) {
                    return line;
                }
                loop {
                    match more.recv().await {
                        Ok(line) if line.text == text => return line,
                        Ok(_) => {}
                        // Too slow for so many lines.
                        Err(RecvError::Lagged(_)) => continue 'read,
                        Err(RecvError::Closed) => panic!("the console is gone"),
                    }
                }
            }
        };
        tokio::time::timeout(PATIENCE, waiting).await.unwrap()
    }

    /// Waits until a server looks like this.
    async fn seen(&self, id: &str, done: impl FnMut(&Overview) -> bool) -> Overview {
        let mut overview = self.supervisor.overview(id);
        let last = overview.clone();
        match tokio::time::timeout(PATIENCE, overview.wait_for(done)).await {
            Ok(found) => found.unwrap().clone(),
            Err(_) => panic!("still {:?}", *last.borrow()),
        }
    }

    /// Has a server write this to its log.
    fn log(&self, id: &str, text: &str) {
        let line = format!("echo [12:00:00] [Server thread/INFO]: {text}");
        self.supervisor.send(id, &line).unwrap();
    }

    /// As if the app had died: nothing knows of its servers but the files.
    fn start_app_anew(&mut self) {
        self.ctx.store = Arc::new(Store::open(&self.paths).unwrap());
        self.supervisor = supervisor(&self.ctx, &self.free_mb, options());
    }

    fn run_json(&self) -> PathBuf {
        self.paths.state.join("run.json")
    }
}

impl Drop for World {
    /// Ends the servers of this test, also when it failed.
    fn drop(&mut self) {
        for dir in self.servers.get_mut().unwrap() {
            // Gone if the test removed it, and then nothing runs there.
            let _ = std::fs::write(dir.join("end-of-test"), "");
        }
        let start = Instant::now();
        let exe = java_exe(&self.paths);
        // The file of a running program cannot be removed.
        while exe.exists() && std::fs::remove_file(&exe).is_err() {
            if start.elapsed() > PATIENCE {
                assert!(std::thread::panicking(), "a fake server is still running");
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn options() -> Options {
    Options {
        stop_limit: PATIENCE,
        // Nothing here is to touch the folder all users of this PC share.
        program_data: None,
        ..Options::default()
    }
}

/// Looks often, and counts only when told to.
fn quick() -> Options {
    Options {
        pace_interval: Arc::new(|_| Duration::from_millis(20)),
        look_interval: Duration::from_millis(20),
        count_interval: 20 * PATIENCE,
        free_disk: Arc::new(|_| Some(7)),
        ..options()
    }
}

fn supervisor(ctx: &CoreCtx, free_mb: &Arc<AtomicU32>, options: Options) -> Arc<Supervisor> {
    let free_mb = free_mb.clone();
    let asked = options.free_memory_mb.clone();
    let options = Options {
        // A test can still see who asks.
        free_memory_mb: Arc::new(move || {
            asked();
            Some(free_mb.load(Ordering::SeqCst))
        }),
        ..options
    };
    Supervisor::with_options(ctx.clone(), options)
}

async fn until(
    state: &mut watch::Receiver<RunSnapshot>,
    mut done: impl FnMut(&RunState) -> bool,
) -> RunState {
    let last = state.clone();
    match tokio::time::timeout(PATIENCE, state.wait_for(|snapshot| done(&snapshot.state))).await {
        Ok(found) => found.unwrap().state.clone(),
        Err(_) => panic!("still {:?}", *last.borrow()),
    }
}

/// `start` and `end` for each run, in the order they happened, with the process.
fn runs(dir: &Path) -> Vec<(String, u32)> {
    let text = std::fs::read_to_string(dir.join("runs.txt")).unwrap_or_default();
    text.lines()
        .map(|line| {
            let (what, pid) = line.split_once(' ').unwrap();
            (what.to_string(), pid.parse().unwrap())
        })
        .collect()
}

/// Waits until the server in `dir` has started, and gives its process.
async fn pid(dir: &Path) -> u32 {
    let start = Instant::now();
    loop {
        if let Some((_, pid)) = runs(dir).last() {
            return *pid;
        }
        assert!(start.elapsed() < PATIENCE, "it did not start");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn file(path: &Path) {
    let start = Instant::now();
    while !path.is_file() {
        assert!(start.elapsed() < PATIENCE, "no {}", path.display());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Waits until something listens at this port of 127.0.0.1.
async fn listens(port: u16) {
    let start = Instant::now();
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    while TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err() {
        assert!(start.elapsed() < PATIENCE, "it does not listen");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Whether the fake server of this world still runs.
fn is_running(world: &World) -> bool {
    let open = std::fs::OpenOptions::new()
        .write(true)
        .open(java_exe(&world.paths));
    open.is_err()
}

/// Waits until it does not: Windows lets go of the file a moment after the end.
async fn gone(world: &World) {
    let start = Instant::now();
    while is_running(world) {
        assert!(start.elapsed() < PATIENCE, "it still runs");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn texts(lines: &[ConsoleLine]) -> Vec<&str> {
    lines.iter().map(|line| line.text.as_str()).collect()
}

// ---- The command line

#[test]
fn command_line_for_jar_and_arg_files() -> Result<()> {
    let fixed = [
        "-Xms4096M",
        "-Xmx4096M",
        "-Dfile.encoding=UTF-8",
        "-Dstdin.encoding=UTF-8",
        "-Dstdout.encoding=UTF-8",
        "-Dstderr.encoding=UTF-8",
        "-Dsun.stdout.encoding=UTF-8",
        "-Dsun.stderr.encoding=UTF-8",
        "-Dterminal.jline=false",
        "-Dterminal.ansi=false",
    ];
    let with = |rest: &[&'static str]| [&fixed[..], rest].concat();

    let mut server = config("a", "-XX:+UseZGC");
    server.memory_mb = 4096;
    assert_eq!(
        command_line(&server, None)?,
        with(&["-XX:+UseZGC", "-jar", "server.jar", "nogui"])
    );
    assert_eq!(
        command_line(&server, Some("-javaagent:C:/a b.jar=1"))?,
        with(&[
            "-javaagent:C:/a b.jar=1",
            "-XX:+UseZGC",
            "-jar",
            "server.jar",
            "nogui"
        ])
    );

    for (kind, game, fix) in [
        (
            ServerKind::Vanilla,
            "1.12.2",
            "-Dlog4j.configurationFile=oli-log4j2-1.12.xml",
        ),
        (
            ServerKind::Vanilla,
            "1.17.1",
            "-Dlog4j2.formatMsgNoLookups=true",
        ),
        (
            ServerKind::Forge,
            "1.7.10",
            "-Dlog4j.configurationFile=oli-log4j2-1.7.xml",
        ),
    ] {
        server.kind = kind;
        server.game = game.to_string();
        assert_eq!(
            command_line(&server, None)?,
            with(&["-XX:+UseZGC", fix, "-jar", "server.jar", "nogui"])
        );
    }

    // Whatever comes before it can say otherwise: the last one counts.
    let mut old = server.clone();
    old.jvm_args = "-cp".to_string();
    assert!(matches!(
        command_line(&old, None),
        Err(Error::BadValue { key, .. }) if key == "jvm_args"
    ));
    old.jvm_args = r#"-cp "my classes""#.to_string();
    let paired = command_line(&old, None)?;
    assert!(paired.windows(3).any(|words| words
        == [
            "-cp",
            "my classes",
            "-Dlog4j.configurationFile=oli-log4j2-1.7.xml",
        ]));
    old.jvm_args = "@mine.txt -Dlog4j.configurationFile=mine.xml".to_string();
    old.launch = LaunchSpec::ArgFiles {
        files: vec!["user_jvm_args.txt".to_string(), "args.txt".to_string()],
    };
    let line = command_line(&old, None)?;
    assert_eq!(
        line[line.len() - 6..],
        [
            "-Xmx4096M",
            "@mine.txt",
            "-Dlog4j.configurationFile=mine.xml",
            "-Dlog4j.configurationFile=oli-log4j2-1.7.xml",
            "@args.txt",
            "nogui"
        ]
    );

    server.kind = ServerKind::NeoForge;
    server.launch = LaunchSpec::ArgFiles {
        files: vec![
            "user_jvm_args.txt".to_string(),
            "libraries/net/neoforged/win_args.txt".to_string(),
        ],
    };
    // The memory comes after the file that may name one of its own.
    assert_eq!(
        command_line(&server, None)?,
        [
            &fixed[2..],
            &[
                "@user_jvm_args.txt",
                "-Xms4096M",
                "-Xmx4096M",
                "-XX:+UseZGC",
                "@libraries/net/neoforged/win_args.txt",
                "nogui"
            ]
        ]
        .concat()
    );
    Ok(())
}

#[test]
fn split_args_keeps_windows_paths() -> Result<()> {
    assert_eq!(
        split_args(r#"-Da=1  -Dp="C:\My Files\x" "#)?,
        ["-Da=1", r"-Dp=C:\My Files\x"]
    );
    assert!(split_args(r#"-Dp="open"#).is_err());
    assert_eq!(split_args(" \r\n\t")?, [""; 0]);
    assert_eq!(split_args("-a\r\n\"-b c\\\" -d")?, ["-a", r"-b c\", "-d"]);
    Ok(())
}

#[test]
fn a_command_line_stays_in_the_folder() {
    for file in ["../a.jar", "C:/a.jar", "a/../../b.jar", "-a.jar", "@a.jar"] {
        let mut server = config("a", "");
        server.launch = LaunchSpec::Jar { file: file.into() };
        let jar = command_line(&server, None);
        assert!(matches!(jar, Err(Error::BadAnswer { .. })), "{jar:?}");
        let files = vec![file.into()];
        server.launch = LaunchSpec::ArgFiles { files };
        let files = command_line(&server, None);
        assert!(matches!(files, Err(Error::BadAnswer { .. })), "{files:?}");
    }
    for args in ["@../a.txt", r#"-Da=1 "@C:\a b.txt""#] {
        let refused = command_line(&config("a", args), None);
        assert!(
            matches!(refused, Err(Error::BadAnswer { .. })),
            "{refused:?}"
        );
    }
    // What else the user writes is their own.
    let own = "@my/flags.txt -javaagent:D:/tools/agent.jar";
    let line = command_line(&config("a", own), None).unwrap();
    assert!(line.contains(&"@my/flags.txt".to_string()));
    assert!(line.contains(&"-javaagent:D:/tools/agent.jar".to_string()));
}

// ---- Starting and stopping

#[tokio::test]
async fn start_reaches_running() {
    let world = World::new().await;
    // Not ready before it was seen starting, however slow this test is.
    let dir = world.add("a", "--ready-when ready");
    assert_eq!(world.now("a"), RunState::Stopped);

    world.start("a").await.unwrap();

    let RunState::Starting { since } = world.now("a") else {
        panic!("{:?}", world.now("a"));
    };
    assert!(since.elapsed().unwrap() < PATIENCE);
    assert_eq!(world.supervisor.running(), ["a"]);
    // Written before `Starting` was told.
    assert!(world.run_json().exists());
    std::fs::write(dir.join("ready"), "").unwrap();
    let next = world
        .until("a", |state| !matches!(state, RunState::Starting { .. }))
        .await;
    assert!(matches!(next, RunState::Running { .. }), "{next:?}");
}

#[tokio::test]
async fn an_answering_port_means_running() {
    let world = World::new().await;
    let port = free_port();
    let args = format!("--silent --port {port} --answer-when loaded");
    let dir = world.add_with("a", &args, port);
    world.start("a").await.unwrap();
    // A real server listens before it loads its world, and answers only after that.
    listens(port).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let state = world.now("a");
    assert!(matches!(state, RunState::Starting { .. }), "{state:?}");

    std::fs::write(dir.join("loaded"), "").unwrap();
    world
        .until("a", |state| matches!(state, RunState::Running { .. }))
        .await;
    let (lines, _) = world.supervisor.console("a");
    assert!(!texts(&lines).iter().any(|text| text.contains("Done")));
}

/// Arclight leaves the description out, and others the players.
#[tokio::test]
async fn an_answer_that_lacks_something_means_running() {
    let world = World::new().await;
    for (id, answer) in [
        ("a", r#"{"version":{"name":"x","protocol":775}}"#),
        ("b", r#"{"description":"x"}"#),
    ] {
        let port = free_port();
        let args = format!("--silent --port {port} --answer-when loaded");
        let dir = world.add_with(id, &args, port);
        std::fs::write(dir.join("loaded"), answer).unwrap();
        world.run(id).await;
        assert!(listed(&world, id).settings_ready);
    }
}

#[tokio::test]
async fn without_the_folder_the_user_chose_no_server_starts() {
    let mut world = World::new().await;
    world.add("a", "");
    let usb = world.dir.path().join("usb");
    places::change(&world.paths, Kind::Cache, &usb).unwrap();
    world.ctx.paths = places::open(&world.paths).unwrap();
    world.supervisor = supervisor(&world.ctx, &world.free_mb, Options::default());
    std::fs::remove_dir_all(&usb).unwrap();

    let result = world.start("a").await;

    let away = matches!(
        result,
        Err(StartError::Other(Error::PlaceAway(Kind::Cache)))
    );
    assert!(away, "{result:?}");
    assert!(!usb.exists());
}

/// Such servers cannot be asked, so that they listen has to do.
#[tokio::test]
async fn a_port_means_running_where_there_is_no_answer() {
    let world = World::new().await;
    let port = free_port();
    let dir = world.add_with("off", &format!("--silent --port {port}"), port);
    let settings = dir.join("server.properties");
    let text = std::fs::read_to_string(&settings).unwrap();
    std::fs::write(&settings, text + "enable-status=false\n").unwrap();
    world.run("off").await;

    let port = free_port();
    let mut old = config("old", &format!("--silent --port {port}"));
    old.game = "1.6.4".to_string();
    world.add_config(&old, port);
    world.run("old").await;
}

/// Some installations of Java start another one, which is the real server.
#[tokio::test]
async fn the_answer_of_a_process_it_started_means_running() {
    let world = World::new().await;
    let port = free_port();
    let args = format!("--wrap --silent --port {port} --answer-when loaded");
    let dir = world.add_with("a", &args, port);
    std::fs::write(dir.join("loaded"), "").unwrap();
    world.run("a").await;
    world.supervisor.stop("a").await.unwrap();
    assert_eq!(world.now("a"), RunState::Stopped);
}

#[tokio::test]
async fn the_port_of_another_program_does_not_mean_running() {
    let world = World::new().await;
    let port = free_port();
    world.add_with("a", "--ready-when never", port);
    world.start("a").await.unwrap();
    // Taken after it was checked and before the server gets there.
    let _other = TcpListener::bind(("127.0.0.1", port)).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let state = world.now("a");
    assert!(matches!(state, RunState::Starting { .. }), "{state:?}");
}

#[tokio::test]
async fn another_address_of_the_server_does_not_mean_running() {
    let world = World::new().await;
    let port = free_port();
    // It listens at 127.0.0.1.
    let dir = world.add_with("a", &format!("--silent --port {port}"), port);
    let settings = format!("server-ip=127.0.0.2\nserver-port={port}\n");
    std::fs::write(dir.join("server.properties"), settings).unwrap();
    world.start("a").await.unwrap();
    listens(port).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let state = world.now("a");
    assert!(matches!(state, RunState::Starting { .. }), "{state:?}");
}

#[tokio::test]
async fn a_chat_message_does_not_mean_running() {
    let world = World::new().await;
    world.add("a", "--silent");
    world.start("a").await.unwrap();
    world.log("a", r#"<홍길동> Done (1s)! For help, type "help""#);
    // The state would have changed before the next line is read.
    world.supervisor.send("a", "echo next").unwrap();
    world.line("a", "next").await;
    assert!(matches!(world.now("a"), RunState::Starting { .. }));
}

#[tokio::test]
async fn stop_is_graceful() {
    let world = World::new().await;
    let dir = world.add("a", "--stop-when seen");
    world.run("a").await;
    {
        let mut stopping = std::pin::pin!(world.supervisor.stop("a"));
        let first =
            std::future::poll_fn(|context| std::task::Poll::Ready(stopping.as_mut().poll(context)))
                .await;
        assert!(first.is_pending(), "{first:?}");
        let state = world.now("a");
        assert!(
            matches!(state, RunState::Stopping { overdue: false, .. }),
            "{state:?}"
        );
        std::fs::write(dir.join("seen"), "").unwrap();
        stopping.await.unwrap();
    }
    assert_eq!(world.now("a"), RunState::Stopped);
    assert!(!world.supervisor.state("a").borrow().killed);
    // It said so itself: it was not ended from outside.
    assert_eq!(runs(&dir).last().unwrap().0, "end");
    gone(&world).await;
    assert!(world.supervisor.running().is_empty());
    assert!(world.supervisor.orphans().is_empty());
    // One that is stopped is stopped already.
    world.supervisor.stop("a").await.unwrap();
}

#[tokio::test]
async fn stop_overdue_never_kills() {
    let world = World::with_stop_limit(Duration::from_millis(200)).await;
    world.add("a", "--ignore-stop");
    world.run("a").await;
    let supervisor = world.supervisor.clone();
    let stopping = tokio::spawn(async move { supervisor.stop("a").await });

    let state = world
        .until("a", |state| {
            matches!(state, RunState::Stopping { overdue: true, .. })
        })
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(world.now("a"), state);
    assert!(is_running(&world));
    assert!(!stopping.is_finished());

    world.supervisor.kill("a").unwrap();
    stopping.await.unwrap().unwrap();
    assert_eq!(world.now("a"), RunState::Stopped);
    assert!(world.supervisor.state("a").borrow().killed);
    gone(&world).await;
}

/// The user's yes to ending a server is about one stop and no later run.
#[tokio::test]
async fn kill_stopping_ends_only_the_stop_it_names() {
    let world = World::with_stop_limit(Duration::from_millis(200)).await;
    world.add("a", "--ignore-stop");

    // Nothing runs: that is no error either.
    world
        .supervisor
        .kill_stopping("a", SystemTime::now())
        .unwrap();
    world.run("a").await;
    // One that is not stopping is left alone.
    world
        .supervisor
        .kill_stopping("a", SystemTime::now())
        .unwrap();

    let supervisor = world.supervisor.clone();
    let stopping = tokio::spawn(async move { supervisor.stop("a").await });
    let state = world
        .until("a", |state| {
            matches!(state, RunState::Stopping { overdue: true, .. })
        })
        .await;
    let RunState::Stopping { since, .. } = state else {
        unreachable!();
    };
    // Another stop than this one.
    let earlier = since - Duration::from_secs(1);
    world.supervisor.kill_stopping("a", earlier).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(world.now("a"), state);
    assert!(is_running(&world));

    world.supervisor.kill_stopping("a", since).unwrap();
    stopping.await.unwrap().unwrap();
    assert_eq!(world.now("a"), RunState::Stopped);
    // It says so, for whoever would back up a server that stopped.
    assert!(world.supervisor.state("a").borrow().killed);
    gone(&world).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_stopping_leaves_a_start_alone() {
    let (world, gate) = World::held_at(Step::Preparing).await;
    world.add("a", "");
    let supervisor = world.supervisor.clone();
    let starting = tokio::spawn(async move { supervisor.start("a", false).await });
    gate.wait();
    world
        .supervisor
        .kill_stopping("a", SystemTime::now())
        .unwrap();
    gate.open();
    starting.await.unwrap().unwrap();
    world
        .until("a", |state| matches!(state, RunState::Running { .. }))
        .await;
}

#[tokio::test]
async fn letting_go_of_a_stop_does_not_kill() {
    let world = World::with_stop_limit(Duration::from_millis(50)).await;
    world.add("a", "--ignore-stop");
    world.run("a").await;
    let given_up = tokio::time::timeout(Duration::from_millis(10), world.supervisor.stop("a"));
    assert!(given_up.await.is_err());
    // It is still watched.
    world
        .until("a", |state| {
            matches!(state, RunState::Stopping { overdue: true, .. })
        })
        .await;
    assert!(is_running(&world));
}

#[tokio::test]
async fn crash_is_reported() {
    let world = World::new().await;
    let dir = world.add("a", "--crash 1");
    // From an earlier crash.
    std::fs::create_dir(dir.join("crash-reports")).unwrap();
    std::fs::write(dir.join("crash-reports/crash-0-server.txt"), "old").unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    world.start("a").await.unwrap();

    let state = world
        .until("a", |state| matches!(state, RunState::Crashed { .. }))
        .await;
    let name = format!("crash-{}-server.txt", pid(&dir).await);
    let RunState::Crashed { code, report } = state else {
        unreachable!()
    };
    assert_eq!(code, Some(1));
    assert_eq!(report.unwrap().file_name().unwrap(), &*name);
}

#[tokio::test]
async fn an_old_crash_report_does_not_count() {
    let world = World::new().await;
    let dir = world.add("a", "");
    std::fs::create_dir(dir.join("crash-reports")).unwrap();
    std::fs::write(dir.join("crash-reports/crash-0-server.txt"), "old").unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    world.run("a").await;
    world.supervisor.send("a", "exit 3").unwrap();
    let state = world
        .until("a", |state| !matches!(state, RunState::Running { .. }))
        .await;
    let expected = RunState::Crashed {
        code: Some(3),
        report: None,
    };
    assert_eq!(state, expected);
}

/// Minecraft saves the world after a crash and may then end with code 0.
#[tokio::test]
async fn a_new_crash_report_is_a_crash_whatever_the_code() {
    let world = World::new().await;
    world.add("a", "--crash 0");
    world.start("a").await.unwrap();
    let state = world
        .until("a", |state| matches!(state, RunState::Crashed { .. }))
        .await;
    assert!(matches!(
        state,
        RunState::Crashed {
            code: Some(0),
            report: Some(_)
        }
    ));
}

#[tokio::test]
async fn exit_before_ready_is_a_crash() {
    let world = World::new().await;
    world.add("a", "--exit-before-ready");
    world.start("a").await.unwrap();
    let state = world
        .until("a", |state| !matches!(state, RunState::Starting { .. }))
        .await;
    let expected = RunState::Crashed {
        code: Some(0),
        report: None,
    };
    assert_eq!(state, expected);
    // It can be started again.
    world.start("a").await.unwrap();
}

#[tokio::test]
async fn stop_typed_in_console_is_not_a_crash() {
    let world = World::with_stop_limit(Duration::from_millis(100)).await;
    world.add("a", "");
    world.add("b", "--ignore-stop");
    world.run("a").await;
    world.run("b").await;
    for id in ["a", "b"] {
        world.supervisor.send(id, "stop").unwrap();
        assert!(!matches!(world.now(id), RunState::Running { .. }));
    }
    world.until("a", |state| *state == RunState::Stopped).await;
    // It has a limit as well.
    world
        .until("b", |state| {
            matches!(state, RunState::Stopping { overdue: true, .. })
        })
        .await;
}

#[tokio::test]
async fn stop_with_a_slash_is_a_stop_too() {
    let world = World::with_stop_limit(Duration::from_millis(100)).await;
    let dir = world.add("a", "--stop-when seen");
    world.add("b", "--ignore-stop");
    world.run("a").await;
    world.run("b").await;
    for id in ["a", "b"] {
        world.supervisor.send(id, "/stop").unwrap();
        let state = world.now(id);
        assert!(matches!(state, RunState::Stopping { .. }), "{state:?}");
        // Shown, and sent, as it was typed.
        assert_eq!(world.line(id, "/stop").await.level, Level::Input);
        world
            .until(id, |state| {
                matches!(state, RunState::Stopping { overdue: true, .. })
            })
            .await;
    }
    std::fs::write(dir.join("seen"), "").unwrap();
    world.until("a", |state| *state == RunState::Stopped).await;

    // While it is starting a clean end is no crash either.
    let world = World::new().await;
    world.add("a", "--silent");
    world.start("a").await.unwrap();
    world.supervisor.send("a", "/stop").unwrap();
    let state = world
        .until("a", |state| {
            !matches!(state, RunState::Starting { .. } | RunState::Stopping { .. })
        })
        .await;
    assert_eq!(state, RunState::Stopped);
}

/// Older servers only know `stop`, so a `/stop` before it must not replace it.
#[tokio::test]
async fn a_server_that_does_not_know_the_slash_can_still_be_stopped() {
    let world = World::with_stop_limit(Duration::from_millis(100)).await;
    let dir = world.add("a", "--no-slash --stop-when seen");
    world.run("a").await;
    world.supervisor.send("a", "/stop").unwrap();
    world
        .until("a", |state| {
            matches!(state, RunState::Stopping { overdue: true, .. })
        })
        .await;
    std::fs::write(dir.join("seen"), "").unwrap();
    let stopping = world.supervisor.stop("a");
    tokio::time::timeout(PATIENCE, stopping)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(world.now("a"), RunState::Stopped);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_runs_with_the_program_of_its_process_and_a_prepared_one_with_any() {
    let (world, gate) = World::held_at(Step::Preparing).await;
    world.add("a", "");
    let Some(Listed::Ok(server)) = world.ctx.store.servers().first().cloned() else {
        panic!("there is one");
    };
    let supervisor = world.supervisor.clone();
    assert_eq!(supervisor.runs_with(&server), RunsWith::Nothing);
    let starting = tokio::spawn(async move { supervisor.start("a", false).await });
    gate.wait();
    assert_eq!(world.supervisor.runs_with(&server), RunsWith::Unsure);
    gate.open();
    starting.await.unwrap().unwrap();
    let RunsWith::Program(java) = world.supervisor.runs_with(&server) else {
        panic!("it runs");
    };
    assert!(java.is_file(), "{java:?}");
    world.supervisor.kill("a").unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_finds_a_start_that_has_just_begun() {
    for how in ["stop", "stop_all", "kill"] {
        let (world, gate) = World::held_at(Step::Preparing).await;
        let dir = world.add("a", "");
        let supervisor = world.supervisor.clone();
        let starting = tokio::spawn(async move { supervisor.start("a", false).await });
        gate.wait();

        let supervisor = world.supervisor.clone();
        let mut stopping = Box::pin(async move {
            match how {
                "stop" => supervisor.stop("a").await.unwrap(),
                "stop_all" => supervisor.stop_all().await,
                _ => supervisor.kill("a").unwrap(),
            }
        });
        // Asked before the start goes on.
        let first =
            std::future::poll_fn(|context| std::task::Poll::Ready(stopping.as_mut().poll(context)))
                .await;
        gate.open();
        if first.is_pending() {
            tokio::time::timeout(PATIENCE, stopping).await.unwrap();
        }

        let result = starting.await.unwrap();
        assert!(
            matches!(result, Err(StartError::Other(Error::Cancelled))),
            "{how}: {result:?}"
        );
        assert_eq!(world.now("a"), RunState::Stopped);
        assert!(runs(&dir).is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_after_the_end_does_not_hide_a_crash() {
    for args in ["--exit-before-ready", "--crash 0"] {
        let (world, gate) = World::held_at(Step::Ended).await;
        world.add("a", args);
        world.start("a").await.unwrap();
        gate.wait();

        let mut stopping = Box::pin(world.supervisor.stop("a"));
        let first =
            std::future::poll_fn(|context| std::task::Poll::Ready(stopping.as_mut().poll(context)))
                .await;
        assert!(first.is_pending());
        let typed = world.supervisor.send("a", "stop");
        assert!(matches!(typed, Err(Error::NotRunning(_))), "{typed:?}");
        world.supervisor.kill("a").unwrap();
        let state = world.now("a");
        assert!(!matches!(state, RunState::Stopping { .. }), "{state:?}");
        gate.open();
        stopping.await.unwrap();

        let state = world.now("a");
        assert!(
            matches!(state, RunState::Crashed { code: Some(0), .. }),
            "{args}: {state:?}"
        );
    }
}

#[tokio::test]
async fn a_stop_overtakes_commands_that_wait() {
    let world = World::new().await;
    let dir = world.add("a", "--read-when read");
    world.run("a").await;
    // One that does not read is told no more than there is room for.
    let mut taken = 0;
    let refused = loop {
        let command = format!("echo {taken} {}", "x".repeat(1000));
        match world.supervisor.send("a", &command) {
            Ok(()) => taken += 1,
            Err(error) => break error,
        }
        assert!(taken < 10_000, "there is no limit");
    };
    assert!(matches!(refused, Error::CommandsWaiting(_)), "{refused:?}");
    let (lines, _) = world.supervisor.console("a");
    let typed = lines.iter().filter(|line| line.level == Level::Input);
    assert_eq!(typed.count(), taken);

    let supervisor = world.supervisor.clone();
    let stopping = tokio::spawn(async move { supervisor.stop("a").await });
    world
        .until("a", |state| matches!(state, RunState::Stopping { .. }))
        .await;
    std::fs::write(dir.join("read"), "").unwrap();
    stopping.await.unwrap().unwrap();
    assert_eq!(world.now("a"), RunState::Stopped);
    let (lines, _) = world.supervisor.console("a");
    let printed = |line: &&ConsoleLine| line.level != Level::Input && line.text.ends_with("xxx");
    let obeyed = lines.iter().filter(printed).count();
    assert!(obeyed < taken, "{obeyed} of {taken}");
}

#[tokio::test]
async fn a_server_that_closed_its_input_says_so() {
    // Long after this test has given up.
    let world = World::with_stop_limit(20 * PATIENCE).await;
    world.add("a", "--close-input");
    world.run("a").await;
    world
        .line("a", "[12:00:00] [Server thread/INFO]: closed")
        .await;
    let start = Instant::now();
    let refused = loop {
        if let Err(error) = world.supervisor.send("a", "list") {
            break error;
        }
        assert!(start.elapsed() < PATIENCE, "it was never told");
    };
    assert!(matches!(refused, Error::ConsoleClosed(_)), "{refused:?}");

    // The user learns at once that this does not end it, and can.
    let supervisor = world.supervisor.clone();
    let stopping = tokio::spawn(async move { supervisor.stop("a").await });
    world
        .until("a", |state| {
            matches!(state, RunState::Stopping { overdue: true, .. })
        })
        .await;
    world.supervisor.kill("a").unwrap();
    stopping.await.unwrap().unwrap();
    assert_eq!(world.now("a"), RunState::Stopped);
}

/// Without waiting whether the server is ending: that wait is held open here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_is_refused_is_overdue_in_the_same_call() {
    for how in ["typed", "stop", "stop_all"] {
        let (world, gate) = World::held_at(Step::InputClosed).await;
        world.add("a", "--close-input");
        world.run("a").await;
        world
            .line("a", "[12:00:00] [Server thread/INFO]: closed")
            .await;
        let _ = world.supervisor.send("a", "list");
        gate.wait();

        let supervisor = world.supervisor.clone();
        let mut stopping = Box::pin(async move {
            match how {
                "typed" => {
                    let typed = supervisor.send("a", "stop");
                    assert!(matches!(typed, Err(Error::ConsoleClosed(_))), "{typed:?}");
                }
                "stop" => supervisor.stop("a").await.unwrap(),
                _ => supervisor.stop_all().await,
            }
        });
        let first =
            std::future::poll_fn(|context| std::task::Poll::Ready(stopping.as_mut().poll(context)))
                .await;
        let state = world.now("a");
        assert!(
            matches!(state, RunState::Stopping { overdue: true, .. }),
            "{how}: {state:?}"
        );
        gate.open();
        world.supervisor.kill("a").unwrap();
        if first.is_pending() {
            stopping.await;
        }
    }
}

#[tokio::test]
async fn a_stop_is_overdue_as_soon_as_nothing_can_be_typed() {
    let world = World::with_stop_limit(20 * PATIENCE).await;
    world.add("a", "--close-on-stop");
    world.run("a").await;
    let supervisor = world.supervisor.clone();
    let stopping = tokio::spawn(async move { supervisor.stop_all().await });
    world
        .line("a", "[12:00:00] [Server thread/INFO]: closed")
        .await;
    // It was told, and may still do it.
    let state = world.now("a");
    assert!(
        matches!(state, RunState::Stopping { overdue: false, .. }),
        "{state:?}"
    );

    let start = Instant::now();
    while world.supervisor.send("a", "list").is_ok() {
        assert!(start.elapsed() < PATIENCE, "it was never told");
    }
    world
        .until("a", |state| {
            matches!(state, RunState::Stopping { overdue: true, .. })
        })
        .await;
    assert!(!stopping.is_finished());
    world.supervisor.kill("a").unwrap();
    stopping.await.unwrap();
}

/// What is typed into a pipe that a program left behind holds and never reads.
#[tokio::test]
async fn a_write_that_hangs_ends_with_the_server() {
    let world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    world.supervisor.send("a", "leave").unwrap();
    file(&dir.join("left")).await;
    world.supervisor.send("a", "exit-when go").unwrap();
    // More than the pipe holds, and all that is read of it is one byte, which
    // shows that the write has begun.
    world.supervisor.send("a", &"x".repeat(60_000)).unwrap();
    file(&dir.join("typing")).await;
    std::fs::write(dir.join("go"), "").unwrap();
    world.until("a", |state| *state == RunState::Stopped).await;
    // The write was broken off, and did not wait for the other program to read.
    std::fs::write(dir.join("speak"), "").unwrap();
    file(&dir.join("spoke")).await;
    let spoke = std::fs::read_to_string(dir.join("spoke")).unwrap();
    // Windows leaves a part of such a write in the pipe or nothing.
    let typed = spoke.strip_prefix("closed closed ").unwrap();
    assert!(["cut", "nothing"].contains(&typed), "{spoke}");
}

/// A program the server started has its console too.
#[tokio::test]
async fn a_program_left_behind_does_not_keep_the_pipes() {
    let world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    world.supervisor.send("a", "leave").unwrap();
    file(&dir.join("left")).await;
    tokio::time::timeout(PATIENCE, world.supervisor.stop("a"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(world.now("a"), RunState::Stopped);
    // It still runs, and what it is connected to is gone.
    assert!(is_running(&world));
    std::fs::write(dir.join("speak"), "").unwrap();
    file(&dir.join("spoke")).await;
    let spoke = std::fs::read_to_string(dir.join("spoke")).unwrap();
    assert_eq!(spoke, "closed closed nothing");
}

#[tokio::test]
async fn a_player_who_stops_the_server_does_not_crash_it() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    // Ends in order without this app having asked.
    world.supervisor.send("a", "exit 0").unwrap();
    let state = world
        .until("a", |state| !matches!(state, RunState::Running { .. }))
        .await;
    assert_eq!(state, RunState::Stopped);
}

#[tokio::test]
async fn a_failure_while_stopping_is_a_crash() {
    let world = World::new().await;
    world.add("a", "--stop-code 1");
    world.run("a").await;
    world.supervisor.stop("a").await.unwrap();
    assert!(matches!(
        world.now("a"),
        RunState::Crashed { code: Some(1), .. }
    ));
}

#[tokio::test]
async fn restart_waits_for_exit() {
    let world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    world.supervisor.restart("a").await.unwrap();
    world
        .until("a", |state| matches!(state, RunState::Running { .. }))
        .await;
    let runs = runs(&dir);
    let order: Vec<&str> = runs.iter().map(|(what, _)| what.as_str()).collect();
    assert_eq!(order, ["start", "end", "start"]);
    assert_eq!(runs[0].1, runs[1].1);
    assert_ne!(runs[0].1, runs[2].1);
}

#[tokio::test]
async fn a_restart_stops_only_the_run_it_was_asked_for() {
    let world = World::new().await;
    world.add("a", "");
    let run = || world.supervisor.state("a").borrow().run;
    let restarting = async |of| world.supervisor.stop_to_restart("a", of, |_| {}).await;
    let running = |state: &RunState| matches!(state, RunState::Running { .. });

    world.run("a").await;
    let first = run();
    world.supervisor.stop("a").await.unwrap();
    // Somebody stopped it: it stays off.
    assert_eq!(restarting(first).await, None);

    world.run("a").await;
    let second = run();
    // Another run is there by now: it is left alone.
    assert_eq!(restarting(first).await, None);
    assert!(running(&world.now("a")));
    // Its own run is stopped, and was not started in spite of low memory.
    assert_eq!(restarting(second).await, Some(false));
    assert!(world.now("a").is_off());

    world.run("a").await;
    let third = run();
    world.supervisor.send("a", "exit 3").unwrap();
    world
        .until("a", |state| matches!(state, RunState::Crashed { .. }))
        .await;
    // One that ended by itself is to be started, one before it is not.
    assert_eq!(restarting(second).await, None);
    assert_eq!(restarting(third).await, Some(false));
    // Off when it was asked for, and off still.
    assert_eq!(restarting(None).await, Some(false));
    world.run("a").await;
    assert_eq!(restarting(None).await, None);
    assert!(running(&world.now("a")));

    let last = run();
    world.supervisor.kill("a").unwrap();
    world.until("a", RunState::is_off).await;
    assert_eq!(restarting(last).await, None);
}

#[tokio::test]
async fn kill_ends_a_server_that_is_starting() {
    let world = World::new().await;
    let dir = world.add("a", "--ready-after 60000");
    world.start("a").await.unwrap();
    pid(&dir).await;
    world.supervisor.kill("a").unwrap();
    world
        .until("a", |state| !matches!(state, RunState::Starting { .. }))
        .await;
    assert_eq!(world.now("a"), RunState::Stopped);
    gone(&world).await;
    let again = world.supervisor.kill("a");
    assert!(matches!(again, Err(Error::NotRunning(_))), "{again:?}");
}

#[tokio::test]
async fn double_start_is_rejected() {
    let world = World::new().await;
    let dir = world.add("a", "");
    let (first, second) = tokio::join!(world.start("a"), world.start("a"));
    let refused = [&first, &second].map(|started| {
        matches!(
            started,
            Err(StartError::Other(Error::AlreadyRunning(id))) if id == "a"
        )
    });
    assert!(refused[0] != refused[1], "{first:?} {second:?}");
    world
        .until("a", |state| matches!(state, RunState::Running { .. }))
        .await;
    let third = world.start("a").await;
    assert!(
        matches!(third, Err(StartError::Other(Error::AlreadyRunning(_)))),
        "{third:?}"
    );
    assert_eq!(runs(&dir).len(), 1);
}

#[tokio::test]
async fn an_unknown_server_does_not_start() {
    let world = World::new().await;
    let result = world.start("nobody").await;
    assert!(
        matches!(result, Err(StartError::Other(Error::UnknownServer(_)))),
        "{result:?}"
    );
}

#[tokio::test]
async fn stop_all_stops_side_by_side() {
    let world = World::with_stop_limit(Duration::from_millis(100)).await;
    for id in ["a", "b", "c"] {
        world.add(id, if id == "c" { "--ignore-stop" } else { "" });
        world.run(id).await;
    }
    let supervisor = world.supervisor.clone();
    let stopping = tokio::spawn(async move { supervisor.stop_all().await });
    for id in ["a", "b"] {
        world.until(id, |state| *state == RunState::Stopped).await;
    }
    world
        .until("c", |state| {
            matches!(state, RunState::Stopping { overdue: true, .. })
        })
        .await;
    // It waits for the last one, and does not kill it.
    assert!(!stopping.is_finished());
    assert_eq!(world.supervisor.running(), ["c"]);
    world.supervisor.kill("c").unwrap();
    stopping.await.unwrap();
    assert!(world.supervisor.running().is_empty());
}

#[tokio::test]
async fn a_server_that_is_held_up_holds_up_no_other() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    let state = world.supervisor.state("a");
    // What the doc comment of `state` says not to do: this stops the call below.
    let borrowed = state.borrow();
    let call = |work: fn(&Supervisor)| {
        let supervisor = world.supervisor.clone();
        let (tell, done) = mpsc::channel();
        std::thread::spawn(move || {
            work(&supervisor);
            let _ = tell.send(());
        });
        done
    };
    let stop = call(|supervisor| supervisor.send("a", "stop").unwrap());
    assert!(stop.recv_timeout(Duration::from_millis(300)).is_err());
    let running = call(|supervisor| drop(supervisor.running()));
    assert!(running.recv_timeout(Duration::from_millis(300)).is_err());

    let other = call(|supervisor| drop(supervisor.state("b")));
    let other = other.recv_timeout(Duration::from_secs(10));
    drop(borrowed);
    other.unwrap();
    for held in [stop, running] {
        held.recv_timeout(PATIENCE).unwrap();
    }
    world.until("a", |state| *state == RunState::Stopped).await;
}

// ---- What is checked before

#[tokio::test]
async fn busy_port_blocks_start() {
    let world = World::new().await;
    let port = free_port();
    let dir = world.add_with("a", "", port);
    let other = TcpListener::bind(("127.0.0.1", port)).unwrap();
    assert_eq!(world.problems("a").await, [Problem::PortBusy { port }]);
    // Without an address the server uses all of them, and this one is taken.
    std::fs::write(
        dir.join("server.properties"),
        format!("server-port={port}\nserver-ip=\n"),
    )
    .unwrap();
    assert_eq!(world.problems("a").await, [Problem::PortBusy { port }]);
    // Another address of this PC is free.
    std::fs::write(
        dir.join("server.properties"),
        format!("server-port={port}\nserver-ip=127.0.0.2\n"),
    )
    .unwrap();
    assert!(runs(&dir).is_empty());
    assert_eq!(world.now("a"), RunState::Stopped);
    world.start("a").await.unwrap();
    drop(other);
}

#[tokio::test]
async fn a_port_of_our_own_server_is_told_by_name() {
    let world = World::new().await;
    let port = free_port();
    // It has not opened the port yet.
    world.add_with("a", "--ready-after 60000", port);
    let second = world.add_with("b", "", port);
    world.start("a").await.unwrap();
    let used = Problem::PortUsedBy {
        port,
        server: "서버 a".to_string(),
    };
    assert_eq!(world.problems("b").await, [used]);
    assert!(runs(&second).is_empty());

    world.supervisor.kill("a").unwrap();
    world.until("a", |state| *state == RunState::Stopped).await;
    world.run("b").await;
}

#[tokio::test]
async fn low_memory_can_be_overridden() {
    let world = World::new().await;
    let dir = world.add("a", "");
    // Java takes some beside the 2048 the server is given.
    let need_mb = 2048 + JAVA_OWN_MB;
    for free_mb in [1000, need_mb - 1] {
        world.free_mb.store(free_mb, Ordering::SeqCst);
        let low = Problem::LowMemory { need_mb, free_mb };
        assert_eq!(world.problems("a").await, [low]);
    }
    assert!(runs(&dir).is_empty());
    world.supervisor.start("a", true).await.unwrap();
    // A restart does not ask again.
    world.supervisor.restart("a").await.unwrap();
}

#[tokio::test]
async fn that_low_memory_was_accepted_is_known_of_the_run_that_crashed() {
    let world = World::new().await;
    world.add("a", "");
    let accepted = |run| world.supervisor.ignored_low_memory("a", run);
    let last_run = || world.supervisor.state("a").borrow().last_run.unwrap();
    let crash = async || {
        world.supervisor.send("a", "exit 3").unwrap();
        let crashed = |state: &RunState| matches!(state, RunState::Crashed { .. });
        world.until("a", crashed).await;
        last_run()
    };
    world.run("a").await;
    let first = crash().await;
    assert!(!accepted(first), "nothing was asked");

    world.supervisor.start("a", true).await.unwrap();
    let running = |state: &RunState| matches!(state, RunState::Running { .. });
    world.until("a", running).await;
    let second = crash().await;
    assert!(accepted(second));
    assert!(!accepted(first));

    world.run("a").await;
    assert!(!accepted(second) && !accepted(last_run()), "it is over");
}

#[tokio::test]
async fn how_a_server_ends_that_was_told_to_stop_is_told_apart_from_a_crash() {
    let world = World::new().await;
    world.add("a", "");
    let ended = |now: &mcsm_core::run::RunSnapshot| now.state.is_off() && now.last_run.is_some();
    let mut state = world.supervisor.state("a");
    for (command, asked) in [("exit 3", false), ("stop", true)] {
        world.run("a").await;
        world.supervisor.send("a", command).unwrap();
        let now = state.wait_for(ended).await.unwrap().clone();
        assert_eq!(now.asked, asked, "{command}: {now:?}");
    }
    world.add("b", "--stop-code 1");
    world.run("b").await;
    world.supervisor.stop("b").await.unwrap();
    let now = world.supervisor.state("b").borrow().clone();
    assert!(matches!(now.state, RunState::Crashed { .. }), "{now:?}");
    assert!(now.asked && !now.killed);
}

#[tokio::test]
async fn every_problem_is_told_at_once() {
    let world = World::new().await;
    let missing = world.dir.path().join("no java").join("java.exe");
    let mut server = config("a", "");
    server.java = JavaChoice::Custom {
        path: missing.clone(),
    };
    let dir = world.add_config(&server, free_port());
    std::fs::remove_file(dir.join("server.jar")).unwrap();
    std::fs::write(dir.join("eula.txt"), "eula=false\n").unwrap();
    let expected = [
        Problem::FilesMissing {
            file: "server.jar".to_string(),
        },
        Problem::EulaNotAccepted,
        Problem::JavaMissing { path: missing },
    ];
    assert_eq!(world.problems("a").await, expected);

    std::fs::remove_file(dir.join("eula.txt")).unwrap();
    assert_eq!(world.problems("a").await, expected);
    assert!(!dir.join("eula.txt").exists());
}

#[tokio::test]
async fn an_eula_file_that_is_too_large_is_not_read() {
    let world = World::new().await;
    let dir = world.add("a", "");
    let text = format!("eula=true\n#{}", "x".repeat(64 * 1024));
    std::fs::write(dir.join("eula.txt"), text).unwrap();
    let result = world.start("a").await;
    assert!(
        matches!(&result, Err(StartError::Other(Error::Io { source, .. }))
            if source.kind() == std::io::ErrorKind::FileTooLarge),
        "{result:?}"
    );
}

/// A server that needs a file against the hole in Log4j, the name of that file and
/// what it has to hold.
fn old_server(kind: ServerKind, game: &str) -> (ServerConfig, &'static str, &'static [u8]) {
    let mut server = config("a", "");
    server.kind = kind;
    server.game = game.to_string();
    match log4j_fix(kind, game) {
        Some(Log4jFix::ConfigFile { name, text }) => (server, name, text.as_bytes()),
        other => panic!("{other:?}"),
    }
}

/// Without it an old server would run with the hole in its Log4j open.
#[tokio::test]
async fn the_log4j_file_is_written_before_each_start() {
    for (kind, game) in [
        (ServerKind::Forge, "1.7.10"),
        (ServerKind::Vanilla, "1.12.2"),
    ] {
        let world = World::new().await;
        let (server, name, text) = old_server(kind, game);
        let dir = world.add_config(&server, free_port());
        let file = dir.join(name);
        // One of the user by Mojang's name is the user's.
        let theirs = ["log4j2_17-111.xml", "log4j2_112-116.xml"].map(|name| dir.join(name));
        for theirs in &theirs {
            std::fs::write(theirs, "<theirs/>").unwrap();
        }

        world.run("a").await;
        assert_eq!(std::fs::read(&file).unwrap(), text, "{game}");
        world.supervisor.stop("a").await.unwrap();

        // As it is, it is left alone.
        let written = std::fs::metadata(&file).unwrap().modified().unwrap();
        world.run("a").await;
        let now = std::fs::metadata(&file).unwrap().modified().unwrap();
        assert_eq!(now, written);
        world.supervisor.stop("a").await.unwrap();

        // Shorter, of the same length and longer.
        let longer = [text, b" "].concat();
        for other in [&b""[..], &vec![b' '; text.len()], &longer] {
            std::fs::write(&file, other).unwrap();
            world.run("a").await;
            assert_eq!(std::fs::read(&file).unwrap(), text, "{game}");
            world.supervisor.stop("a").await.unwrap();
        }
        for theirs in &theirs {
            assert_eq!(std::fs::read(theirs).unwrap(), b"<theirs/>");
        }
        assert_eq!(world.http.received_requests().await.unwrap().len(), 0);
    }
}

#[tokio::test]
async fn a_link_in_the_place_of_the_log4j_file_is_replaced() {
    let world = World::new().await;
    let (server, name, text) = old_server(ServerKind::Forge, "1.7.10");
    let dir = world.add_config(&server, free_port());
    let file = dir.join(name);
    let outside = world.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    // With the right bytes, too: they could be others by the time they are read.
    std::fs::write(outside.join("same"), text).unwrap();
    std::fs::write(outside.join("other"), "other").unwrap();
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&file, &outside])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let is_plain = || std::fs::symlink_metadata(&file).unwrap().is_file();

    world.run("a").await;
    assert!(is_plain());
    assert_eq!(std::fs::read(&file).unwrap(), text);
    world.supervisor.stop("a").await.unwrap();

    // Links to files, where Windows lets a test make them.
    for to in ["same", "other"] {
        std::fs::remove_file(&file).unwrap();
        if std::os::windows::fs::symlink_file(outside.join(to), &file).is_err() {
            break;
        }
        world.run("a").await;
        assert!(is_plain(), "{to}");
        assert_eq!(std::fs::read(&file).unwrap(), text);
        world.supervisor.stop("a").await.unwrap();
    }
    assert_eq!(std::fs::read(outside.join("same")).unwrap(), text);
    assert_eq!(std::fs::read(outside.join("other")).unwrap(), b"other");
}

#[tokio::test]
async fn a_server_does_not_start_if_the_log4j_file_cannot_be_written() {
    let world = World::new().await;
    let (server, name, _) = old_server(ServerKind::Forge, "1.7.10");
    let dir = world.add_config(&server, free_port());
    let file = dir.join(name);
    std::fs::create_dir(&file).unwrap();
    std::fs::write(file.join("kept"), "").unwrap();
    let problem = Problem::Log4jFile {
        file: name.to_string(),
    };

    assert_eq!(world.problems("a").await, [problem]);
    assert!(file.join("kept").exists());
    assert!(runs(&dir).is_empty());
    assert_eq!(world.now("a"), RunState::Stopped);

    std::fs::remove_dir_all(&file).unwrap();
    world.run("a").await;
}

#[tokio::test]
async fn a_missing_argument_file_of_the_user_blocks_start() {
    let world = World::new().await;
    let dir = world.add("a", "-Da=1 @flags/mine.txt");
    let missing = Problem::FilesMissing {
        file: "flags/mine.txt".to_string(),
    };
    assert_eq!(world.problems("a").await, [missing]);
    std::fs::create_dir(dir.join("flags")).unwrap();
    std::fs::write(dir.join("flags/mine.txt"), "").unwrap();
    world.run("a").await;
}

#[tokio::test]
async fn a_chosen_java_runs_the_server() {
    let world = World::new().await;
    let mut server = config("a", "");
    server.java = JavaChoice::Custom {
        path: java_exe(&world.paths),
    };
    // No Java of this version is there to be found.
    server.java_major = 17;
    world.add_config(&server, free_port());
    world.run("a").await;
}

#[tokio::test]
async fn a_link_out_of_the_folder_is_refused() {
    let world = World::new().await;
    let mut server = config("a", "");
    server.launch = LaunchSpec::ArgFiles {
        files: vec!["link/args.txt".to_string()],
    };
    let dir = world.add_config(&server, free_port());
    let outside = world.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("args.txt"), "").unwrap();
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&dir.join("link"), &outside])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let result = world.start("a").await;
    assert!(
        matches!(result, Err(StartError::Other(Error::BadAnswer { .. }))),
        "{result:?}"
    );
}

/// Java's launcher does not open a jar whose whole path is longer than 259: that is
/// `\server.jar` in a folder of 248.
#[tokio::test]
async fn a_folder_that_is_too_long_is_told() {
    let world = World::new().await;
    let long = |units: usize| {
        let mut dir = std::fs::canonicalize(world.dir.path()).unwrap();
        dir.push(units.to_string());
        // The prefix of the resolved path does not count.
        let left = units + 4 - dir.as_os_str().len();
        dir.push("d".repeat(left / 2 - 1));
        dir.push("e".repeat(left - left / 2 - 1));
        dir
    };
    let fits = long(248);
    world.add_at(&fits, &config("fits", ""), free_port());
    world.run("fits").await;

    for units in [249, 258, 259, 300] {
        let dir = long(units);
        let id = format!("a{units}");
        world.add_at(&dir, &config(&id, ""), free_port());
        let result = world.start(&id).await;
        assert!(
            matches!(&result, Err(StartError::Other(Error::PathTooLong(told)))
                if std::fs::canonicalize(told).unwrap() == dir),
            "{units}: {result:?}"
        );
        assert_eq!(world.now(&id), RunState::Stopped);
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }
    world.supervisor.stop("fits").await.unwrap();
    std::fs::remove_dir_all(fits.parent().unwrap()).unwrap();
}

/// A server whose Java is not there, and whose publisher never answers.
async fn downloading(world: &World) -> PathBuf {
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(600)))
        .mount(&world.http)
        .await;
    let mut server = config("a", "");
    server.java_major = 21;
    world.add_config(&server, free_port())
}

async fn asked(world: &World) {
    let start = Instant::now();
    while world.http.received_requests().await.unwrap().is_empty() {
        assert!(start.elapsed() < PATIENCE, "no Java was asked for");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn stop_and_kill_cancel_a_start_that_downloads_java() {
    for kill in [false, true] {
        let world = World::new().await;
        let dir = downloading(&world).await;
        let supervisor = world.supervisor.clone();
        let starting = tokio::spawn(async move { supervisor.start("a", false).await });
        asked(&world).await;

        if kill {
            world.supervisor.kill("a").unwrap();
        } else {
            world.supervisor.stop("a").await.unwrap();
        }

        let result = tokio::time::timeout(PATIENCE, starting).await;
        let result = result.unwrap().unwrap();
        assert!(
            matches!(result, Err(StartError::Other(Error::Cancelled))),
            "{result:?}"
        );
        assert_eq!(world.now("a"), RunState::Stopped);
        assert!(runs(&dir).is_empty());
        world.ctx.store.forget("a").unwrap();
    }
}

#[tokio::test]
async fn a_start_that_is_let_go_can_be_made_again() {
    let world = World::new().await;
    downloading(&world).await;
    tokio::select! {
        result = world.start("a") => panic!("{result:?}"),
        () = asked(&world) => {}
    }
    let java = world.paths.java.join("mojang-21-jre").join("bin");
    std::fs::create_dir_all(&java).unwrap();
    std::fs::write(java.join("java.exe"), fake_server()).unwrap();
    world.run("a").await;
    world.supervisor.stop("a").await.unwrap();
}

#[tokio::test]
async fn a_start_asks_for_java_anew_when_the_one_there_does_not_run() {
    let world = World::new().await;
    world.add("a", "");
    let list = java_exe(&world.paths).with_file_name("../mcsm-files");
    std::fs::write(list, "lib/gone\n").unwrap();

    // No publisher has it here, so it is started with it all the same.
    world.run("a").await;

    assert!(!world.http.received_requests().await.unwrap().is_empty());
    world.supervisor.stop("a").await.unwrap();
}

/// Why a server ended says nothing of its Java.
#[tokio::test]
async fn a_server_that_ended_badly_does_not_have_java_got_anew() {
    let world = World::new().await;
    let dir = world.add("a", "--exit-before-ready");
    world.start("a").await.unwrap();
    world.until("a", RunState::is_off).await;

    world.start("a").await.unwrap();
    world.until("a", RunState::is_off).await;

    assert_eq!(
        runs(&dir)
            .iter()
            .filter(|(what, _)| what == "start")
            .count(),
        2
    );
    assert!(world.http.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_running_server_stays_listed() {
    let world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    let store = &world.ctx.store;
    for refused in [store.trash("a"), store.forget("a")] {
        assert!(
            matches!(refused, Err(Error::AlreadyRunning(_))),
            "{refused:?}"
        );
    }
    assert!(dir.exists());
    // What is changed now counts from the next start on.
    let mut changed = config("a", "");
    changed.memory_mb = 1024;
    store.update(&changed).unwrap();
    world.supervisor.stop("a").await.unwrap();
    store.forget("a").unwrap();
}

// ---- The console

#[tokio::test]
async fn korean_round_trip() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    world.supervisor.send("a", "echo 안녕하세요").unwrap();
    let answer = world.line("a", "안녕하세요").await;
    let typed = world.line("a", "echo 안녕하세요").await;
    assert_eq!((typed.level, answer.level), (Level::Input, Level::Info));
    assert!(typed.seq < answer.seq);
}

#[tokio::test]
async fn console_keeps_5000_lines() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    world.supervisor.send("a", "lines 6000").unwrap();
    world.line("a", "line 6000").await;
    let (lines, _) = world.supervisor.console("a");
    assert_eq!(lines.len(), 5000);
    assert_eq!(lines[0].text, "line 1001");
    assert!(lines.windows(2).all(|two| two[0].seq + 1 == two[1].seq));
}

/// A server that is taken off the list gives back what it printed, also while
/// someone still listens, and begins with nothing when it is listed again.
#[tokio::test]
async fn a_removed_server_gives_its_console_back() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    world.supervisor.send("a", "lines 3000").unwrap();
    let last = world.line("a", "line 3000").await.seq;
    world.supervisor.stop("a").await.unwrap();
    world.until("a", |state| *state == RunState::Stopped).await;
    let (lines, mut listener) = world.supervisor.console("a");
    assert!(lines.len() > 3000);

    world.supervisor.removed("a");
    assert!(world.supervisor.console("a").0.is_empty());
    // Who listened is told what waited, and then that it is over.
    let over = async { while !matches!(listener.recv().await, Err(RecvError::Closed)) {} };
    tokio::time::timeout(PATIENCE, over).await.unwrap();

    // Listed again, it runs as before, and its lines are its own.
    world.run("a").await;
    world.supervisor.send("a", "lines 3").unwrap();
    let again = world.line("a", "line 3").await.seq;
    assert!(again > last, "the numbers go on");
    let (lines, _) = world.supervisor.console("a");
    assert!(lines.len() < 100 && !texts(&lines).contains(&"line 3000"));
}

/// One that runs keeps what it printed: it is not let go of.
#[tokio::test]
async fn a_running_server_keeps_its_console() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    world.supervisor.send("a", "lines 10").unwrap();
    world.line("a", "line 10").await;
    world.supervisor.removed("a");
    let (lines, _) = world.supervisor.console("a");
    assert!(texts(&lines).contains(&"line 10"));
}

/// What `Supervisor::console` tells a listener to do that was too slow.
#[tokio::test]
async fn a_listener_that_lagged_can_start_over() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    let (_, mut slow) = world.supervisor.console("a");
    world.supervisor.send("a", "lines 3000").unwrap();
    world.line("a", "line 3000").await;
    assert!(matches!(slow.recv().await, Err(RecvError::Lagged(_))));

    let (lines, mut more) = world.supervisor.console("a");
    assert_eq!(lines.last().unwrap().text, "line 3000");
    assert!(lines.windows(2).all(|two| two[0].seq + 1 == two[1].seq));
    // Nor is there a gap to the ones that follow.
    world.supervisor.send("a", "echo more").unwrap();
    let last = lines.last().unwrap().seq;
    for (seq, text) in [(last + 1, "echo more"), (last + 2, "more")] {
        let line = tokio::time::timeout(PATIENCE, more.recv()).await;
        let line = line.unwrap().unwrap();
        assert_eq!((line.seq, line.text.as_str()), (seq, text));
    }
}

#[tokio::test]
async fn a_flood_does_not_block_the_server() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    // Someone who listens but never reads.
    let (_, _idle) = world.supervisor.console("a");
    world.supervisor.send("a", "lines 300000").unwrap();
    tokio::time::timeout(2 * PATIENCE, world.supervisor.stop("a"))
        .await
        .unwrap()
        .unwrap();
    let (lines, _) = world.supervisor.console("a");
    assert_eq!(lines.len(), 5000);
    // Everything it printed was read before it counted as stopped.
    assert!(lines.last().unwrap().text.ends_with("Stopping the server"));
}

#[tokio::test]
async fn a_long_line_is_cut() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    world.supervisor.send("a", "long 100000").unwrap();
    world.supervisor.send("a", "echo after").unwrap();
    world.line("a", "after").await;
    let (lines, _) = world.supervisor.console("a");
    let longest = lines.iter().map(|line| line.text.len()).max();
    assert_eq!(longest, Some(16 * 1024));
}

#[tokio::test]
async fn a_level_lasts_until_the_next_tag() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    for (text, level) in [
        ("[12:00:00] [Server thread/WARN]: slow", Level::Warn),
        ("    at a.b.C(D.java:1)", Level::Warn),
        ("[12:00:00 ERROR]: broken", Level::Error),
        ("java.lang.Exception: [Server thread/INFO]", Level::Error),
        ("[12:00:00 INFO]: fine", Level::Info),
    ] {
        world.supervisor.send("a", &format!("echo {text}")).unwrap();
        assert_eq!(world.line("a", text).await.level, level, "{text}");
    }
}

#[tokio::test]
async fn send_takes_one_line() {
    let world = World::new().await;
    world.add("a", "");
    let early = world.supervisor.send("a", "list");
    assert!(matches!(early, Err(Error::NotRunning(_))), "{early:?}");
    world.run("a").await;
    for bad in ["say a\nstop", "say a\rstop", "a\u{1b}[0m", "a\0", "a\u{85}"] {
        let refused = world.supervisor.send("a", bad);
        assert!(matches!(refused, Err(Error::BadValue { .. })), "{bad:?}");
    }
    let (lines, _) = world.supervisor.console("a");
    assert!(lines.iter().all(|line| line.level != Level::Input));
    assert!(matches!(world.now("a"), RunState::Running { .. }));
}

/// Another server is put into the folder while the Java is being downloaded, or
/// whatever else holds up a start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_was_exchanged_is_not_started() {
    let world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    world.supervisor.stop("a").await.unwrap();
    let started = runs(&dir).len();
    let written = std::fs::read_to_string(dir.join("server.json")).unwrap();
    let mut other: serde_json::Value = serde_json::from_str(&written).unwrap();
    other["id"] = "b".into();
    std::fs::write(dir.join("server.json"), other.to_string()).unwrap();
    let refused = world.start("a").await;
    assert!(
        matches!(refused, Err(StartError::Other(Error::OtherServer(_)))),
        "{refused:?}"
    );
    assert_eq!(runs(&dir).len(), started);
    assert_eq!(world.now("a"), RunState::Stopped);
}

// ---- What outlives the app

/// What friends are carried to is asked of this.
#[tokio::test]
async fn a_port_is_the_servers_only_while_its_own_process_has_it() {
    let world = World::new().await;
    let port = free_port();
    // As some installations of Java do: the one that listens was started by it.
    let args = format!("--wrap --silent --port {port} --answer-when loaded");
    let dir = world.add_with("a", &args, port);
    std::fs::write(dir.join("loaded"), "").unwrap();
    world.run("a").await;
    let at = SocketAddr::from(([127, 0, 0, 1], port));
    let run = world.supervisor.state("a").borrow().run;
    let of = |run| world.supervisor.process_of_server("a", run);
    let server = of(run).unwrap();

    assert!(of(run.map(|run| run + 1)).is_none(), "another run");
    assert!(world.supervisor.process_of_server("none", run).is_none());
    let ours = TcpStream::connect(at).unwrap();
    let holders = Holders::read();
    assert!(holders.takes(server, at, Proto::Tcp));
    assert!(holders.serves(server, at, ours.local_addr().unwrap()));
    // A port of this test, which no server started.
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let other = other.local_addr().unwrap();
    assert!(!holders.takes(server, other, Proto::Tcp));
    // A later start of the app, which knows it from its record.
    let later = Supervisor::new(world.ctx.clone());
    assert_eq!(later.process_of_server("a", None), Some(server));

    drop(ours);
    world.supervisor.stop("a").await.unwrap();
    assert!(of(run).is_none(), "the run is over");
    let _taken = TcpListener::bind(("127.0.0.1", port)).unwrap();
    assert!(!Holders::read().takes(server, at, Proto::Tcp));
}

#[tokio::test]
async fn orphan_is_found() {
    let world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    // Watched, so it is none.
    assert_eq!(world.supervisor.orphans(), []);

    let later = Supervisor::new(world.ctx.clone());
    let found = later.orphans();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].server_id, "a");
    assert_eq!(found[0].pid, pid(&dir).await);
    assert!(found[0].started <= SystemTime::now());

    let record = std::fs::read_to_string(world.run_json()).unwrap();
    let mut other: serde_json::Value = serde_json::from_str(&record).unwrap();
    let started = &mut other[0]["started"];
    *started = (started.as_u64().unwrap() - 1).into();
    std::fs::write(world.run_json(), other.to_string()).unwrap();
    assert_eq!(later.orphans(), []);

    std::fs::write(world.run_json(), "{").unwrap();
    assert_eq!(later.orphans(), []);
    // Kept under another name, so now there is none.
    assert!(!world.run_json().exists());
    assert_eq!(later.orphans(), []);
}

#[tokio::test]
async fn a_server_outlives_its_supervisor() {
    let mut world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    world.start_app_anew();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(is_running(&world));

    let orphans = world.supervisor.orphans();
    assert_eq!(orphans.len(), 1);
    // Two would damage the world.
    let second = world.start("a").await;
    assert!(
        matches!(second, Err(StartError::Other(Error::AlreadyRunning(_)))),
        "{second:?}"
    );

    // The number went to another program: that one is left alone.
    let other = Orphan {
        started: orphans[0].started - Duration::from_secs(1),
        ..orphans[0].clone()
    };
    world.supervisor.kill_orphan(&other).unwrap();
    assert!(is_running(&world));

    world.supervisor.kill_orphan(&orphans[0]).unwrap();
    gone(&world).await;
    assert_eq!(world.supervisor.orphans(), []);
    world.start("a").await.unwrap();
}

#[tokio::test]
async fn a_left_server_has_a_state_of_its_own_until_it_ends() {
    let mut world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    world.start_app_anew();
    // From the first look on, before anyone asked for what was left.
    let since = match world.now("a") {
        RunState::Left { since } => since,
        other => panic!("{other:?}"),
    };
    assert_eq!(since, world.supervisor.orphans()[0].started);
    assert_eq!(world.supervisor.world("a").as_deref(), Some("world"));
    let server = world.ctx.store.servers().remove(0);
    let Listed::Ok(server) = server else {
        panic!("{server:?}");
    };
    assert!(world.supervisor.in_use(&server));
    // Whatever it is called in the list by now.
    let mut other = server.clone();
    other.config.id = "b".to_string();
    assert!(world.supervisor.in_use(&other));

    // Nothing is told to it, and nothing waits for it.
    assert!(world.start("a").await.is_err());
    assert_eq!(world.supervisor.running(), [""; 0]);
    let quitting = async {
        world.supervisor.stop("a").await.unwrap();
        world.supervisor.stop_all().await;
    };
    tokio::time::timeout(Duration::from_secs(5), quitting)
        .await
        .unwrap();
    assert!(is_running(&world));
    assert_eq!(world.now("a"), RunState::Left { since });

    std::fs::write(dir.join("end-of-test"), "").unwrap();
    world.until("a", |state| *state == RunState::Stopped).await;
    assert!(!world.supervisor.in_use(&server));
    std::fs::remove_file(dir.join("end-of-test")).unwrap();
    world.run("a").await;
}

/// Who waits for a server that was left goes with the supervisor, at once, whether or
/// not the server goes on.
#[tokio::test]
async fn nothing_of_a_supervisor_that_is_gone_waits_for_what_was_left() {
    let mut world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    let (over, is_over) = mpsc::channel();
    let options = Options {
        on_thread: Arc::new(move |work| {
            let over = over.clone();
            std::thread::spawn(move || {
                work();
                over.send(()).unwrap();
            });
            Ok(())
        }),
        ..options()
    };
    world.supervisor = supervisor(&world.ctx, &world.free_mb, options);
    assert!(matches!(world.now("a"), RunState::Left { .. }));
    is_over
        .recv_timeout(Duration::from_millis(300))
        .expect_err("nobody waits for it");
    world.start_app_anew();
    is_over.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(is_running(&world));
}

/// Windows can have no thread left. Who heard of the server before hears of its end all the
/// same, whether or not there is a thread again, and without asking anew.
#[tokio::test]
async fn a_left_server_without_a_thread_to_wait_for_it_is_followed_later() {
    let mut world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    let has_threads = Arc::new(AtomicBool::new(false));
    // How many threads have begun to wait, and how many are through with it.
    let (begun, over) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    let (has, begins, ends) = (has_threads.clone(), begun.clone(), over.clone());
    let options = Options {
        on_thread: Arc::new(move |work| {
            if !has.load(Ordering::SeqCst) {
                return Err(std::io::ErrorKind::OutOfMemory.into());
            }
            let (begins, ends) = (begins.clone(), ends.clone());
            std::thread::spawn(move || {
                begins.fetch_add(1, Ordering::SeqCst);
                work();
                ends.fetch_add(1, Ordering::SeqCst);
            });
            Ok(())
        }),
        ..options()
    };
    // Also what was left is not known at first.
    let record = std::fs::read(world.run_json()).unwrap();
    std::fs::remove_file(world.run_json()).unwrap();
    std::fs::create_dir(world.run_json()).unwrap();
    world.supervisor = supervisor(&world.ctx, &world.free_mb, options.clone());
    let mut state = world.supervisor.state("a");
    assert_eq!(state.borrow().state, RunState::Unknown);
    std::fs::remove_dir(world.run_json()).unwrap();
    std::fs::write(world.run_json(), &record).unwrap();
    until(&mut state, |state| matches!(state, RunState::Left { .. })).await;
    std::fs::write(dir.join("end-of-test"), "").unwrap();
    until(&mut state, |state| *state == RunState::Stopped).await;

    // And once there is a thread, that waits.
    std::fs::remove_file(dir.join("end-of-test")).unwrap();
    world.start_app_anew();
    world.run("a").await;
    world.supervisor = supervisor(&world.ctx, &world.free_mb, options);
    let mut state = world.supervisor.state("a");
    assert!(matches!(state.borrow().state, RunState::Left { .. }));
    has_threads.store(true, Ordering::SeqCst);
    let counts = async |count: &AtomicU32| {
        let start = Instant::now();
        while count.load(Ordering::SeqCst) == 0 {
            assert!(start.elapsed() < PATIENCE, "no thread does it");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    counts(&begun).await;
    assert_eq!(over.load(Ordering::SeqCst), 0, "it does not wait");
    std::fs::write(dir.join("end-of-test"), "").unwrap();
    until(&mut state, |state| *state == RunState::Stopped).await;
    counts(&over).await;
    assert_eq!(begun.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_left_server_that_is_ended_is_off_at_once() {
    let mut world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    world.start_app_anew();
    let orphan = world.supervisor.orphans().remove(0);
    assert!(matches!(world.now("a"), RunState::Left { .. }));
    world.supervisor.kill_orphan(&orphan).unwrap();
    assert_eq!(world.now("a"), RunState::Stopped);
}

#[tokio::test]
async fn nothing_is_known_of_a_server_until_the_record_was_read() {
    let mut world = World::new().await;
    world.add("a", "");
    world.add("b", "");
    world.run("a").await;
    let record = std::fs::read(world.run_json()).unwrap();
    std::fs::remove_file(world.run_json()).unwrap();
    std::fs::create_dir(world.run_json()).unwrap();
    world.start_app_anew();
    for id in ["a", "b"] {
        assert_eq!(world.now(id), RunState::Unknown);
        assert!(world.start(id).await.is_err());
        assert_eq!(world.now(id), RunState::Unknown);
    }
    for listed in world.ctx.store.servers() {
        let Listed::Ok(server) = listed else {
            panic!("{listed:?}");
        };
        assert!(world.supervisor.in_use(&server));
    }

    std::fs::remove_dir(world.run_json()).unwrap();
    std::fs::write(world.run_json(), record).unwrap();
    world
        .until("a", |state| matches!(state, RunState::Left { .. }))
        .await;
    world.until("b", |state| *state == RunState::Stopped).await;
}

#[tokio::test]
async fn only_a_recorded_process_is_ended_as_an_orphan() {
    let mut world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    let real = Supervisor::new(world.ctx.clone()).orphans().remove(0);
    let named_wrongly = Orphan {
        server_id: "b".to_string(),
        ..real.clone()
    };
    // Watched, whatever it is called.
    let refused = world.supervisor.kill_orphan(&named_wrongly);
    assert!(
        matches!(refused, Err(Error::AlreadyRunning(_))),
        "{refused:?}"
    );

    world.start_app_anew();
    let refused = world.supervisor.kill_orphan(&named_wrongly);
    assert!(matches!(refused, Err(Error::NotRunning(_))), "{refused:?}");
    std::fs::remove_file(world.run_json()).unwrap();
    let refused = world.supervisor.kill_orphan(&real);
    assert!(matches!(refused, Err(Error::NotRunning(_))), "{refused:?}");
    assert!(is_running(&world));
}

#[tokio::test]
async fn no_server_starts_that_could_not_be_recorded() {
    let world = World::new().await;
    let dir = world.add("a", "");
    std::fs::create_dir(world.run_json()).unwrap();
    let result = world.start("a").await;
    assert!(
        matches!(result, Err(StartError::Other(Error::Io { .. }))),
        "{result:?}"
    );
    assert_eq!(world.now("a"), RunState::Stopped);
    assert!(runs(&dir).is_empty());
    std::fs::remove_dir(world.run_json()).unwrap();
    world.run("a").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_that_failed_is_made_up_for() {
    let (world, gate) = World::held_at(Step::Launching).await;
    world.add("a", "");
    let supervisor = world.supervisor.clone();
    let starting = tokio::spawn(async move { supervisor.start("a", false).await });
    gate.wait();
    // It could be written a moment ago.
    let _ = std::fs::remove_file(world.run_json());
    std::fs::create_dir(world.run_json()).unwrap();
    gate.open();
    starting.await.unwrap().unwrap();
    world
        .until("a", |state| matches!(state, RunState::Running { .. }))
        .await;

    std::fs::remove_dir(world.run_json()).unwrap();
    file(&world.run_json()).await;
    assert_eq!(Supervisor::new(world.ctx.clone()).orphans().len(), 1);
}

#[tokio::test]
async fn a_damaged_record_is_kept_aside() {
    let world = World::new().await;
    world.add("a", "");
    for (name, text) in [("run.damaged-1.json", "{"), ("run.damaged-2.json", "[1]")] {
        std::fs::write(world.run_json(), text).unwrap();
        world.run("a").await;
        world.supervisor.stop("a").await.unwrap();
        let kept = std::fs::read_to_string(world.paths.state.join(name));
        assert_eq!(kept.unwrap(), text);
    }
}

#[tokio::test]
async fn a_record_that_cannot_be_read_is_not_taken_for_empty() {
    let world = World::new().await;
    world.add("a", "");
    std::fs::create_dir(world.run_json()).unwrap();
    let store = &world.ctx.store;
    let unreadable = |result: Result<()>| {
        assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
    };
    unreadable(store.forget("a"));
    unreadable(store.trash("a"));
    unreadable(store.add(&world.paths.servers.join("b"), &config("b", "")));
    assert!(!world.paths.servers.join("b").exists());
    std::fs::remove_dir(world.run_json()).unwrap();
    store.forget("a").unwrap();
}

#[tokio::test]
async fn the_folder_of_an_orphan_is_not_listed_again() {
    let mut world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    std::fs::write(world.paths.state.join("servers.json"), "[]").unwrap();
    std::fs::remove_file(dir.join("server.json")).unwrap();
    world.start_app_anew();
    let add = |dir: &Path| world.ctx.store.add(dir, &config("b", ""));
    for near in [&dir, &dir.join("in it"), dir.parent().unwrap()] {
        let refused = add(near);
        assert!(
            matches!(refused, Err(Error::AlreadyRunning(_))),
            "{refused:?}"
        );
        assert!(!near.join("server.json").exists());
    }
    assert!(!dir.join("in it").exists());

    std::fs::write(dir.join("end-of-test"), "").unwrap();
    gone(&world).await;
    add(&dir).unwrap();
}

#[tokio::test]
async fn a_folder_whose_server_still_runs_is_not_adopted() {
    let mut world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    let mut old_state = world.supervisor.state("a");
    // The list is lost, and the server runs on.
    std::fs::write(world.paths.state.join("servers.json"), "[]").unwrap();
    world.start_app_anew();
    let before = std::fs::read(dir.join("server.json")).unwrap();

    // Listing it again goes through `adopt`.
    let refused = world
        .ctx
        .store
        .relist(&dir, &mcsm_core::import::Seen::of(&dir).unwrap());
    assert!(
        matches!(refused, Err(Error::AlreadyRunning(_))),
        "{refused:?}"
    );
    assert_eq!(std::fs::read(dir.join("server.json")).unwrap(), before);
    assert_eq!(world.ctx.store.servers(), []);

    // Nor is anything added or written where it runs, or before that is known:
    // no Java is asked for.
    std::fs::remove_file(dir.join("server.json")).unwrap();
    let asked = world.http.received_requests().await.unwrap().len();
    let req = ImportRequest {
        dir: dir.clone(),
        name: "a".to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: "26.4.1".to_string(),
        build: None,
        memory_mb: 1024,
        java: JavaChoice::Auto,
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        eula_accepted: true,
        seen: mcsm_core::import::Seen::of(&dir).unwrap(),
    };
    let (tx, mut progress) = tokio::sync::mpsc::unbounded_channel();
    let added = import(&world.ctx, req, tx, CancellationToken::new()).await;
    assert!(matches!(added, Err(Error::AlreadyRunning(_))), "{added:?}");
    assert!(progress.try_recv().is_err());
    assert_eq!(world.http.received_requests().await.unwrap().len(), asked);
    assert!(!dir.join("server.json").exists());
    std::fs::write(dir.join("server.json"), &before).unwrap();

    // A copy of the folder is another server, with an id of its own.
    let copy = world.paths.servers.join("copy");
    std::fs::create_dir(&copy).unwrap();
    std::fs::write(copy.join("server.json"), &before).unwrap();
    let copied = world
        .ctx
        .store
        .relist(&copy, &mcsm_core::import::Seen::of(&copy).unwrap())
        .unwrap();
    assert_ne!(copied.config.id, "a");

    std::fs::write(dir.join("end-of-test"), "").unwrap();
    // The old supervisor finishes updating run.json before publishing the exit.
    until(&mut old_state, |state| {
        matches!(state, RunState::Stopped | RunState::Crashed { .. })
    })
    .await;
    assert_eq!(
        world
            .ctx
            .store
            .relist(&dir, &mcsm_core::import::Seen::of(&dir).unwrap())
            .unwrap()
            .config
            .id,
        "a"
    );
}

#[tokio::test]
async fn an_orphan_that_ends_meanwhile_is_ended() {
    let mut world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    world.start_app_anew();
    let exe = java_exe(&world.paths);
    // Between the look at the process and the one at the record.
    let end_it = move |step| {
        if step == Step::OrphanFound {
            std::fs::write(dir.join("end-of-test"), "").unwrap();
            let start = Instant::now();
            while std::fs::OpenOptions::new().write(true).open(&exe).is_err() {
                assert!(start.elapsed() < PATIENCE, "it still runs");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    let new = supervisor(
        &world.ctx,
        &world.free_mb,
        Options {
            on_step: Arc::new(end_it),
            ..options()
        },
    );
    world.supervisor = new;
    let orphan = world.supervisor.orphans().remove(0);
    world.supervisor.kill_orphan(&orphan).unwrap();
}

#[tokio::test]
async fn an_orphan_keeps_its_folder() {
    let mut world = World::new().await;
    let dir = world.add("a", "");
    world.run("a").await;
    world.start_app_anew();
    let held = |result: Result<()>| {
        assert!(
            matches!(result, Err(Error::AlreadyRunning(_))),
            "{result:?}"
        );
    };
    held(world.ctx.store.forget("a"));
    held(world.ctx.store.trash("a"));

    // The same folder in a list that was made anew, with an id of its own.
    let file = dir.join("server.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    config["id"] = "b".into();
    std::fs::write(&file, config.to_string()).unwrap();
    let list = serde_json::json!([{ "id": "b", "dir": dir }]);
    std::fs::write(world.paths.state.join("servers.json"), list.to_string()).unwrap();
    world.start_app_anew();
    let second = world.start("b").await;
    assert!(
        matches!(second, Err(StartError::Other(Error::AlreadyRunning(_)))),
        "{second:?}"
    );
    held(world.ctx.store.forget("b"));

    // It ends by itself, and nothing has to be told.
    std::fs::write(dir.join("end-of-test"), "").unwrap();
    gone(&world).await;
    std::fs::remove_file(dir.join("end-of-test")).unwrap();
    world.run("b").await;
    world.supervisor.stop("b").await.unwrap();
    world.ctx.store.forget("b").unwrap();
}

#[tokio::test]
async fn a_watched_server_is_not_ended_as_an_orphan() {
    let world = World::new().await;
    world.add("a", "");
    world.run("a").await;
    let orphan = Supervisor::new(world.ctx.clone()).orphans().remove(0);
    let refused = world.supervisor.kill_orphan(&orphan);
    assert!(
        matches!(refused, Err(Error::AlreadyRunning(_))),
        "{refused:?}"
    );
    assert!(is_running(&world));
}

// ---- Files that are replaced

/// Copies a world beside the one of the server, as after a yes to replacing it.
fn copied_world(world: &World, dir: &Path) -> Import {
    std::fs::create_dir_all(dir.join("world")).unwrap();
    std::fs::write(dir.join("world/level.dat"), "old").unwrap();
    let source = world.dir.path().join("from/world");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("level.dat"), "new").unwrap();
    let copied = world.ctx.store.with_server("a", |server| {
        let files = ServerFiles::open(server, false);
        let shown = files.list(&RelPath::root())?;
        let replace = OnConflict::Replace;
        files.copy_in(&[source], &RelPath::root(), replace, Some(&shown))
    });
    match copied.unwrap() {
        CopiedIn::Ready(import) => *import,
        CopiedIn::Conflicts(names) => panic!("{names:?}"),
    }
}

/// The names in the folder of a server that an import made for itself.
fn stages(dir: &Path) -> usize {
    let names = std::fs::read_dir(dir).unwrap().flatten();
    names
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".mcsm-"))
        .count()
}

/// The server is started, or started and stopped, while the files are copied.
#[tokio::test]
async fn a_world_is_not_replaced_after_a_start_since_the_question() {
    for stopped in [false, true] {
        let world = World::new().await;
        let dir = world.add("a", "");
        let import = copied_world(&world, &dir);
        assert_eq!(stages(&dir), 1);
        world.run("a").await;
        if stopped {
            world.supervisor.stop("a").await.unwrap();
        }
        let seen = Some((true, None));
        let done = world.supervisor.change_files("a", seen, |server, running| {
            ServerFiles::open(server, running).publish(import)
        });
        assert!(matches!(done, Err(Error::RunSince(_))), "{done:?}");
        let level = std::fs::read_to_string(dir.join("world/level.dat")).unwrap();
        assert_eq!(level, "old", "{stopped}");
        assert_eq!(stages(&dir), 0, "{stopped}");
    }
}

/// The other way round: nothing begins while the files are being exchanged.
#[tokio::test]
async fn a_server_is_kept_while_its_files_are_exchanged() {
    let world = World::new().await;
    world.add("a", "");
    let handle = tokio::runtime::Handle::current();
    let kept = |result: Result<()>| {
        assert!(matches!(result, Err(Error::Changing(_))), "{result:?}");
    };
    let started = world
        .supervisor
        .change_files("a", Some((true, None)), |_, running| {
            assert!(!running);
            kept(world.ctx.store.forget("a"));
            kept(world.ctx.store.trash("a"));
            let start = || handle.block_on(world.start("a"));
            Ok(std::thread::scope(|scope| {
                scope.spawn(start).join().unwrap()
            }))
        })
        .unwrap();
    assert!(
        matches!(started, Err(StartError::Other(Error::Changing(_)))),
        "{started:?}"
    );
    world.run("a").await;
    let running = world
        .supervisor
        .change_files("a", None, |_, running| Ok(running));
    assert!(running.unwrap());
}

// ---- The list of settings

/// The listed config of a server, as a screen reads it.
fn listed(world: &World, id: &str) -> ServerConfig {
    let servers = world.ctx.store.servers().into_iter();
    servers
        .filter_map(|listed| match listed {
            Listed::Ok(server) => Some(server.config),
            Listed::Broken { .. } => None,
        })
        .find(|config| config.id == id)
        .unwrap()
}

#[tokio::test]
async fn ready_event_rescans() {
    let world = World::new().await;
    let dir = world.add("a", "--ready-when go");
    let found = || discover(&dir, ServerKind::Paper).len();
    world.start("a").await.unwrap();
    assert!(!listed(&world, "a").settings_ready);
    assert_eq!(found(), 1);

    // A server writes the rest of its files before it is ready.
    std::fs::write(dir.join("bukkit.yml"), "a: 1\n").unwrap();
    std::fs::write(dir.join("go"), "").unwrap();
    world
        .until("a", |state| matches!(state, RunState::Running { .. }))
        .await;

    // Said before `Running` is, so that whoever sees that can rely on it.
    assert!(listed(&world, "a").settings_ready);
    assert_eq!(found(), 2);
}

#[tokio::test]
async fn ready_event_only_comes_from_a_server_that_runs() {
    let world = World::new().await;
    world.add("a", "--exit-before-ready");
    world.start("a").await.unwrap();
    world
        .until("a", |state| matches!(state, RunState::Crashed { .. }))
        .await;
    assert!(!listed(&world, "a").settings_ready);
}

#[tokio::test]
async fn ready_event_is_not_undone_by_an_old_config() {
    let world = World::new().await;
    world.add("a", "");
    // What a screen holds while the server starts.
    let mut held = listed(&world, "a");
    world.run("a").await;

    held.memory_mb = 1024;
    world.ctx.store.update(&held).unwrap();

    let now = listed(&world, "a");
    assert_eq!((now.memory_mb, now.settings_ready), (1024, true));
}

#[tokio::test]
async fn ready_event_that_cannot_be_written_does_not_stop_the_server() {
    let world = World::new().await;
    let dir = world.add("a", "--ready-when go");
    world.start("a").await.unwrap();
    std::fs::write(dir.join("server.json"), "{").unwrap();
    std::fs::write(dir.join("go"), "").unwrap();

    world
        .until("a", |state| matches!(state, RunState::Running { .. }))
        .await;

    assert_eq!(std::fs::read(dir.join("server.json")).unwrap(), b"{");
}

#[tokio::test]
async fn where_a_server_listens_is_that_of_the_run_or_of_the_next_start() {
    let world = World::new().await;
    let port = free_port();
    let dir = world.add_with("a", "", port);
    let settings = dir.join("server.properties");
    let listening = |id: &str| world.supervisor.listening(id).unwrap();
    let at = |ip: &str| Some(ip.parse::<std::net::IpAddr>().unwrap());
    assert_eq!(listening("a").0, port);

    world.run("a").await;
    let started_with = listening("a");
    std::fs::write(&settings, "server-ip=127.0.0.2\nserver-port=1234\n").unwrap();
    // What runs listens where it was told to when it started.
    assert_eq!(listening("a"), started_with);
    world.supervisor.stop("a").await.unwrap();

    for (text, port, ip) in [
        ("server-port=1234", 1234, at("0.0.0.0")),
        ("", 25565, at("0.0.0.0")),
        ("server-port=x\nserver-ip=", 25565, at("0.0.0.0")),
        ("server-ip=127.0.0.2", 25565, at("127.0.0.2")),
        ("server-ip=\\:\\:1", 25565, at("::1")),
        ("server-ip=fe80\\:\\:1%1", 25565, at("fe80::1")),
        // A name is looked up at a start only: who made the folder would hear of it.
        ("server-ip=localhost", 25565, None),
        // Windows picks a port then, which no one can tell before.
        ("server-port=0", 0, None),
    ] {
        std::fs::write(&settings, text).unwrap();
        assert_eq!(listening("a"), (port, ip), "{text}");
    }
    assert!(matches!(
        world.supervisor.listening("none"),
        Err(Error::UnknownServer(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_state_watch_keeps_each_live_state_with_its_run_number() {
    let world = World::new().await;
    let dir = world.add("a", "--ready-when ready --stop-when stop");
    let mut watch = world.supervisor.state("a");
    assert_eq!(watch.borrow().run, None);
    world.start("a").await.unwrap();

    for run in 1..=4 {
        let starting = watch.borrow_and_update().clone();
        assert!(matches!(starting.state, RunState::Starting { .. }));
        assert_eq!(starting.run, Some(run));

        std::fs::write(dir.join("ready"), "").unwrap();
        let running = tokio::time::timeout(
            PATIENCE,
            watch.wait_for(|snapshot| matches!(snapshot.state, RunState::Running { .. })),
        )
        .await
        .unwrap()
        .unwrap()
        .clone();
        assert_eq!(running.run, Some(run));
        std::fs::remove_file(dir.join("ready")).unwrap();

        world.supervisor.send("a", "stop").unwrap();
        let stopping = watch.borrow_and_update().clone();
        assert!(matches!(stopping.state, RunState::Stopping { .. }));
        assert_eq!(stopping.run, Some(run));
        std::fs::write(dir.join("stop"), "").unwrap();
        if run < 4 {
            let supervisor = world.supervisor.clone();
            let restart = tokio::spawn(async move { supervisor.restart("a").await });
            tokio::time::timeout(
                PATIENCE,
                watch.wait_for(|snapshot| {
                    match snapshot.state {
                        RunState::Stopping { .. } => assert_eq!(snapshot.run, Some(run)),
                        RunState::Stopped => assert_eq!(snapshot.run, None),
                        RunState::Starting { .. } => {
                            assert_eq!(snapshot.run, Some(run + 1));
                            return true;
                        }
                        _ => panic!("unexpected state during restart: {snapshot:?}"),
                    }
                    false
                }),
            )
            .await
            .unwrap()
            .unwrap();
            restart.await.unwrap().unwrap();
            std::fs::remove_file(dir.join("stop")).unwrap();
        }
    }

    world.supervisor.stop("a").await.unwrap();
    let stopped = watch.borrow_and_update().clone();
    assert_eq!(stopped.state, RunState::Stopped);
    assert_eq!(stopped.run, None);
}

#[tokio::test]
async fn a_command_for_a_run_that_is_over_never_reaches_the_next() {
    let world = World::new().await;
    world.add("a", "");
    let state = world.supervisor.state("a");
    assert_eq!(state.borrow().run, None);

    world.start("a").await.unwrap();
    let first = state.borrow().run.unwrap();
    world
        .until("a", |state| matches!(state, RunState::Running { .. }))
        .await;
    // It is the same run from the start to the end.
    assert_eq!(state.borrow().run, Some(first));
    world
        .seen("a", |overview| overview.run == Some(first))
        .await;

    // Typed for the first run, and taken only after a restart.
    world.supervisor.restart("a").await.unwrap();
    world
        .until("a", |state| matches!(state, RunState::Running { .. }))
        .await;
    let second = state.borrow().run.unwrap();
    assert!(second > first);
    assert!(matches!(
        world.supervisor.send_to("a", first, "echo late"),
        Err(Error::NotRunning(_))
    ));
    world
        .supervisor
        .send_to("a", second, "echo in time")
        .unwrap();
    world.line("a", "in time").await;
    let (lines, _) = world.supervisor.console("a");
    assert!(!lines.iter().any(|line| line.text.contains("late")));
    world
        .seen("a", |overview| overview.run == Some(second))
        .await;

    world.supervisor.stop("a").await.unwrap();
    assert_eq!(state.borrow().run, None);
    world.seen("a", |overview| overview.run.is_none()).await;
    assert!(matches!(
        world.supervisor.send_to("a", second, "echo late"),
        Err(Error::NotRunning(_))
    ));
}

// ---- What there is to see of a server

#[tokio::test]
async fn players_come_and_go() {
    let world = World::with(quick()).await;
    let dir = world.add("a", "");
    std::fs::write(
        dir.join("server.properties"),
        format!(
            "server-ip=127.0.0.1\nserver-port={}\nmax-players=9",
            free_port()
        ),
    )
    .unwrap();
    world.run("a").await;
    for line in [
        "c left the game",
        "a joined the game",
        "<a> x joined the game",
        "b joined the game",
        "a joined the game",
    ] {
        world.log("a", line);
    }
    let seen = world.seen("a", |now| now.players.names.len() == 2).await;
    assert_eq!(seen.players.names, ["a", "b"]);
    // Without an answer of the server the names are counted.
    assert_eq!((seen.players.online, seen.players.max), (2, 9));
    world.log("a", "a left the game");
    let seen = world.seen("a", |now| now.players.names == ["b"]).await;
    assert_eq!(seen.players.online, 1);

    world.supervisor.stop("a").await.unwrap();

    let overview = world.supervisor.overview("a").borrow().clone();
    assert_eq!(overview.players, Default::default());
    assert_eq!(overview.usage, None);
    // They were there, and that stays.
    let joined: Vec<MarkKind> = overview.marks.into_iter().map(|mark| mark.kind).collect();
    let expected = ["a", "b", "a"].map(|name| MarkKind::Joined(name.to_string()));
    assert_eq!(joined, expected);
}

/// How long ten questions took that came one after the other, at the quickest.
fn quickest_ten(came: &[Instant]) -> Option<Duration> {
    came.windows(10).map(|ten| ten[9] - ten[0]).min()
}

/// Answers whoever asks at a port that four of 20 players are there, until it is
/// dropped.
struct Answering {
    port: u16,
    over: Arc<AtomicBool>,
    /// When someone has asked.
    asked: mpsc::Receiver<Instant>,
    /// Answers are held back while this is there.
    hold: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Answering {
    fn at(port: u16) -> Answering {
        let mut answering = Answering::held_at(port);
        answering.answer();
        answering
    }

    /// One that holds its answers back until `answer` is called, or it is dropped.
    fn held_at(port: u16) -> Answering {
        let (tell, asked) = mpsc::channel();
        let (hold, held) = mpsc::channel::<()>();
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let over = Arc::new(AtomicBool::new(false));
        let ends = over.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if ends.load(Ordering::SeqCst) {
                    return;
                }
                let mut stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let _ = tell.send(Instant::now());
                // Nothing is ever sent: this ends when the other end is gone.
                let _ = held.recv();
                let json = br#"{"players":{"max":20,"online":4,"sample":[{"name":"z"}]}}"#;
                let head = [json.len() as u8 + 2, 0, json.len() as u8];
                let _ = stream.write_all(&[&head, &json[..]].concat());
                // Until it has read that and goes, which is not forever: it sends
                // no more than its question.
                let _ = stream.take(1000).read_to_end(&mut Vec::new());
            }
        });
        Answering {
            port,
            over,
            asked,
            hold: Some(hold),
            thread: Some(thread),
        }
    }

    fn wait_until_asked(&self) {
        self.asked.recv_timeout(PATIENCE).unwrap();
    }

    fn answer(&mut self) {
        self.hold = None;
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        self.over.store(true, Ordering::SeqCst);
        // First of all, or the thread would never end.
        self.answer();
        // It waits for someone to come.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let ended = self.thread.take().unwrap().join();
        assert!(ended.is_ok() || std::thread::panicking());
        // Nothing of it is left there.
        assert!(std::thread::panicking() || TcpListener::bind(("127.0.0.1", self.port)).is_ok());
    }
}

/// Another program has the port, and is a Minecraft server itself. Whose the answer is
/// comes first: nobody who plays there is on this one, whether it starts or runs.
#[tokio::test]
async fn the_answer_of_another_program_does_not_mean_running() {
    for (args, runs) in [("--silent", false), ("", true)] {
        // However busy the PC is, it is told whose the answer is.
        let answer_limit = PATIENCE;
        let world = World::with(Options {
            answer_limit,
            ..quick()
        })
        .await;
        let port = free_port();
        world.add_with("a", args, port);
        world.start("a").await.unwrap();
        let _shown = world.supervisor.overview("a");
        if runs {
            world
                .until("a", |state| matches!(state, RunState::Running { .. }))
                .await;
        }
        let answering = Answering::at(port);
        // It is asked again only once what was answered is seen to.
        for _ in 0..5 {
            answering.wait_until_asked();
            let players = world.supervisor.overview("a").borrow().players.clone();
            assert_eq!((players.online, players.names.len()), (0, 0));
        }
        let state = world.now("a");
        match runs {
            true => assert!(matches!(state, RunState::Running { .. }), "{state:?}"),
            false => assert!(matches!(state, RunState::Starting { .. }), "{state:?}"),
        }
        assert_eq!(listed(&world, "a").settings_ready, runs);
    }
}

/// It was asked before the server got to the port, and has answered. By the time it is
/// looked at whose the answer is, the server is there, and the connection still the other
/// one's.
#[tokio::test]
async fn the_answer_of_another_program_that_went_away_does_not_mean_running() {
    let (tell, answered) = mpsc::channel();
    let (open, opened) = mpsc::channel::<()>();
    let (done, seen_to) = mpsc::channel();
    let gate = Mutex::new((tell, opened, done, false));
    let on_step = move |step| {
        let mut gate = gate.lock().unwrap();
        match step {
            Step::Answered if !gate.3 => {
                gate.3 = true;
                let _ = gate.0.send(());
                // Also opened when the test fails and lets go of it.
                let _ = gate.1.recv();
            }
            // The first since then is of that answer: one is asked at a time.
            Step::Asked if gate.3 => {
                let _ = gate.2.send(());
            }
            _ => {}
        }
    };
    let options = Options {
        on_step: Arc::new(on_step),
        // The gate counts to it.
        answer_limit: 2 * PATIENCE,
        ..quick()
    };
    let world = World::with(options).await;
    let port = free_port();
    let args = format!("--silent --ready-when go --port {port} --answer-when never");
    let dir = world.add_with("a", &args, port);
    world.start("a").await.unwrap();

    let other = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let (mut asking, _) = other.accept().unwrap();
    drop(other);
    let json = br#"{"players":{"max":20,"online":4}}"#;
    let head = [json.len() as u8 + 2, 0, json.len() as u8];
    asking.write_all(&[&head, &json[..]].concat()).unwrap();
    answered.recv_timeout(PATIENCE).unwrap();
    std::fs::write(dir.join("go"), "").unwrap();
    listens(port).await;

    let seen = world.supervisor.overview("a");
    open.send(()).unwrap();
    seen_to.recv_timeout(PATIENCE).unwrap();
    let state = world.now("a");
    assert!(matches!(state, RunState::Starting { .. }), "{state:?}");
    assert!(!listed(&world, "a").settings_ready);
    assert_eq!(seen.borrow().players.online, 0);
}

/// Where a server listens is not always what its settings say, and it can be started by a
/// program of its own: who is there is told all the same.
#[tokio::test]
async fn a_server_says_who_is_there_wherever_it_listens() {
    for (ip, args) in [
        ("127.0.0.1", ""),
        // Its settings name no address, and it listens on this PC only.
        ("", ""),
        ("::", "--at ::1"),
        ("::1", "--at ::1"),
        ("127.0.0.1", "--wrap"),
        ("", "--wrap"),
    ] {
        let world = World::with(quick()).await;
        let port = free_port();
        let args = format!("--port {port} --answer-when who {args}");
        let dir = world.add_with("a", &args, port);
        let settings = format!("server-ip={ip}\nserver-port={port}\n");
        std::fs::write(dir.join("server.properties"), settings).unwrap();
        let there = r#"{"players":{"max":20,"online":5}}"#;
        std::fs::write(dir.join("who"), there).unwrap();
        world.run("a").await;
        world.seen("a", |now| now.players.online == 5).await;
    }
}

/// Options whose first `at` hangs until what is given is dropped, with how often there
/// was one and how often a question was done with.
fn hanging(at: Step) -> (Options, mpsc::Sender<()>, [Arc<AtomicU32>; 2]) {
    let (open, opened) = mpsc::channel::<()>();
    let opened = Mutex::new(opened);
    let counts = [Arc::default(), Arc::default()];
    let [looks, done]: [Arc<AtomicU32>; 2] = counts.clone();
    let on_step = move |step| {
        if step == at && looks.fetch_add(1, Ordering::SeqCst) == 0 {
            let _ = opened.lock().unwrap().recv();
        }
        if step == Step::Asked {
            done.fetch_add(1, Ordering::SeqCst);
        }
    };
    let options = Options {
        on_step: Arc::new(on_step),
        answer_limit: Duration::from_millis(500),
        ..quick()
    };
    (options, open, counts)
}

async fn reaches(count: &AtomicU32, at_least: u32) {
    let start = Instant::now();
    while count.load(Ordering::SeqCst) < at_least {
        assert!(start.elapsed() < PATIENCE, "there are {count:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Windows does not say whose the answer is. The question ends in its time all the same,
/// the answer counts, and no second thread waits for Windows.
#[tokio::test]
async fn an_answer_counts_where_windows_does_not_say_in_time_whose_it_is() {
    let (options, open, [looks, done]) = hanging(Step::Answered);
    let world = World::with(options).await;
    let port = free_port();
    let dir = world.add_with("a", &format!("--port {port} --answer-when who"), port);
    std::fs::write(dir.join("who"), r#"{"players":{"max":20,"online":5}}"#).unwrap();
    world.run("a").await;
    world.seen("a", |now| now.players.online == 5).await;
    let before = done.load(Ordering::SeqCst);
    reaches(&done, before + 3).await;
    assert_eq!(looks.load(Ordering::SeqCst), 1);
    // Once it says so again, it is asked again.
    drop(open);
    reaches(&looks, 3).await;
}

/// That one answers is no proof that the server is ready as long as it is not known who
/// it was.
#[tokio::test]
async fn an_answer_of_which_it_is_not_known_whose_it_is_does_not_mean_running() {
    let (options, open, [_, done]) = hanging(Step::Answered);
    let world = World::with(options).await;
    let port = free_port();
    let args = format!("--silent --port {port} --answer-when loaded");
    let dir = world.add_with("a", &args, port);
    std::fs::write(dir.join("loaded"), "").unwrap();
    world.start("a").await.unwrap();
    let _shown = world.supervisor.overview("a");
    listens(port).await;
    let before = done.load(Ordering::SeqCst);
    reaches(&done, before + 4).await;
    let state = world.now("a");
    assert!(matches!(state, RunState::Starting { .. }), "{state:?}");
    drop(open);
    world
        .until("a", |state| matches!(state, RunState::Running { .. }))
        .await;
}

/// Nor is another server asked later because Windows does not say whether one that
/// starts listens.
#[tokio::test]
async fn a_look_whether_a_server_listens_holds_up_no_other_when_it_hangs() {
    let (options, _open, [looks, done]) = hanging(Step::Looking);
    let world = World::with(options).await;
    let port = free_port();
    world.add_with("a", "--silent", port);
    world.start("a").await.unwrap();
    let _shown = world.supervisor.overview("a");
    reaches(&looks, 1).await;
    // Its own question ends, and so does the next.
    reaches(&done, 2).await;
    let port = free_port();
    let dir = world.add_with("b", &format!("--port {port} --answer-when who"), port);
    std::fs::write(dir.join("who"), r#"{"players":{"max":20,"online":5}}"#).unwrap();
    world.run("b").await;
    world.seen("b", |now| now.players.online == 5).await;
    assert!(matches!(world.now("a"), RunState::Starting { .. }));
}

/// A server that takes the question and says nothing is given three seconds, and then
/// asked anew.
#[tokio::test]
async fn a_question_without_an_answer_is_given_up_after_its_time() {
    let world = World::with(quick()).await;
    let port = free_port();
    world.add_with("a", "", port);
    world.run("a").await;
    let mut silent = Silent::at(port);
    let mut took = Vec::new();
    // A busy PC may see the beginning or the end of one late, but not of each.
    for _ in 0..3 {
        silent.question = None;
        let start = Instant::now();
        while !silent.is_asked() {
            assert!(start.elapsed() < PATIENCE, "it is not asked");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let asked = Instant::now();
        while silent.stands() {
            assert!(asked.elapsed() < PATIENCE, "it is not given up");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        took.push(asked.elapsed());
        if (Duration::from_millis(2500)..Duration::from_millis(3500)).contains(&asked.elapsed()) {
            return;
        }
    }
    panic!("given up after {took:?}");
}

#[tokio::test]
async fn an_answer_after_the_end_does_not_count() {
    let looks = Arc::new(AtomicU32::new(0));
    let looked = looks.clone();
    let options = Options {
        free_disk: Arc::new(move |_| {
            looked.fetch_add(1, Ordering::SeqCst);
            Some(7)
        }),
        ..quick()
    };
    // It has ended, and the state does not say so yet.
    let (world, ended) = World::held_with(Step::Ended, options).await;
    let port = free_port();
    let dir = world.add_with("a", "--silent", port);
    // The drive is asked at each look, for who looks at the room.
    world.supervisor.look_at_room(Some("a"));
    world.start("a").await.unwrap();
    pid(&dir).await;
    let mut answering = Answering::held_at(port);
    answering.wait_until_asked();
    world.supervisor.send("a", "exit 3").unwrap();
    ended.wait();

    let before = looks.load(Ordering::SeqCst);
    answering.answer();
    // It looks again once it is done with the answer.
    let start = Instant::now();
    while looks.load(Ordering::SeqCst) == before {
        assert!(start.elapsed() < PATIENCE);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    assert!(matches!(world.now("a"), RunState::Starting { .. }));
    assert!(!listed(&world, "a").settings_ready);
    assert_eq!(world.supervisor.overview("a").borrow().players.online, 0);
    ended.open();
    world
        .until("a", |state| matches!(state, RunState::Crashed { .. }))
        .await;
}

/// How many threads that look at a server there are, and were.
#[derive(Clone, Default)]
struct Lookers {
    now: Arc<AtomicU32>,
    ever: Arc<AtomicU32>,
}

impl Lookers {
    /// `options` that tell of each such thread.
    fn watch(&self, options: Options) -> Options {
        /// Dropped when its thread ends.
        struct Here(Arc<AtomicU32>);
        impl Drop for Here {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        thread_local! {
            static HERE: RefCell<Option<Here>> = const { RefCell::new(None) };
        }
        let lookers = self.clone();
        let free_memory_mb = move || {
            let thread = std::thread::current();
            // A start asks too.
            if thread
                .name()
                .is_some_and(|name| name.starts_with("look at "))
            {
                HERE.with_borrow_mut(|here| {
                    here.get_or_insert_with(|| {
                        lookers.now.fetch_add(1, Ordering::SeqCst);
                        lookers.ever.fetch_add(1, Ordering::SeqCst);
                        Here(lookers.now.clone())
                    });
                });
            }
            None
        };
        Options {
            free_memory_mb: Arc::new(free_memory_mb),
            ..options
        }
    }

    async fn until(&self, count: u32) {
        let start = Instant::now();
        while self.now.load(Ordering::SeqCst) != count {
            assert!(
                start.elapsed() < PATIENCE,
                "{} threads are there",
                self.now.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

#[tokio::test]
async fn looking_at_many_servers_leaves_no_threads() {
    let lookers = Lookers::default();
    let world = World::with(lookers.watch(quick())).await;
    for n in 0..20 {
        let id = format!("s{n}");
        world.add(&id, "");
        world.supervisor.look_at_room(Some(&id));
        world.seen(&id, |now| now.space.folder.other != 0).await;
    }
    lookers.until(0).await;

    // What was counted is still there, and it is looked at again.
    world.free_mb.store(5, Ordering::SeqCst);
    let mut overview = world.supervisor.overview("s3");
    assert!(overview.borrow().space.folder.other != 0);
    let again = overview.wait_for(|now| now.space.pc_memory_free_mb == 5);
    drop(
        tokio::time::timeout(PATIENCE, again)
            .await
            .unwrap()
            .unwrap(),
    );
    lookers.until(1).await;

    // One that is no longer listed has none, whoever looks.
    world.ctx.store.forget("s3").unwrap();
    lookers.until(0).await;
    let ever = lookers.ever.load(Ordering::SeqCst);
    let _unknown = world.supervisor.overview("none");
    let _forgotten = world.supervisor.overview("s3");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(lookers.ever.load(Ordering::SeqCst), ever);
}

#[tokio::test]
async fn starting_again_and_again_leaves_no_threads() {
    let lookers = Lookers::default();
    let world = World::with(lookers.watch(quick())).await;
    // Without a port it is not asked who is there, which would keep the thread for
    // a while.
    world.add_with("a", "", 0);
    for round in 0..5 {
        world.run("a").await;
        lookers.until(1).await;
        // Measured also when no one looks, which this does for a moment only.
        world.seen("a", |now| now.usage.is_some()).await;
        world.supervisor.stop("a").await.unwrap();
        // In every other round the next start meets the thread while it ends.
        if round % 2 == 0 {
            lookers.until(0).await;
        }
    }
    lookers.until(0).await;
    let overview = world.supervisor.overview("a").borrow().clone();
    assert!(!overview.history.is_empty());
}

#[tokio::test]
async fn whoever_looks_while_the_thread_ends_is_told_all_the_same() {
    let world = World::with(Options {
        pace_interval: Arc::new(|_| Duration::from_millis(1)),
        look_interval: Duration::from_millis(1),
        ..quick()
    })
    .await;
    world.add("a", "");
    for n in 1..=300 {
        world.free_mb.store(n, Ordering::SeqCst);
        // Letting go of it ends the thread, or the next one keeps it.
        world
            .seen("a", |now| now.space.pc_memory_free_mb == n)
            .await;
        if n % 3 == 0 {
            tokio::time::sleep(Duration::from_micros(u64::from(n) * 10)).await;
        }
    }
}

#[tokio::test]
async fn usage_is_measured_while_it_runs() {
    let world = World::with(quick()).await;
    world.add("a", "");
    // Also when no one looks.
    world.run("a").await;
    world.log("a", "x joined the game");
    let seen = world
        .seen("a", |now| now.usage.is_some() && !now.marks.is_empty())
        .await;
    let usage = seen.usage.unwrap();
    assert!((0.0..=100.0).contains(&usage.cpu), "{usage:?}");
    assert!((1..1000).contains(&usage.memory_mb), "{usage:?}");
    assert_eq!(usage.net, None);
    let last = seen.history.last().unwrap();
    assert_eq!(last.usage, usage);
    assert!(last.at <= seen.history_now && seen.history_holds);

    world.supervisor.stop("a").await.unwrap();
    let after = world.supervisor.overview("a").borrow().clone();
    assert_eq!(after.usage, None);
    assert!(!after.history.is_empty());
    assert!(!after.marks.is_empty());

    // The next run begins its curve anew, and nothing is marked on it.
    world.start("a").await.unwrap();
    let again = world.supervisor.overview("a").borrow().clone();
    assert!(again.history_now < after.history_now + PATIENCE);
    assert!(again.history.iter().all(|of| of.at <= again.history_now));
    assert_eq!(again.marks, []);
    assert!(again.history_run > after.history_run);
}

// The record of the performance in the folder of a server.

#[tokio::test]
async fn a_server_that_runs_has_a_record_in_its_folder() {
    let world = World::with(quick()).await;
    let dir = world.add("a", "");
    world.run("a").await;
    world.seen("a", |now| now.history.len() > 2).await;
    world.supervisor.stop("a").await.unwrap();

    let folder = dir.join("performance");
    let lines = || -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries.map(|entry| entry.unwrap().path()).collect();
        // Two if it ran over midnight.
        files.sort();
        files
            .iter()
            .filter_map(|file| std::fs::read_to_string(file).ok())
            .flat_map(|text| text.lines().map(str::to_string).collect::<Vec<_>>())
            .collect()
    };
    let start = Instant::now();
    // It is written on a thread of its own.
    while lines().len() < 2 {
        assert!(start.elapsed() < PATIENCE, "nothing is written");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let lines = lines();
    assert!(
        lines[0].starts_with("\u{FEFF}시각,CPU 평균(%),"),
        "{lines:?}"
    );
    let values: Vec<&str> = lines[1].split(',').collect();
    assert_eq!(values.len(), 8, "{lines:?}");
    assert!(values[0].ends_with(":00"), "{lines:?}");
    assert!(values[3].parse::<u32>().unwrap() > 0, "{lines:?}");
    // The network of a test is not looked at.
    assert_eq!((values[5], values[6]), ("", ""), "{lines:?}");
}

#[tokio::test]
async fn what_waits_of_a_record_is_given_up_before_a_server_is_removed() {
    let world = World::with(quick()).await;
    let dir = world.add("a", "");
    // No record can be written.
    let in_the_way = dir.join("performance");
    std::fs::write(&in_the_way, "").unwrap();
    world.run("a").await;
    world.log("a", "x joined the game");
    let seen = world.seen("a", |now| now.players.online == 1).await;
    let before = seen.history.len();
    world.seen("a", |now| now.history.len() > before).await;
    world.supervisor.stop("a").await.unwrap();

    let refused: Result<()> = world.supervisor.removing("a", || {
        // Also if the list cannot be written after all.
        Err(Error::UnknownServer("a".to_string()))
    });
    assert!(refused.is_err());
    std::fs::remove_file(&in_the_way).unwrap();

    // Nobody comes in this run.
    world.run("a").await;
    world.seen("a", |now| !now.history.is_empty()).await;
    world.supervisor.stop("a").await.unwrap();
    let lines = || -> Vec<String> {
        let Ok(files) = std::fs::read_dir(dir.join("performance")) else {
            return Vec::new();
        };
        files
            .filter_map(|file| std::fs::read_to_string(file.unwrap().path()).ok())
            .flat_map(|text| text.lines().skip(1).map(str::to_string).collect::<Vec<_>>())
            .collect()
    };
    let start = Instant::now();
    while lines().is_empty() {
        assert!(start.elapsed() < PATIENCE, "nothing is written");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let lines = lines();
    assert!(lines.iter().all(|line| !line.ends_with(",1")), "{lines:?}");
}

// How often processor, memory and network are read.

/// Half a second is soon, the other paces are not within a test, and neither is
/// what is not of the pace.
fn paced() -> Options {
    Options {
        pace_interval: Arc::new(|pace| match pace {
            Pace::HalfSecond => Duration::from_millis(20),
            _ => 20 * PATIENCE,
        }),
        look_interval: 20 * PATIENCE,
        count_interval: 20 * PATIENCE,
        ..options()
    }
}

/// `free_memory` that counts only what a thread that looks at a server asks.
fn counting_looks(count: &Arc<AtomicU32>) -> Arc<dyn Fn() -> Option<u32> + Send + Sync> {
    let count = count.clone();
    Arc::new(move || {
        let thread = std::thread::current();
        if thread
            .name()
            .is_some_and(|name| name.starts_with("look at "))
        {
            count.fetch_add(1, Ordering::SeqCst);
        }
        None
    })
}

async fn until_counted(count: &AtomicU32, at_least: u32) {
    let start = Instant::now();
    while count.load(Ordering::SeqCst) < at_least {
        assert!(
            start.elapsed() < PATIENCE,
            "only {}",
            count.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_change_of_the_pace_holds_at_once_also_for_a_server_that_runs() {
    let world = World::with(paced()).await;
    // Without a port no one is asked who is there, which could take long.
    world.add_with("a", "", 0);
    world.run("a").await;
    world.supervisor.look_at(Some("a"));
    let mut overview = world.supervisor.overview("a");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(overview.borrow().usage, None);

    world.supervisor.set_pace(Pace::HalfSecond);
    assert_eq!(world.supervisor.pace(), Pace::HalfSecond);
    // The thread slept until long after this test: it is woken.
    let read = overview.wait_for(|now| now.usage.is_some());
    tokio::time::timeout(PATIENCE, read).await.unwrap().unwrap();
}

#[tokio::test]
async fn the_pace_of_the_settings_holds_from_the_first() {
    let world = World::with(paced()).await;
    let mut settings = world.ctx.store.settings();
    assert_eq!(world.supervisor.pace(), Pace::Second);
    settings.look_pace = Pace::HalfSecond;
    world.ctx.store.save_settings(&settings).unwrap();
    let anew = supervisor(&world.ctx, &world.free_mb, paced());
    assert_eq!(anew.pace(), Pace::HalfSecond);
}

#[tokio::test]
async fn a_faster_pace_leaves_the_drive_and_the_players_at_their_own() {
    let (looks, drives) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    let asked_drive = drives.clone();
    let slow = Duration::from_millis(300);
    let world = World::with(Options {
        pace_interval: Arc::new(|_| Duration::from_millis(5)),
        look_interval: slow,
        free_memory_mb: counting_looks(&looks),
        free_disk: Arc::new(move |_| {
            asked_drive.fetch_add(1, Ordering::SeqCst);
            Some(7)
        }),
        ..quick()
    })
    .await;
    let port = free_port();
    world.add_with("a", "", port);
    world.run("a").await;
    let answering = Answering::at(port);
    let _seen = world.supervisor.overview("a");
    world.supervisor.look_at_room(Some("a"));

    until_counted(&looks, 1).await;
    let start = Instant::now();
    let (looked, drove) = (looks.load(Ordering::SeqCst), drives.load(Ordering::SeqCst));
    while answering.asked.try_recv().is_ok() {}
    until_counted(&looks, looked + 100).await;
    // Twice more than the time holds, for what was under way at either end.
    let most = start.elapsed().as_millis() / slow.as_millis() + 2;
    let drove = drives.load(Ordering::SeqCst) - drove;
    let pinged = answering.asked.try_iter().count();
    assert!(
        u128::from(drove) <= most,
        "{drove} in {:?}",
        start.elapsed()
    );
    assert!(pinged as u128 <= most, "{pinged} in {:?}", start.elapsed());
}

#[tokio::test]
async fn a_slow_pace_leaves_the_drive_at_its_own() {
    let drives = Arc::new(AtomicU32::new(0));
    let asked = drives.clone();
    let world = World::with(Options {
        free_disk: Arc::new(move |_| {
            asked.fetch_add(1, Ordering::SeqCst);
            Some(7)
        }),
        look_interval: Duration::from_millis(10),
        ..paced()
    })
    .await;
    world.add_with("a", "", 0);
    let seen = world.supervisor.overview("a");
    world.supervisor.look_at(Some("a"));
    world.supervisor.look_at_room(Some("a"));
    world.run("a").await;
    until_counted(&drives, 20).await;
    // What the server uses was read once, to begin from.
    assert_eq!(seen.borrow().usage, None);
}

/// The pace the user chose is that of the server they look at. The others that run
/// have one of their own, and so has that one while the app is out of sight.
#[tokio::test]
async fn only_the_server_that_is_looked_at_is_read_at_the_chosen_pace() {
    let world = World::with(paced()).await;
    world.supervisor.set_pace(Pace::HalfSecond);
    for id in ["a", "b"] {
        world.add_with(id, "", 0);
        world.run(id).await;
    }
    let [mut a, mut b] = ["a", "b"].map(|id| world.supervisor.overview(id));
    let pause = || tokio::time::sleep(Duration::from_millis(300));
    pause().await;
    // Whoever is told of them, no one looks at them.
    assert_eq!((a.borrow().usage, b.borrow().usage), (None, None));

    world.supervisor.look_at(Some("a"));
    let many = a.wait_for(|now| now.history.len() > 5);
    tokio::time::timeout(PATIENCE, many).await.unwrap().unwrap();
    assert_eq!(b.borrow().usage, None);

    world.supervisor.look_at(Some("b"));
    let many = b.wait_for(|now| now.history.len() > 5);
    tokio::time::timeout(PATIENCE, many).await.unwrap().unwrap();

    // Out of sight. What was under way is done, and no more comes.
    world.supervisor.look_at(None);
    pause().await;
    let count = |of: &tokio::sync::watch::Receiver<Overview>| of.borrow().history.len();
    let (of_a, of_b) = (count(&a), count(&b));
    pause().await;
    assert_eq!((count(&a), count(&b)), (of_a, of_b));

    // Back, at once.
    world.supervisor.look_at(Some("a"));
    let more = a.wait_for(|now| now.history.len() > of_a);
    tokio::time::timeout(PATIENCE, more).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_server_no_one_looks_at_is_read_at_the_pace_of_those() {
    let world = World::with(Options {
        pace_interval: Arc::new(|pace| match pace {
            Pace::UNSEEN => Duration::from_millis(20),
            _ => 20 * PATIENCE,
        }),
        ..paced()
    })
    .await;
    world.add_with("a", "", 0);
    world.run("a").await;
    // Its curve is there when it is opened.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let overview = world.supervisor.overview("a");
    assert!(overview.borrow().history.len() > 3);
}

/// A server that is slow to answer who is there is read all the same.
#[tokio::test]
async fn a_server_that_does_not_answer_is_read_at_its_pace() {
    let world = World::with(Options {
        pace_interval: Arc::new(|_| Duration::from_millis(20)),
        look_interval: Duration::from_millis(20),
        ..options()
    })
    .await;
    let port = free_port();
    world.add_with("a", "", port);
    world.run("a").await;
    // It takes the question and says nothing, for as long as it is waited for.
    let _silent = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).unwrap();
    let mut overview = world.supervisor.overview("a");
    let begun = overview.borrow().history.len();
    let start = Instant::now();
    let many = overview.wait_for(|now| now.history.len() > begun + 20);
    tokio::time::timeout(PATIENCE, many).await.unwrap().unwrap();
    assert!(
        start.elapsed() < Duration::from_millis(2500),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn a_crash_is_marked() {
    let world = World::with(quick()).await;
    world.add("a", "--crash 1");
    world.start("a").await.unwrap();
    world
        .until("a", |state| matches!(state, RunState::Crashed { .. }))
        .await;
    // By then it is there.
    let marks = world.supervisor.overview("a").borrow().marks.clone();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].kind, MarkKind::Crashed);

    world.add("b", "");
    world.run("b").await;
    world.supervisor.kill("b").unwrap();
    world.until("b", |state| *state == RunState::Stopped).await;
    assert_eq!(world.supervisor.overview("b").borrow().marks, []);
}

#[tokio::test]
async fn a_look_that_hangs_holds_up_no_other_server() {
    let (held, hold) = mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let free_disk = move |dir: &Path| {
        if dir.ends_with("a") {
            // Until the end of the test.
            let _ = hold.lock().unwrap().recv();
        }
        Some(7)
    };
    let world = World::with(Options {
        free_disk: Arc::new(free_disk),
        ..quick()
    })
    .await;
    let port = free_port();
    // One hangs with its drive, and one listens and never answers.
    world.add("a", "");
    world.add_with("b", &format!("--port {port}"), port);
    world.add("c", "");
    for id in ["a", "b", "c"] {
        world.run(id).await;
    }
    let _shown = world.supervisor.overview("a");
    world.supervisor.look_at_room(Some("a"));
    // The one with the drive is read too, again and again.
    for id in ["a", "b", "c"] {
        world.seen(id, |now| now.history.len() > 5).await;
    }
    // It can be used all the same.
    world.log("a", "x joined the game");
    world.seen("a", |now| now.players.online == 1).await;
    let stopping = world.supervisor.stop("a");
    tokio::time::timeout(PATIENCE, stopping)
        .await
        .unwrap()
        .unwrap();
    drop(held);
}

fn sized(other: u64, logs: u64) -> impl FnMut(&Overview) -> bool {
    move |now| (now.space.folder.other, now.space.folder.logs) == (other, logs)
}

/// Puts files of a known size in place of all that is there.
fn fill(dir: &Path, other: usize) {
    let settings = "level-name=maps/seoul\n";
    std::fs::write(dir.join("server.properties"), settings).unwrap();
    let known: u64 = ["server.properties", "eula.txt", "server.json"]
        .iter()
        .map(|name| dir.join(name).metadata().unwrap().len())
        .sum();
    std::fs::write(dir.join("rest"), vec![0; other - known as usize]).unwrap();
}

#[tokio::test]
async fn a_stopped_server_has_its_space() {
    let world = World::with(quick()).await;
    world.free_mb.store(5, Ordering::SeqCst);
    let dir = world.add("a", "");
    fill(&dir, 10_000);
    std::fs::create_dir_all(dir.join("maps/seoul")).unwrap();
    std::fs::write(dir.join("maps/seoul/level.dat"), "123").unwrap();

    world.supervisor.look_at_room(Some("a"));
    let seen = world
        .seen("a", |now| {
            now.space.folder.other != 0 && now.space.drive_free.is_some()
        })
        .await;

    let folder = FolderSize {
        world: 3,
        other: 10_000,
        ..FolderSize::default()
    };
    assert_eq!(seen.space.folder, folder);
    assert_eq!(seen.space.drive_free, Some(7));
    assert_eq!(seen.space.pc_memory_free_mb, 5);
    // It is looked at again.
    world.free_mb.store(6, Ordering::SeqCst);
    world
        .seen("a", |now| now.space.pc_memory_free_mb == 6)
        .await;
    // One that is not listed has nothing.
    world.supervisor.recount("none");
    assert_eq!(
        world.supervisor.overview("none").borrow().space.folder,
        FolderSize::default()
    );
}

#[tokio::test]
async fn the_last_size_stays_while_it_is_counted_again() {
    let (tell, counting) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    let gate = Mutex::new((tell, wait));
    let on_step = move |step| {
        if step == Step::Counting {
            let gate = gate.lock().unwrap();
            let _ = gate.0.send(());
            let _ = gate.1.recv();
        }
    };
    let world = World::with(Options {
        on_step: Arc::new(on_step),
        ..quick()
    })
    .await;
    let dir = world.add("a", "");
    fill(&dir, 10_000);
    fill(&world.add("b", ""), 20_000);
    world.supervisor.recount("a");
    world.supervisor.recount("b");
    counting.recv_timeout(PATIENCE).unwrap();
    // One after the other.
    assert!(counting.recv_timeout(Duration::from_millis(200)).is_err());
    go.send(()).unwrap();
    world.seen("a", sized(10_000, 0)).await;
    counting.recv_timeout(PATIENCE).unwrap();
    go.send(()).unwrap();
    world.seen("b", sized(20_000, 0)).await;

    std::fs::create_dir(dir.join("logs")).unwrap();
    std::fs::write(dir.join("logs/latest.log"), "12").unwrap();
    // Asking for it another time does not count.
    world.supervisor.overview("a");
    assert!(counting.recv_timeout(Duration::from_millis(200)).is_err());
    world.supervisor.recount("a");
    counting.recv_timeout(PATIENCE).unwrap();
    assert!(sized(10_000, 0)(&world.supervisor.overview("a").borrow()));
    // What changes from now on is not missed either.
    world.supervisor.recount("a");
    go.send(()).unwrap();
    world.seen("a", sized(10_000, 2)).await;
    counting.recv_timeout(PATIENCE).unwrap();
    go.send(()).unwrap();
}

#[tokio::test]
async fn a_running_server_is_counted_again_and_again() {
    let world = World::with(Options {
        count_interval: Duration::from_millis(50),
        ..quick()
    })
    .await;
    let dir = world.add("a", "");
    world.run("a").await;
    world.supervisor.look_at_room(Some("a"));
    world.seen("a", |now| now.space.folder.other != 0).await;
    // Not in the logs: a server that runs as a minute ends gets a line of its record there.
    std::fs::create_dir(dir.join("mods")).unwrap();
    std::fs::write(dir.join("mods/one.jar"), "12").unwrap();
    world.seen("a", |now| now.space.folder.content == 2).await;
}

/// `options` that count how often a folder is counted.
fn counted(options: Options) -> (Options, Arc<AtomicU32>) {
    let counts = Arc::new(AtomicU32::new(0));
    let (count, before) = (counts.clone(), options.on_step.clone());
    let on_step = move |step| {
        if step == Step::Counting {
            count.fetch_add(1, Ordering::SeqCst);
        }
        before(step);
    };
    let options = Options {
        on_step: Arc::new(on_step),
        ..options
    };
    (options, counts)
}

/// Whoever sees a server elsewhere, or has the app in the tray, has nothing counted.
#[tokio::test]
async fn a_folder_is_counted_only_while_its_room_is_looked_at() {
    let hold = Arc::new(Mutex::new(()));
    let held = hold.clone();
    let (options, counts) = counted(Options {
        count_interval: Duration::from_millis(50),
        // Each count waits here for as long as the test has it.
        on_step: Arc::new(move |step| {
            if step == Step::Counting {
                drop(held.lock());
            }
        }),
        ..quick()
    });
    let world = World::with(options).await;
    let dir = world.add_with("a", "", 0);
    world.add_with("b", "", 0);
    world.run("a").await;
    world.run("b").await;
    let overview = world.supervisor.overview("a");
    let other = world.supervisor.overview("b");
    world.supervisor.look_at(Some("a"));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(counts.load(Ordering::SeqCst), 0);
    assert_eq!(overview.borrow().space.folder, FolderSize::default());

    // The page that shows it: at once, and again and again while it is shown.
    world.supervisor.look_at_room(Some("a"));
    world.seen("a", |now| now.space.folder.other != 0).await;
    // Not in the logs: a server that runs as a minute ends gets a line of its record there.
    std::fs::create_dir(dir.join("mods")).unwrap();
    std::fs::write(dir.join("mods/one.jar"), "12").unwrap();
    world.seen("a", |now| now.space.folder.content == 2).await;
    assert_eq!(other.borrow().space.folder, FolderSize::default());

    // Another page, or no window: what is under way ends, and nothing follows.
    world.supervisor.look_at_room(None);
    // One after the other: with this one what was under way is over.
    world.supervisor.recount("b");
    world.seen("b", |now| now.space.folder.other != 0).await;
    let before = counts.load(Ordering::SeqCst);
    std::fs::write(dir.join("mods/one.jar"), "1234").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(counts.load(Ordering::SeqCst), before);

    // Back on it the last size is there before it is counted anew.
    let held = hold.lock().unwrap();
    world.supervisor.look_at_room(Some("a"));
    assert_eq!(overview.borrow().space.folder.content, 2);
    drop(held);
    world.seen("a", |now| now.space.folder.content == 4).await;
}

#[tokio::test]
async fn a_size_that_is_new_enough_is_not_counted_for_another_look() {
    let (options, counts) = counted(quick());
    let world = World::with(options).await;
    world.add_with("a", "", 0);
    let _seen = world.supervisor.overview("a");
    world.supervisor.look_at_room(Some("a"));
    world.seen("a", |now| now.space.folder.other != 0).await;
    for _ in 0..3 {
        world.supervisor.look_at_room(None);
        tokio::time::sleep(Duration::from_millis(50)).await;
        world.supervisor.look_at_room(Some("a"));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Nor for a start.
    world.run("a").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(counts.load(Ordering::SeqCst), 1);

    // What changed it on purpose has it counted, whoever looks.
    world.supervisor.look_at_room(None);
    world.supervisor.recount("a");
    let start = Instant::now();
    while counts.load(Ordering::SeqCst) < 2 {
        assert!(start.elapsed() < PATIENCE);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// As before: what changes in it without the app is seen at the next look.
#[tokio::test]
async fn a_server_that_is_off_is_counted_when_it_is_looked_at_not_while() {
    let (options, counts) = counted(Options {
        count_interval: Duration::from_millis(50),
        ..quick()
    });
    let world = World::with(options).await;
    world.add_with("a", "", 0);
    let _seen = world.supervisor.overview("a");
    world.supervisor.look_at_room(Some("a"));
    world.seen("a", |now| now.space.folder.other != 0).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(counts.load(Ordering::SeqCst), 1);
    world.supervisor.look_at_room(None);
    world.supervisor.look_at_room(Some("a"));
    let start = Instant::now();
    while counts.load(Ordering::SeqCst) < 2 {
        assert!(start.elapsed() < PATIENCE);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(counts.load(Ordering::SeqCst), 2);
}

/// One that was to be counted for who looked at it, and whose turn comes when they
/// have gone.
#[tokio::test]
async fn a_count_that_waited_begins_only_if_its_room_is_still_looked_at() {
    let (world, gate) = World::held_with(Step::Counting, quick()).await;
    world.add_with("a", "", 0);
    world.add_with("b", "", 0);
    let _a = world.supervisor.overview("a");
    let b = world.supervisor.overview("b");
    // The first is being counted, on purpose, and the other waits behind it.
    world.supervisor.recount("a");
    gate.wait();
    world.supervisor.look_at_room(Some("b"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    world.supervisor.look_at_room(None);
    gate.open();
    world.seen("a", |now| now.space.folder.other != 0).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(b.borrow().space.folder, FolderSize::default());
    // It is counted for the next who looks, however soon.
    world.supervisor.look_at_room(Some("b"));
    world.seen("b", |now| now.space.folder.other != 0).await;
}

/// What changes a folder on purpose, as a backup that is put back, says so in the
/// way a run that ended unseen is seen to.
#[tokio::test]
async fn a_size_is_old_once_the_folder_was_exchanged() {
    let (options, counts) = counted(quick());
    let world = World::with(options).await;
    let dir = world.add_with("a", "", 0);
    let _seen = world.supervisor.overview("a");
    world.supervisor.look_at_room(Some("a"));
    world.seen("a", |now| now.space.folder.other != 0).await;
    world.supervisor.look_at_room(None);
    std::fs::create_dir(dir.join("logs")).unwrap();
    std::fs::write(dir.join("logs/latest.log"), "12").unwrap();
    world.supervisor.end_is_known("a");
    // Nobody looks: nothing is counted.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(counts.load(Ordering::SeqCst), 1);
    world.supervisor.look_at_room(Some("a"));
    world.seen("a", |now| now.space.folder.logs == 2).await;

    // And at once for who is looking.
    std::fs::write(dir.join("logs/latest.log"), "1234").unwrap();
    world.supervisor.end_is_known("a");
    world.seen("a", |now| now.space.folder.logs == 4).await;
}

/// Off tokio nobody would do what Windows has no thread for: that is seen at once.
#[tokio::test]
async fn a_supervisor_is_only_made_on_tokio() {
    let ctx = World::new().await.ctx.clone();
    let elsewhere = std::thread::spawn(move || drop(Supervisor::new(ctx)));
    assert!(elsewhere.join().is_err());
}

/// A server that answers before it has said that it is ready is noted as ready,
/// in its `server.json`. Where that takes long, as on a slow drive or while
/// another program has the file, the other servers are asked all the same.
#[tokio::test]
async fn settings_that_are_slow_to_write_hold_up_no_question() {
    use std::os::windows::fs::OpenOptionsExt as _;

    // Whether what is noted waits, and who is told that it does.
    let shut = Arc::new((Mutex::new(false), Condvar::new()));
    let (tell, reached) = mpsc::channel();
    let (gate, tell) = (shut.clone(), Mutex::new(tell));
    let on_step = move |step| {
        let mut is_shut = gate.0.lock().unwrap();
        if step == Step::Noting && *is_shut {
            let _ = tell.lock().unwrap().send(());
            // Not for ever, or a test that fails would not end.
            let limit = Instant::now() + 2 * PATIENCE;
            while *is_shut && Instant::now() < limit {
                is_shut = gate.1.wait_timeout(is_shut, PATIENCE).unwrap().0;
            }
        }
    };
    let on_step = Arc::new(on_step);
    let world = World::with(Options { on_step, ..quick() }).await;
    let port = free_port();
    world.add_with("a", "", port);
    world.run("a").await;
    let answering = Answering::at(port);

    // The best of three: a busy PC may be late with the write of one.
    let mut all = Vec::new();
    for n in 0..3 {
        *shut.0.lock().unwrap() = true;
        let (id, slow) = (format!("s{n}"), free_port());
        let args = format!("--silent --port {slow} --answer-when who");
        let dir = world.add_with(&id, &args, slow);
        std::fs::write(dir.join("who"), "").unwrap();
        // Another program has it: it can be read and not be written, which is tried
        // for two seconds.
        let mut held = std::fs::OpenOptions::new();
        held.read(true).share_mode(1);
        let held = held.open(dir.join("server.json")).unwrap();
        world.start(&id).await.unwrap();
        // It has answered, and that is noted for as long as the test holds it.
        reached.recv_timeout(PATIENCE).unwrap();
        while answering.asked.try_recv().is_ok() {}
        for asked in 0..10 {
            let again = answering.asked.recv_timeout(PATIENCE);
            assert!(again.is_ok(), "asked {asked} times while it is noted");
        }
        let starts = || matches!(world.now(&id), RunState::Starting { .. });
        assert!(starts(), "{:?}", world.now(&id));

        // From here on it is written, which the other program holds up: what is to take
        // its place lies beside it meanwhile.
        *shut.0.lock().unwrap() = false;
        shut.1.notify_all();
        let is_written = || {
            let mut files = std::fs::read_dir(&dir).unwrap().flatten();
            files.any(|file| file.file_name().to_string_lossy().starts_with(".tmp"))
        };
        let start = Instant::now();
        while !is_written() {
            assert!(start.elapsed() < PATIENCE, "it is not written");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let began = Instant::now();
        let mut ended = began;
        while is_written() {
            ended = Instant::now();
            assert!(began.elapsed() < PATIENCE, "it is written for ever");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(held);
        let came: Vec<Instant> = answering.asked.try_iter().collect();
        let came: Vec<Instant> = came
            .into_iter()
            .filter(|came| (began..=ended).contains(came))
            .collect();
        world
            .until(&id, |state| matches!(state, RunState::Running { .. }))
            .await;
        while reached.try_recv().is_ok() {}
        if quickest_ten(&came).is_some_and(|ten| ten < Duration::from_secs(1)) {
            return;
        }
        all.push((ended - began, came.len()));
    }
    panic!("how long it was written, and how often another was asked: {all:?}");
}

/// Takes the question who is there and says nothing. The question stands until it is
/// given up, or this lets go of it.
struct Silent {
    listener: TcpListener,
    question: Option<TcpStream>,
}

impl Silent {
    fn at(port: u16) -> Silent {
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        listener.set_nonblocking(true).unwrap();
        Silent {
            listener,
            question: None,
        }
    }

    fn stands(&mut self) -> bool {
        let Some(question) = &mut self.question else {
            return false;
        };
        loop {
            match question.read(&mut [0; 256]) {
                Ok(0) => return false,
                Ok(_) => {}
                Err(error) => return error.kind() == ErrorKind::WouldBlock,
            }
        }
    }

    /// Takes the next one, if there is any. `false` if none that stands has come.
    fn is_asked(&mut self) -> bool {
        while !self.stands() {
            let Ok((question, _)) = self.listener.accept() else {
                return false;
            };
            question.set_nonblocking(true).unwrap();
            self.question = Some(question);
        }
        true
    }
}

/// Each that does not answer is waited for, for seconds. That takes nothing from
/// the others, however many there are.
#[tokio::test]
async fn servers_that_do_not_answer_keep_no_other_from_being_asked() {
    let world = World::with(quick()).await;
    let mut silent = Vec::new();
    for n in 0..17 {
        let (id, port) = (format!("s{n}"), free_port());
        world.add_with(&id, "", port);
        world.run(&id).await;
        silent.push(Silent::at(port));
    }
    let port = free_port();
    world.add_with("a", "", port);
    world.run("a").await;
    let answering = Answering::at(port);

    // The other one is asked while all of these questions stand. A question is given up
    // after its time, which can pass on a busy PC before all is seen: then they are
    // asked anew. Where the silent ones hold it up, it is never so.
    let start = Instant::now();
    loop {
        assert!(
            start.elapsed() < 2 * PATIENCE,
            "it waits for the silent ones"
        );
        for one in &mut silent {
            one.question = None;
        }
        let asked = Instant::now();
        while !silent.iter_mut().all(Silent::is_asked) && asked.elapsed() < PATIENCE / 6 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        while answering.asked.try_recv().is_ok() {}
        if !silent.iter_mut().all(Silent::stands) {
            continue;
        }
        let again = (0..3).all(|_| answering.asked.recv_timeout(PATIENCE / 6).is_ok());
        if again && silent.iter_mut().all(Silent::stands) {
            return;
        }
    }
}

/// The two tests above hold the slow step by hand, and tell nothing of the pace: ten
/// times in a second at the least, where one look comes 20 ms after the other. With a few
/// that are silent: more of them would slow down a busy PC by themselves.
#[tokio::test]
async fn servers_that_do_not_answer_do_not_slow_down_how_often_another_is_asked() {
    let world = World::with(quick()).await;
    let mut silent = Vec::new();
    for n in 0..3 {
        let (id, port) = (format!("s{n}"), free_port());
        world.add_with(&id, "", port);
        world.run(&id).await;
        silent.push(Silent::at(port));
    }
    let port = free_port();
    world.add_with("a", "", port);
    world.run("a").await;
    let answering = Answering::at(port);

    // Any second will do: a busy PC may be late in some. Told by when they came, not by
    // when they are counted.
    let until = Instant::now() + PATIENCE / 2;
    let mut came = Vec::new();
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        came.extend(answering.asked.recv_timeout(left));
        if quickest_ten(&came).is_some_and(|ten| ten < Duration::from_secs(1)) {
            return;
        }
    }
    panic!("ten questions took {:?} at the least", quickest_ten(&came));
}

#[tokio::test]
async fn nothing_looks_or_counts_without_the_supervisor() {
    // The threads hold what they were given.
    let held = Arc::new(());
    let seen = Arc::downgrade(&held);
    let options = Options {
        free_disk: Arc::new(move |_| {
            let _ = &held;
            Some(7)
        }),
        ..quick()
    };
    let (mut world, gate) = World::held_with(Step::Counting, options).await;
    world.add("a", "");
    world.supervisor.recount("a");
    gate.wait();
    // Lets go of the supervisor.
    world.start_app_anew();
    assert!(seen.upgrade().is_some());
    gate.open();
    let start = Instant::now();
    while seen.upgrade().is_some() {
        assert!(start.elapsed() < PATIENCE, "a thread is left");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn watchers_are_told_of_changes_only() {
    let looks = Arc::new(AtomicU32::new(0));
    let looked = looks.clone();
    let world = World::with(Options {
        free_disk: Arc::new(move |_| {
            looked.fetch_add(1, Ordering::SeqCst);
            Some(7)
        }),
        ..quick()
    })
    .await;
    world.add("a", "");
    world.supervisor.look_at_room(Some("a"));
    let settled = |now: &Overview| now.space.folder.other != 0 && now.space.drive_free.is_some();
    world.seen("a", settled).await;
    let mut overview = world.supervisor.overview("a");
    overview.mark_unchanged();
    let first = looks.load(Ordering::SeqCst);
    let start = Instant::now();
    while looks.load(Ordering::SeqCst) < first + 10 {
        assert!(start.elapsed() < PATIENCE);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!overview.has_changed().unwrap());
    world.free_mb.store(5, Ordering::SeqCst);
    let told = tokio::time::timeout(PATIENCE, overview.changed()).await;
    told.unwrap().unwrap();
}

/// The room of a drive is asked for the one server whose room is looked at, and for
/// no other, however many run on it.
#[tokio::test]
async fn a_drive_is_asked_only_for_the_server_whose_room_is_looked_at() {
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let asks = asked.clone();
    let world = World::with(Options {
        free_disk: Arc::new(move |dir| {
            let name = dir.file_name().unwrap().to_string_lossy().into_owned();
            asks.lock().unwrap().push(name);
            Some(7)
        }),
        ..quick()
    })
    .await;
    let mut seen = Vec::new();
    for id in ["a", "b", "c"] {
        world.add_with(id, "", 0);
        world.run(id).await;
        seen.push(world.supervisor.overview(id));
    }
    // Seen on another page, and in the tray.
    world.supervisor.look_at(Some("a"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    world.supervisor.look_at(None);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(*asked.lock().unwrap(), [""; 0]);
    assert_eq!(seen[1].borrow().space.drive_free, None);

    world.supervisor.look_at_room(Some("b"));
    world.seen("b", |now| now.space.drive_free == Some(7)).await;
    let start = Instant::now();
    while asked.lock().unwrap().len() <= 3 {
        assert!(start.elapsed() < PATIENCE, "it is not asked again");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    world.supervisor.look_at_room(None);
    // What is under way ends, and then nothing is asked for a while.
    let start = Instant::now();
    let mut so_far = asked.lock().unwrap().len();
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let now = asked.lock().unwrap().len();
        if now == so_far {
            break;
        }
        so_far = now;
        assert!(start.elapsed() < PATIENCE, "it is asked on and on");
    }
    let asked = asked.lock().unwrap().clone();
    assert!(asked.iter().all(|of| of == "b"), "{asked:?}");
    // What was known last stays.
    assert_eq!(seen[1].borrow().space.drive_free, Some(7));
    assert_eq!(seen[0].borrow().space.drive_free, None);
}

#[tokio::test]
async fn a_full_drive_is_known_and_stays_known() {
    let answer = Arc::new(Mutex::new(None));
    let looks = Arc::new(AtomicU32::new(0));
    let (told, looked) = (answer.clone(), looks.clone());
    let world = World::with(Options {
        free_disk: Arc::new(move |_| {
            looked.fetch_add(1, Ordering::SeqCst);
            *told.lock().unwrap()
        }),
        ..quick()
    })
    .await;
    world.add("a", "");
    world.supervisor.look_at_room(Some("a"));
    // It is looked at for as long as someone listens.
    let overview = world.supervisor.overview("a");
    // Looked at often, and Windows never said: not known, which is not zero.
    world.seen("a", |now| now.space.folder.other != 0).await;
    let look_again = async || {
        let first = looks.load(Ordering::SeqCst);
        let start = Instant::now();
        while looks.load(Ordering::SeqCst) < first + 5 {
            assert!(start.elapsed() < PATIENCE);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    look_again().await;
    assert_eq!(overview.borrow().space.drive_free, None);
    *answer.lock().unwrap() = Some(0);
    world.seen("a", |now| now.space.drive_free == Some(0)).await;
    // What could not be told later does not undo it.
    *answer.lock().unwrap() = None;
    look_again().await;
    assert_eq!(overview.borrow().space.drive_free, Some(0));
}

#[tokio::test]
async fn the_world_is_the_one_it_was_started_with() {
    let world = World::new().await;
    let dir = world.add("a", "");
    let name = |name: &str| {
        let port = free_port();
        let text = format!("server-ip=127.0.0.1\nserver-port={port}\n{name}");
        std::fs::write(dir.join("server.properties"), text).unwrap();
    };
    assert_eq!(world.supervisor.world("a"), None);
    name("level-name=maps/서울");
    world.start("a").await.unwrap();
    name("level-name=other");
    assert_eq!(world.supervisor.world("a").unwrap(), "maps/서울");
    world.supervisor.stop("a").await.unwrap();
    assert_eq!(world.supervisor.world("a"), None);
    for empty in ["", "level-name="] {
        name(empty);
        world.start("a").await.unwrap();
        assert_eq!(world.supervisor.world("a").unwrap(), "world");
        world.supervisor.stop("a").await.unwrap();
    }
}
