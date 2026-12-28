//! A supervisor in a temporary folder.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use mcsm_core::CoreCtx;
use mcsm_core::catalog::Catalog;
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::Jobs;
use mcsm_core::metrics::Overview;
use mcsm_core::model::{JavaChoice, JavaVendor, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::plans::PlanStore;
use mcsm_core::run::{Options, RunState, Supervisor};
use mcsm_core::store::Store;
use tempfile::TempDir;

/// How long a test waits for what has to happen.
pub const PATIENCE: Duration = Duration::from_secs(60);

/// The built `fake_server`, as in the tests of running.
fn fake_server() -> &'static [u8] {
    static BUILT: OnceLock<Vec<u8>> = OnceLock::new();
    BUILT.get_or_init(|| {
        let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let exe = folder.path().join("fake_server.exe");
        let made = Command::new(Path::new(env!("CARGO")).with_file_name("rustc.exe"))
            .args(["--edition", "2024", "-o"])
            .arg(&exe)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fake_server.rs"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let program = std::fs::read(&exe).unwrap();
        folder.close().unwrap();
        program
    })
}

/// A port of 127.0.0.1 no program uses and no other test was given.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let first = std::process::id() % 200 * 100;
    loop {
        let next = u32::from(NEXT.fetch_add(1, Ordering::SeqCst));
        let port = 20_000 + ((first + next) % 25_000) as u16;
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

pub fn java_exe(paths: &Paths) -> PathBuf {
    paths.java.join("adoptium-25-jre").join("bin/java.exe")
}

pub fn config(id: &str, jvm_args: &str) -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: id.to_string(),
        name: format!("서버 {id}"),
        kind: ServerKind::Paper,
        loader: None,
        game: "26.4.1".to_string(),
        build: "7".to_string(),
        java: JavaChoice::Vendor(JavaVendor::Adoptium),
        java_major: 25,
        memory_mb: 512,
        jvm_args: jvm_args.to_string(),
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        color: 0,
        settings_ready: false,
    }
}

pub struct World {
    pub ctx: CoreCtx,
    pub paths: Paths,
    pub supervisor: Arc<Supervisor>,
    /// Stands in for `C:\ProgramData`.
    pub program_data: PathBuf,
    servers: Mutex<Vec<PathBuf>>,
    /// How long servers may take to end by themselves when the test is over.
    patience: Duration,
    /// How long they may take once they are ended.
    last_patience: Duration,
    /// Set if a server outlives this, whose Java may be of someone else.
    pub in_use: Arc<AtomicBool>,
    pub dir: TempDir,
}

impl World {
    /// One whose Java is the fake server.
    pub fn new() -> World {
        World::fake_in("")
    }

    /// `new` with all in a folder called `name`.
    pub fn fake_in(name: &str) -> World {
        let world = World::in_folder(tempfile::tempdir().unwrap(), name, None);
        let exe = java_exe(&world.paths);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(exe, fake_server()).unwrap();
        world
    }

    /// One whose folders are all in one called `name`, but for `java`.
    pub fn in_folder(dir: TempDir, name: &str, java: Option<&Path>) -> World {
        let root = dir.path().join(name);
        let mut paths = Paths::with_roots(&root.join("home"), &root.join("local"));
        if let Some(java) = java {
            paths.java = java.to_path_buf();
        }
        let http = Arc::new(Http::new(&paths).unwrap());
        // No one is asked for a Java that is there.
        let java = JavaStore::new(&paths).with_sources("http://127.0.0.1:9/", "http://127.0.0.1:9");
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
        let program_data = dir.path().join("pd");
        std::fs::create_dir(&program_data).unwrap();
        World {
            supervisor: supervisor(&ctx, &program_data),
            program_data,
            ctx,
            paths,
            servers: Mutex::default(),
            patience: PATIENCE,
            last_patience: PATIENCE,
            in_use: Arc::default(),
            dir,
        }
    }

    /// Goes on with another supervisor, which knows nothing of what runs.
    pub fn renew(&mut self) {
        self.supervisor = supervisor(&self.ctx, &self.program_data);
    }

    pub fn add(&self, id: &str, jvm_args: &str) -> PathBuf {
        self.add_config(&config(id, jvm_args))
    }

    /// Lists a server that is ready to be started.
    pub fn add_config(&self, config: &ServerConfig) -> PathBuf {
        self.add_in(&self.paths.servers, config)
    }

    /// `add_config` with the folder the server's own is in.
    pub fn add_in(&self, parent: &Path, config: &ServerConfig) -> PathBuf {
        let dir = parent.join(&config.id);
        self.ctx.store.add(&dir, config).unwrap();
        self.servers.lock().unwrap().push(dir.clone());
        std::fs::write(dir.join("server.jar"), "").unwrap();
        std::fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
        let settings = format!("server-ip=127.0.0.1\nserver-port={}\n", free_port());
        std::fs::write(dir.join("server.properties"), settings).unwrap();
        dir
    }

    /// Starts a server and waits until it runs.
    pub async fn run(&self, id: &str) {
        self.supervisor.start(id, true).await.unwrap();
        let mut state = self.supervisor.state(id);
        let runs = state.wait_for(|snapshot| matches!(snapshot.state, RunState::Running { .. }));
        let runs = tokio::time::timeout(PATIENCE, runs).await.is_ok();
        assert!(runs, "{:?}", self.lines(id));
    }

    pub fn lines(&self, id: &str) -> Vec<String> {
        let (lines, _) = self.supervisor.console(id);
        lines.into_iter().map(|line| line.text).collect()
    }

    /// Waits for a line of the console that begins like this, and gives the last.
    pub async fn line(&self, id: &str, start: &str) -> String {
        let began = Instant::now();
        loop {
            let lines = self.lines(id);
            if let Some(line) = lines.iter().rfind(|line| line.starts_with(start)) {
                return line.clone();
            }
            assert!(began.elapsed() < PATIENCE, "no {start:?} in {lines:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// What the fake server was started with.
    pub async fn args(&self, id: &str) -> Vec<String> {
        // What an earlier run printed is still there.
        let mark = format!("mark {:?}", Instant::now());
        self.supervisor.send(id, &format!("echo {mark}")).unwrap();
        self.line(id, &mark).await;
        self.supervisor.send(id, "args").unwrap();
        let began = Instant::now();
        loop {
            let lines = self.lines(id);
            let mark = lines.iter().position(|line| *line == mark).unwrap();
            // The first line after it is what was typed.
            let args = &lines[mark + 1..];
            if args.last().is_some_and(|line| line == "nogui") {
                return args.to_vec();
            }
            assert!(began.elapsed() < PATIENCE, "{args:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until a server looks like this.
    pub async fn seen(&self, id: &str, done: impl FnMut(&Overview) -> bool) -> Overview {
        let mut overview = self.supervisor.overview(id);
        let last = overview.clone();
        match tokio::time::timeout(PATIENCE, overview.wait_for(done)).await {
            Ok(found) => found.unwrap().clone(),
            Err(_) => panic!("still {:?}", *last.borrow()),
        }
    }

    /// Waits until no server has a process, and ends those that have if told to.
    fn have_ended(&self, limit: Duration, kill: bool) -> bool {
        let start = Instant::now();
        loop {
            let left = self.supervisor.running();
            if left.is_empty() {
                return true;
            }
            if start.elapsed() >= limit {
                return false;
            }
            for id in left.iter().filter(|_| kill) {
                // Fails if it has ended meanwhile, and is tried again if it has not.
                let _ = self.supervisor.kill(id);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Has the servers not hear that the test is over, as one that hangs.
    pub fn do_not_tell(&mut self) {
        self.servers.get_mut().unwrap().clear();
        self.patience = Duration::from_millis(100);
    }

    /// `do_not_tell`, and nothing ends them either.
    pub fn do_not_end(&mut self) {
        self.do_not_tell();
        self.last_patience = Duration::ZERO;
    }

    /// Whether the fake server still runs.
    pub fn is_running(&self) -> bool {
        let open = std::fs::OpenOptions::new()
            .write(true)
            .open(java_exe(&self.paths));
        open.is_err()
    }
}

fn supervisor(ctx: &CoreCtx, program_data: &Path) -> Arc<Supervisor> {
    let options = Options {
        stop_limit: PATIENCE,
        pace_interval: Arc::new(|_| Duration::from_millis(20)),
        look_interval: Duration::from_millis(20),
        program_data: Some(program_data.to_path_buf()),
        ..Options::default()
    };
    Supervisor::with_options(ctx.clone(), options)
}

impl Drop for World {
    /// Ends the servers of this test, also when it failed.
    fn drop(&mut self) {
        for dir in self.servers.get_mut().unwrap() {
            let _ = std::fs::write(dir.join("end-of-test"), "");
        }
        // Also those with a real Java, before the folders they use go. One that hangs
        // does not look for that file.
        if !self.have_ended(self.patience, false) && !self.have_ended(self.last_patience, true) {
            // What still runs keeps its folders.
            self.dir.disable_cleanup(true);
            self.in_use.store(true, Ordering::SeqCst);
            eprintln!("a server is still running, so its folders and its Java stay");
            assert!(std::thread::panicking(), "a server is still running");
            return;
        }
        let start = Instant::now();
        let exe = java_exe(&self.paths);
        // The file of a running program cannot be removed. Not the real ones.
        while exe.starts_with(self.dir.path()) && exe.exists() {
            if std::fs::remove_file(&exe).is_ok() {
                break;
            }
            if start.elapsed() > PATIENCE {
                assert!(std::thread::panicking(), "a fake server is still running");
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
