//! Backing up servers that run, and what the screens and schedules ask of the
//! backups. In place of Java runs `examples/fake_server.rs`: no real server is ever
//! started.

mod fake;

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use mcsm_core::backup::place::{BadPlace, Home};
use mcsm_core::backup::service::{Options, Step};
use mcsm_core::backup::{
    Auto, BackupInfo, BackupJob, Backups, Cause, EntryKind, Listing, Stage, Tab, What, Work,
};
use mcsm_core::catalog::Catalog;
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::{JobState, Jobs};
use mcsm_core::metrics::MarkKind;
use mcsm_core::model::ServerConfig;
use mcsm_core::paths::Paths;
use mcsm_core::plans::{BackupPlan, PlanStore};
use mcsm_core::run::{self, RunState, StartError, Supervisor};
use mcsm_core::store::Store;
use mcsm_core::{CoreCtx, Error, Result};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::task::JoinHandle;

use fake::{config, fake_server, free_port, java_exe, stand_in};

/// How long a test waits for what has to happen.
const PATIENCE: Duration = Duration::from_secs(30);
/// How long it is watched that something does not happen.
const WHILE: Duration = Duration::from_millis(400);
const EVERY: Cause = Cause::Every { minutes: 180 };

type Hook = Box<dyn FnMut(Step) + Send>;
/// Tells that it is reached, and then waits.
type Held = (tokio::sync::oneshot::Sender<()>, mpsc::Receiver<()>);

struct World {
    ctx: CoreCtx,
    paths: Paths,
    supervisor: Arc<Supervisor>,
    backups: Arc<Backups>,
    hook: Arc<Mutex<Option<Hook>>>,
    free: Arc<Mutex<Option<u64>>>,
    servers: Mutex<Vec<PathBuf>>,
    dir: TempDir,
}

/// Something that is held until this is opened or dropped.
struct Gate {
    reached: mpsc::Receiver<()>,
    open: mpsc::Sender<()>,
}

impl Gate {
    async fn wait(&self) {
        let start = Instant::now();
        while self.reached.try_recv().is_err() {
            assert!(start.elapsed() < PATIENCE, "it does not come there");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn open(self) {
        self.open.send(()).unwrap();
    }
}

fn core(paths: &Paths) -> CoreCtx {
    let http = Arc::new(Http::new(paths).unwrap());
    // The Java is there, so nobody is asked for one.
    let nowhere = "http://127.0.0.1:1";
    let store = Arc::new(Store::open(paths).unwrap());
    CoreCtx {
        paths: paths.clone(),
        contents: mcsm_core::content::Contents::new(
            paths,
            store.clone(),
            http.clone(),
            mcsm_core::content::modrinth::Modrinth::at(http.clone(), "http://127.0.0.1:1".into()),
        ),
        store,
        java: Arc::new(JavaStore::new(paths).with_sources(nowhere, nowhere)),
        catalog: Catalog::open(paths, http.clone()),
        jobs: Arc::new(Jobs::new()),
        layout: Arc::new(mcsm_core::layout::LayoutStore::open(paths)),
        plans: Arc::new(PlanStore::open(paths)),
        cores: mcsm_core::cores::Cores::open(paths),
        reach: mcsm_core::reach::Reach::open(paths),
        http,
    }
}

fn supervisor(ctx: &CoreCtx) -> Arc<Supervisor> {
    let options = run::Options {
        stop_limit: PATIENCE,
        free_memory_mb: Arc::new(|| Some(64_000)),
        look_interval: Duration::from_millis(20),
        count_interval: 20 * PATIENCE,
        program_data: None,
        ..run::Options::default()
    };
    Supervisor::with_options(ctx.clone(), options)
}

impl World {
    fn new() -> World {
        World::with(|_| {})
    }

    fn with(change: impl FnOnce(&mut Options)) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let ctx = core(&paths);
        let exe = java_exe(&paths);
        stand_in(&exe, fake_server());
        let supervisor = supervisor(&ctx);
        let hook: Arc<Mutex<Option<Hook>>> = Arc::default();
        let free = Arc::new(Mutex::new(Some(1 << 40)));
        let (hooked, told) = (hook.clone(), free.clone());
        let mut options = Options {
            saved_limit: PATIENCE,
            resume_limit: PATIENCE,
            free_disk: Arc::new(move |_| *told.lock().unwrap()),
            on_step: Arc::new(move |step| {
                // Not kept locked: it can wait, or panic.
                let hook = hooked.lock().unwrap().take();
                if let Some(mut hook) = hook {
                    hook(step);
                    hooked.lock().unwrap().get_or_insert(hook);
                }
            }),
            ..Options::default()
        };
        change(&mut options);
        World {
            backups: Backups::with_options(ctx.clone(), supervisor.clone(), options),
            ctx,
            paths,
            supervisor,
            hook,
            free,
            servers: Mutex::default(),
            dir,
        }
    }

    fn add(&self, id: &str, jvm_args: &str) -> PathBuf {
        self.add_config(&config(id, jvm_args), free_port())
    }

    fn add_config(&self, config: &ServerConfig, port: u16) -> PathBuf {
        let dir = self.paths.servers.join(&config.id);
        self.ctx.store.add(&dir, config).unwrap();
        self.servers.lock().unwrap().push(dir.clone());
        fs::write(dir.join("server.jar"), "").unwrap();
        // For the fake server, which holds nothing of the game: nobody agrees to
        // anything here.
        fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
        let settings = format!("server-ip=127.0.0.1\nserver-port={port}\n");
        fs::write(dir.join("server.properties"), settings).unwrap();
        dir
    }

    /// A server that is off and has a world.
    fn add_off(&self, id: &str) -> PathBuf {
        let dir = self.add(id, "--world");
        fs::create_dir(dir.join("world")).unwrap();
        fs::write(dir.join("world/level.dat"), noise(1, 3000)).unwrap();
        dir
    }

    /// Starts a server and waits until it runs.
    async fn run(&self, id: &str) {
        self.supervisor.start(id, false).await.unwrap();
        self.until(id, |state| matches!(state, RunState::Running { .. }))
            .await;
    }

    async fn until(&self, id: &str, mut done: impl FnMut(&RunState) -> bool) {
        let mut state = self.supervisor.state(id);
        let reached = state.wait_for(|now| done(&now.state));
        tokio::time::timeout(PATIENCE, reached)
            .await
            .expect("it does not come to that state")
            .unwrap();
    }

    fn begin(&self, id: &str, cause: Cause) -> JoinHandle<Result<Auto>> {
        let (backups, id) = (self.backups.clone(), id.to_string());
        tokio::spawn(async move { backups.auto(&id, cause).await })
    }

    async fn make(&self, id: &str, cause: Cause) -> BackupInfo {
        let made = self.backups.auto(id, cause).await.unwrap();
        // What goes for it goes behind it.
        self.looked_at().await;
        match made {
            Auto::Made(info) => info,
            Auto::Nobody => panic!("nobody was there"),
        }
    }

    async fn looked_at(&self) {
        let looked = self.backups.all_looked_at();
        tokio::time::timeout(PATIENCE, looked).await.unwrap();
    }

    async fn listing(&self, id: &str) -> Listing {
        self.looked_at().await;
        self.backups.overview(id).await.unwrap().auto
    }

    fn ids<'a>(&self, listing: &'a Listing) -> Vec<&'a str> {
        listing.backups.iter().map(|one| one.id.as_str()).collect()
    }

    fn plan(&self, id: &str) -> BackupPlan {
        self.ctx.plans.get(id).unwrap().backup
    }

    fn change_plan(&self, id: &str, change: impl FnOnce(&mut BackupPlan)) {
        let changed = self.ctx.plans.change(id, |plans| {
            change(&mut plans.backup);
            Ok(())
        });
        changed.unwrap();
    }

    fn jobs(&self) -> Vec<BackupJob> {
        self.backups.jobs().borrow().clone()
    }

    async fn until_stage(&self, stage: Stage) -> u64 {
        let mut jobs = self.backups.jobs();
        let reached = jobs.wait_for(|jobs| jobs.iter().any(|job| job.stage == stage));
        let jobs = tokio::time::timeout(PATIENCE, reached).await;
        let jobs = jobs.expect("no job comes to that stage").unwrap();
        jobs.iter().find(|job| job.stage == stage).unwrap().id
    }

    fn on_step(&self, hook: impl FnMut(Step) + Send + 'static) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }

    /// Holds the first backup that comes to `step`.
    fn hold(&self, step: Step) -> Gate {
        let (tell, reached) = mpsc::channel();
        let (open, opened) = mpsc::channel::<()>();
        let mut once = Some((tell, opened));
        self.on_step(move |at| {
            if at == step
                && let Some((tell, opened)) = once.take()
            {
                tell.send(()).unwrap();
                // Also opened when the test fails and lets go of the gate.
                let _ = opened.recv();
            }
        });
        Gate { reached, open }
    }

    /// What a backup holds of a file.
    async fn held(&self, id: &str, backup: &str, path: &str) -> Vec<u8> {
        // It has the folder for itself until then.
        self.looked_at().await;
        let home = Home::open(&self.plan(id).dir.unwrap(), id).unwrap();
        let mut contents = home.auto_contents(backup).unwrap();
        let mut entries = contents.entries().iter();
        let at = entries.position(|entry| entry.path == path).unwrap();
        let mut bytes = Vec::new();
        contents.copy(at, &mut bytes).unwrap();
        bytes
    }

    /// The two halves of the world of a fake server, as they are in a backup.
    async fn halves(&self, id: &str, backup: &str) -> [String; 2] {
        // It has the folder for itself until then.
        self.looked_at().await;
        let home = Home::open(&self.plan(id).dir.unwrap(), id).unwrap();
        let mut contents = home.auto_contents(backup).unwrap();
        ["world/level.dat", "world/region.mca"].map(|path| {
            let entries = contents.entries().iter();
            let mut files = entries
                .map(|entry| entry.path == path && matches!(entry.kind, EntryKind::File { .. }));
            let at = files.position(|is_it| is_it).unwrap();
            let mut bytes = Vec::new();
            contents.copy(at, &mut bytes).unwrap();
            String::from_utf8(bytes).unwrap()
        })
    }

    async fn assert_whole(&self, id: &str, backup: &str) {
        let [level, region] = self.halves(id, backup).await;
        assert_eq!(level, region, "it was written to meanwhile");
    }

    /// Nothing says that a server may not be saving.
    fn assert_no_mark(&self) {
        assert!(self.backups.maybe_not_saving().is_empty());
        let file = fs::read_to_string(self.paths.state.join("saving-off.json"));
        assert_eq!(file.unwrap_or("[]".to_string()), "[]");
    }
}

impl Drop for World {
    /// Ends the servers of this test, also when it failed.
    fn drop(&mut self) {
        for dir in self.servers.get_mut().unwrap() {
            let _ = fs::write(dir.join("end-of-test"), "");
        }
        let start = Instant::now();
        let exe = java_exe(&self.paths);
        // The file of a running program cannot be removed.
        while exe.exists() && fs::remove_file(&exe).is_err() {
            if start.elapsed() > PATIENCE {
                assert!(std::thread::panicking(), "a fake server is still running");
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// What a fake server was told about saving.
fn saves(dir: &Path) -> Vec<String> {
    let text = fs::read_to_string(dir.join("saves.txt")).unwrap_or_default();
    text.lines().map(String::from).collect()
}

/// Waits until it was told this many things, since it reads them in its own time.
async fn told(dir: &Path, count: usize) -> Vec<String> {
    let start = Instant::now();
    while saves(dir).len() < count {
        assert!(start.elapsed() < PATIENCE, "only {:?}", saves(dir));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    saves(dir)
}

async fn file(path: &Path) {
    let start = Instant::now();
    while !path.is_file() {
        assert!(start.elapsed() < PATIENCE, "no {}", path.display());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn noise(seed: u64, length: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 24) as u8
    };
    (0..length).map(|_| next()).collect()
}

/// Every file below `dir`, with what is in it.
fn all_in(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(folder) = left.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                left.push(path);
            } else {
                let bytes = fs::read(&path).unwrap();
                found.push((path.strip_prefix(dir).unwrap().to_path_buf(), bytes));
            }
        }
    }
    found.sort();
    found
}

const IN_ORDER: [&str; 3] = ["save-off", "save-all flush", "save-on"];

#[tokio::test]
async fn a_running_server_is_paused_flushed_copied_and_let_go() {
    let world = World::new();
    let dir = world.add("a", "--world");
    world.run("a").await;
    let gate = world.hold(Step::Copying);
    let backup = world.begin("a", EVERY);
    gate.wait().await;
    // Written down as long as it does not save, but nothing to warn of.
    let mark = fs::read_to_string(world.paths.state.join("saving-off.json")).unwrap();
    assert!(mark.contains(r#""server_id": "a""#), "{mark}");
    assert!(world.backups.maybe_not_saving().is_empty());
    assert_eq!(saves(&dir), IN_ORDER[..2]);
    let jobs = world.jobs();
    assert_eq!((jobs[0].work, jobs[0].stage), (Work::Auto, Stage::Copying));
    assert!(world.backups.busy("a"));
    gate.open();

    let Auto::Made(made) = backup.await.unwrap().unwrap() else {
        panic!("nobody was there");
    };
    assert_eq!(made.cause, EVERY);
    assert_eq!(told(&dir, 3).await, IN_ORDER);
    world.assert_whole("a", &made.id).await;
    world.assert_no_mark();
    assert!(!world.backups.busy("a"));
    assert!(matches!(world.jobs()[0].state, JobState::Done));
    // It took the default place, which is noted.
    let home = world.paths.servers.join("_backups").join("서버 a");
    assert_eq!(world.plan("a").dir, Some(home));
    // It writes to its world again.
    let before = fs::read(dir.join("world/level.dat")).unwrap();
    let start = Instant::now();
    while fs::read(dir.join("world/level.dat")).is_ok_and(|now| now == before) {
        assert!(start.elapsed() < PATIENCE, "it does not save");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let whole = world.backups.manual("a", "before the war").await.unwrap();
    assert_eq!(told(&dir, 6).await[3..], IN_ORDER);
    assert_eq!(whole.info.note, "before the war");
    let overview = world.backups.overview("a").await.unwrap();
    assert_eq!(overview.manual.backups, [whole.info]);
}

#[tokio::test]
async fn older_versions_are_told_and_answer_in_their_way() {
    let world = World::new();
    let new = world.add("a", "--world --says Saved_the_world");
    world.run("a").await;
    world.make("a", EVERY).await;
    assert_eq!(told(&new, 3).await, IN_ORDER);

    let mut old = config("b", "--world --says Save_complete.");
    old.game = "1.6.4".to_string();
    let old = world.add_config(&old, free_port());
    world.run("b").await;
    world.make("b", EVERY).await;
    assert_eq!(told(&old, 3).await, ["save-off", "save-all", "save-on"]);
}

#[tokio::test]
async fn a_player_who_says_it_does_not_end_the_wait() {
    for form in ["", " --system-chat"] {
        let world = World::new();
        let dir = world.add("a", &format!("--world --saves-when saved{form}"));
        world.run("a").await;
        let backup = world.begin("a", EVERY);
        file(&dir.join("asked")).await;
        tokio::time::sleep(WHILE).await;
        assert_eq!(world.jobs()[0].stage, Stage::Saving);
        assert_eq!(saves(&dir), IN_ORDER[..2]);
        fs::write(dir.join("saved"), "").unwrap();
        assert!(matches!(backup.await.unwrap(), Ok(Auto::Made(_))));
        assert_eq!(told(&dir, 3).await, IN_ORDER);
    }
}

/// As 26.4.1 says it.
#[tokio::test]
async fn an_answer_with_the_prefix_of_today_is_understood() {
    let world = World::new();
    let dir = world.add("a", "--world --system-chat");
    world.run("a").await;
    let made = world.make("a", EVERY).await;
    assert_eq!(told(&dir, 3).await, IN_ORDER);
    world.assert_whole("a", &made.id).await;
    world.assert_no_mark();
    world.backups.manual("a", "").await.unwrap();

    // One that ends, which it says in the same way.
    let dir = world.add("b", "--world --system-chat --exit-on-save");
    world.run("b").await;
    let made = world.make("b", EVERY).await;
    let last = fs::read_to_string(dir.join("world/level.dat")).unwrap();
    assert_eq!(world.halves("b", &made.id).await, [last.clone(), last]);
}

#[tokio::test]
async fn an_answer_to_what_was_asked_before_does_not_end_the_wait() {
    let world = World::new();
    let dir = world.add("a", "--world --saves-silently");
    world.run("a").await;
    // As a step of a schedule does right before a backup.
    world.supervisor.send("a", "save-all").unwrap();
    let backup = world.begin("a", EVERY);
    told(&dir, 3).await;
    let answer = "echo [12:00:00] [Server thread/INFO]: Saved the game";
    world.supervisor.send("a", answer).unwrap();
    tokio::time::sleep(WHILE).await;
    assert_eq!(world.jobs()[0].stage, Stage::Saving);
    world.supervisor.send("a", answer).unwrap();
    assert!(matches!(backup.await.unwrap(), Ok(Auto::Made(_))));
}

#[tokio::test]
async fn no_answer_is_a_failure_and_saving_goes_on() {
    let world = World::with(|options| options.saved_limit = WHILE);
    let dir = world.add("a", "--world --saves-silently");
    world.run("a").await;
    let failed = world.backups.auto("a", EVERY).await;
    assert!(
        matches!(&failed, Err(Error::NotSaved(id)) if id == "a"),
        "{failed:?}"
    );
    assert_eq!(told(&dir, 3).await, IN_ORDER);
    assert!(world.listing("a").await.backups.is_empty());
    world.assert_no_mark();
    let state = world.jobs().remove(0).state;
    assert!(matches!(state, JobState::Failed(why) if matches!(*why, Error::NotSaved(_))));
}

#[tokio::test]
async fn saving_goes_on_after_every_kind_of_end() {
    let world = World::new();
    let dir = world.add("a", "--world");
    world.run("a").await;
    let mut times = 0;
    let mut let_go = async || {
        times += 1;
        let told = told(&dir, 3 * times).await;
        assert_eq!(told, IN_ORDER.repeat(times), "{times}");
        world.assert_no_mark();
        assert!(world.listing("a").await.backups.is_empty());
    };

    // Too little room is found out before the server is told anything.
    *world.free.lock().unwrap() = Some(1000);
    let failed = world.backups.auto("a", EVERY).await;
    let has_need = |need: u64| need > 256 * 1024 * 1024;
    assert!(
        matches!(failed, Err(Error::NoRoom { need, free: 1000 }) if has_need(need)),
        "{failed:?}"
    );
    let failed = world.backups.manual("a", "").await;
    assert!(matches!(failed, Err(Error::NoRoom { .. })));
    *world.free.lock().unwrap() = None;
    assert!(saves(&dir).is_empty());

    // Stopped by the user.
    let gate = world.hold(Step::Copying);
    let backup = world.begin("a", EVERY);
    gate.wait().await;
    world.backups.cancel(world.jobs()[0].id);
    gate.open();
    assert!(matches!(backup.await.unwrap(), Err(Error::Cancelled)));
    assert!(matches!(world.jobs()[0].state, JobState::Cancelled));
    let_go().await;

    // A file that cannot be read.
    let held = dir.join("world/held");
    fs::write(&held, "x").unwrap();
    let holding = OpenOptions::new().read(true).share_mode(0).open(&held);
    let failed = world.backups.auto("a", EVERY).await;
    assert!(matches!(failed, Err(Error::InUse { .. })), "{failed:?}");
    drop(holding);
    let_go().await;

    // A panic.
    world.on_step(|_| panic!("as the test wants"));
    let failed = world.backups.auto("a", EVERY).await;
    assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
    assert!(matches!(world.jobs()[0].state, JobState::Failed(_)));
    let_go().await;

    // Whoever asked for it is gone. It is made all the same.
    let gate = world.hold(Step::Copying);
    let backup = world.begin("a", EVERY);
    gate.wait().await;
    backup.abort();
    assert!(backup.await.unwrap_err().is_cancelled());
    gate.open();
    world.backups.until_free("a").await;
    assert_eq!(told(&dir, 12).await, IN_ORDER.repeat(4));
    world.assert_no_mark();
    assert_eq!(world.listing("a").await.backups.len(), 1);
}

#[tokio::test]
async fn a_backup_can_be_stopped_while_the_server_saves() {
    let world = World::new();
    let dir = world.add("a", "--world --saves-silently");
    world.run("a").await;
    let backup = world.begin("a", EVERY);
    let job = world.until_stage(Stage::Saving).await;
    world.backups.cancel(job);
    assert!(matches!(backup.await.unwrap(), Err(Error::Cancelled)));
    let start = Instant::now();
    while saves(&dir).last().is_none_or(|last| last != "save-on") {
        assert!(start.elapsed() < PATIENCE, "only {:?}", saves(&dir));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    world.assert_no_mark();
}

#[tokio::test]
async fn a_server_that_ends_meanwhile_is_backed_up_as_a_stopped_one() {
    let world = World::new();
    let dir = world.add("a", "--world");
    for (number, step) in [Step::Copying, Step::Copied].into_iter().enumerate() {
        fs::remove_file(dir.join("saves.txt")).unwrap_or_default();
        world.run("a").await;
        let gate = world.hold(step);
        let backup = world.begin("a", EVERY);
        gate.wait().await;
        world.supervisor.stop("a").await.unwrap();
        gate.open();
        let Ok(Auto::Made(made)) = backup.await.unwrap() else {
            panic!("no backup");
        };
        // One, and with what the server wrote when it ended.
        assert_eq!(world.listing("a").await.backups.len(), number + 1);
        let last = fs::read_to_string(dir.join("world/level.dat")).unwrap();
        assert_eq!(world.halves("a", &made.id).await, [last.clone(), last]);
        world.assert_no_mark();
        // The next run hears nothing of it.
        world.run("a").await;
        tokio::time::sleep(WHILE).await;
        assert_eq!(saves(&dir), IN_ORDER[..2]);
        world.supervisor.stop("a").await.unwrap();
    }
}

#[tokio::test]
async fn a_server_that_ends_instead_of_saving_is_backed_up_as_a_stopped_one() {
    let world = World::new();
    let dir = world.add("a", "--world --exit-on-save");
    world.run("a").await;
    let made = world.make("a", EVERY).await;
    let last = fs::read_to_string(dir.join("world/level.dat")).unwrap();
    assert_eq!(world.halves("a", &made.id).await, [last.clone(), last]);
    assert_eq!(world.listing("a").await.backups.len(), 1);
    world.assert_no_mark();
}

#[tokio::test]
async fn an_ambiguous_save_off_error_leaves_a_recovery_mark() {
    let world = World::new();
    world.add("a", "--world --close-input");
    world.run("a").await;
    let start = Instant::now();
    let closed = "[12:00:00] [Server thread/INFO]: closed";
    while !world
        .supervisor
        .console("a")
        .0
        .iter()
        .any(|line| line.text == closed)
    {
        assert!(start.elapsed() < PATIENCE, "the console did not close");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // That it is closed is only known once a line could not be written, which the
    // backup would else learn sooner or later than its first line.
    while !matches!(
        world.supervisor.send("a", "list"),
        Err(Error::ConsoleClosed(_))
    ) {
        assert!(start.elapsed() < PATIENCE, "it is not noticed");
    }
    let failed = world.backups.auto("a", EVERY).await;
    assert!(
        matches!(&failed, Err(Error::ConsoleClosed(id)) if id == "a"),
        "{failed:?}"
    );
    assert_eq!(world.backups.maybe_not_saving(), ["a"]);
    assert!(world.listing("a").await.backups.is_empty());
    world.supervisor.kill("a").unwrap();
    world.until("a", RunState::is_off).await;
    world.assert_no_mark();
}

#[tokio::test]
async fn an_unsettled_backup_does_not_retry_or_tidy_when_the_server_stops() {
    let (tell, reached) = tokio::sync::oneshot::channel();
    let (open, opened) = mpsc::channel();
    let failure: Arc<Mutex<Option<Held>>> = Arc::default();
    let armed = failure.clone();
    let world = World::with(|options| {
        options.gigabyte = 1;
        options.settle_auto = Arc::new(move |file| {
            if let Some((tell, opened)) = armed.lock().unwrap().take() {
                tell.send(()).unwrap();
                opened.recv().unwrap();
                return Err(std::io::Error::other("manifest sync failed"));
            }
            file.sync_all()
        });
    });
    let dir = world.add_off("a");
    // Until the last one is made, none goes for the room.
    world.change_plan("a", |plan| plan.limit_gb = None);
    let first = world.make("a", EVERY).await;
    fs::write(dir.join("world/region"), noise(81, 400_000)).unwrap();
    let second = world.make("a", EVERY).await;
    let old = world.plan("a").dir.unwrap();
    let kept = all_in(&old);
    world.change_plan("a", |plan| plan.limit_gb = Some(1));
    world.run("a").await;
    *failure.lock().unwrap() = Some((tell, opened));
    let backup = world.begin("a", Cause::OnStop);
    tokio::time::timeout(PATIENCE, reached)
        .await
        .unwrap()
        .unwrap();
    world.supervisor.stop("a").await.unwrap();
    open.send(()).unwrap();
    let failed = backup.await.unwrap();
    assert!(
        matches!(failed, Err(Error::BackupUnsettled(_))),
        "{failed:?}"
    );
    let listing = world.listing("a").await;
    assert_eq!(listing.backups.len(), 3);
    assert_eq!(world.ids(&listing)[1..], [&second.id, &first.id]);
    assert!(kept.iter().all(|(path, bytes)| {
        fs::read(old.join(path))
            .as_ref()
            .is_ok_and(|now| now == bytes)
    }));
    assert_eq!(saves(&dir), IN_ORDER[..2]);
    world.assert_no_mark();
}

/// Has the first piece of the backup that is copied next hold something else, as a
/// drive can have it that said that all is written.
fn damages_next(world: &World, id: &str, times: usize) -> Arc<AtomicUsize> {
    let pieces = world.plan(id).dir.unwrap().join("auto/pieces");
    let there: HashSet<PathBuf> = all_in(&pieces).into_iter().map(|(path, _)| path).collect();
    let damaged = Arc::new(AtomicUsize::new(0));
    let count = damaged.clone();
    world.on_step(move |step| {
        if step != Step::Copied || count.load(Ordering::SeqCst) == times {
            return;
        }
        let mut now = all_in(&pieces).into_iter().map(|(path, _)| path);
        let new = now.find(|path| !there.contains(path)).unwrap();
        fs::write(pieces.join(new), b"\0another").unwrap();
        count.fetch_add(1, Ordering::SeqCst);
    });
    damaged
}

#[tokio::test]
async fn a_backup_that_the_drive_has_otherwise_is_told_and_made_anew() {
    let world = World::with(|options| options.gigabyte = 1);
    let dir = world.add_off("a");
    world.change_plan("a", |plan| plan.limit_gb = Some(1));
    let first = world.make("a", EVERY).await.id;
    fs::write(dir.join("world/region"), noise(82, 300_000)).unwrap();
    let damaged = damages_next(&world, "a", 1);
    let made = world.backups.auto("a", EVERY).await.unwrap();
    let Auto::Made(bad) = made else {
        panic!("nobody was there");
    };
    let listing = world.listing("a").await;
    assert_eq!(damaged.load(Ordering::SeqCst), 1);
    // The one before was there until the new one was read back. Now both are gone.
    let [left] = &listing.backups[..] else {
        panic!("{listing:?}");
    };
    assert!(left.id != first && left.id != bad.id);
    assert_eq!(left.cause, EVERY);
    let region = world.held("a", &left.id, "world/region").await;
    assert!(region == noise(82, 300_000));
    let failed = world.backups.take_failed();
    let is_damaged = |job: &BackupJob| matches!(&job.state, JobState::Failed(why) if matches!(**why, Error::BackupDamaged(_)));
    assert!(failed.len() == 1 && is_damaged(&failed[0]), "{failed:?}");
}

/// What is whole of it can still be put back.
#[tokio::test]
async fn a_bad_one_stays_as_long_as_there_is_room() {
    let world = World::with(|options| options.gigabyte = 200_000);
    let dir = world.add_off("a");
    let first = world.make("a", EVERY).await.id;
    fs::write(dir.join("world/region"), noise(93, 3000)).unwrap();
    damages_next(&world, "a", 1);
    let bad = world.make("a", EVERY).await.id;
    let listing = world.listing("a").await;
    let ids = world.ids(&listing);
    assert_eq!(ids.len(), 3, "{ids:?}");
    assert_eq!(ids[1..], [&bad, &first]);
    let good = ids[0].to_string();
    assert!(world.held("a", &good, "world/region").await == noise(93, 3000));

    fs::write(dir.join("world/region"), noise(95, 300_000)).unwrap();
    world.change_plan("a", |plan| plan.limit_gb = Some(1));
    let last = world.make("a", EVERY).await.id;
    let left = world.listing("a").await;
    assert!(!world.ids(&left).contains(&bad.as_str()));
    assert_eq!(world.ids(&left)[0], last);
}

/// The first try to make another fails, and so does the second.
#[tokio::test]
async fn another_is_made_as_soon_as_it_can_be() {
    let world = World::with(|options| {
        options.look_after = vec![Duration::from_millis(300); 40];
    });
    let dir = world.add_off("a");
    let away = bad_without_a_world(&world, &dir).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(world.listing("a").await.backups.len(), 2);
    fs::rename(&away, dir.join("world")).unwrap();
    let end = Instant::now() + PATIENCE;
    while world.listing("a").await.backups.len() < 3 {
        assert!(Instant::now() < end, "it is not tried again");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Makes a second backup of "a" that the drive has otherwise, and takes the world away
/// before another one can be made of it. Tells where that is then.
async fn bad_without_a_world(world: &World, dir: &Path) -> PathBuf {
    world.make("a", EVERY).await;
    fs::write(dir.join("world/region"), noise(94, 3000)).unwrap();
    let pieces = world.plan("a").dir.unwrap().join("auto/pieces");
    let there = pieces_there(world, "a");
    let (from, away) = (dir.join("world"), world.dir.path().join("away"));
    let to = away.clone();
    world.on_step(move |step| {
        if step == Step::Copied && from.exists() {
            let mut now = all_in(&pieces).into_iter().map(|(path, _)| path);
            let new = now.find(|path| !there.contains(path)).unwrap();
            fs::write(pieces.join(new), b"\0another").unwrap();
            fs::rename(&from, &to).unwrap();
        }
    });
    world.make("a", EVERY).await;
    // Nothing more is done to it.
    world.on_step(|_| {});
    away
}

#[tokio::test]
async fn a_bad_one_is_told_only_once() {
    let world = World::new();
    let dir = world.add_off("a");
    bad_without_a_world(&world, &dir).await;
    for expected in [1, 0] {
        let failed = world.backups.take_failed();
        let told = failed.iter().filter(|job| {
            matches!(&job.state, JobState::Failed(why) if matches!(**why, Error::BackupDamaged(_)))
        });
        assert_eq!(told.count(), expected, "{failed:?}");
        world.backups.look_again().await;
        world.looked_at().await;
    }
}

#[tokio::test]
async fn what_is_looked_at_behind_rests_while_a_backup_is_waited_for() {
    let world = World::new();
    // This one comes first, so it does not wait for the turn of the other.
    world.add_off("a");
    world.add_off("b");
    let id = world.make("a", EVERY).await.id;
    let list = format!("auto/lists/{id}.json");
    fs::write(world.plan("a").dir.unwrap().join(list), "{").unwrap();
    let is_told = || !world.backups.take_failed().is_empty();
    let (reached, is_there) = tokio::sync::oneshot::channel();
    let (go, waits) = mpsc::channel::<()>();
    let mut held: Option<Held> = Some((reached, waits));
    world.on_step(move |step| {
        if step == Step::Copying
            && let Some((reached, waits)) = held.take()
        {
            let _ = reached.send(());
            let _ = waits.recv_timeout(PATIENCE);
        }
    });
    let backups = world.backups.clone();
    let made = tokio::spawn(async move { backups.auto("b", Cause::BeforeWorld).await });
    is_there.await.unwrap();
    world.backups.look_again().await;
    tokio::time::sleep(WHILE).await;
    assert!(!is_told());
    go.send(()).unwrap();
    made.await.unwrap().unwrap();
    world.looked_at().await;
    assert!(is_told());
}

#[tokio::test]
async fn one_that_is_bad_again_and_again_takes_the_place_of_none() {
    let world = World::with(|options| options.gigabyte = 1);
    let dir = world.add_off("a");
    world.change_plan("a", |plan| plan.limit_gb = Some(1));
    let first = world.make("a", EVERY).await.id;
    fs::write(dir.join("world/region"), noise(83, 300_000)).unwrap();
    let damaged = damages_next(&world, "a", usize::MAX);
    world.backups.auto("a", EVERY).await.unwrap();
    let listing = world.listing("a").await;
    assert_eq!(damaged.load(Ordering::SeqCst), 2);
    assert_eq!(world.backups.take_failed().len(), 2);
    // Neither of the bad ones went for another that is no better.
    assert_eq!(listing.backups.len(), 3);
    assert_eq!(world.ids(&listing)[2..], [&first]);

    // When the app starts again it makes one more. Now the drive has what it should,
    // and those before go.
    world.on_step(|_| {});
    world.backups.look_again().await;
    let listing = world.listing("a").await;
    assert_eq!(listing.backups.len(), 1);
    let region = world
        .held("a", &listing.backups[0].id, "world/region")
        .await;
    assert!(region == noise(83, 300_000));
    assert_ne!(listing.backups[0].id, first);
}

/// The names of the pieces that are there.
fn pieces_there(world: &World, id: &str) -> HashSet<PathBuf> {
    let pieces = world.plan(id).dir.unwrap().join("auto/pieces");
    all_in(&pieces).into_iter().map(|(path, _)| path).collect()
}

#[tokio::test]
async fn a_damaged_list_is_told_once_and_is_in_the_way_of_nothing() {
    for is_newest in [true, false] {
        let world = World::with(|options| options.gigabyte = 200_000);
        let dir = world.add_off("a");
        fs::write(dir.join("world/region"), noise(83, 300_000)).unwrap();
        let first = world.make("a", EVERY).await.id;
        fs::write(dir.join("world/region"), noise(84, 300_000)).unwrap();
        let second = world.make("a", EVERY).await.id;
        let bad = if is_newest { &second } else { &first };
        let folder = world.plan("a").dir.unwrap().join("auto");
        let list = folder.join("lists").join(format!("{bad}.json"));
        let whole = fs::read(&list).unwrap();
        fs::write(&list, &whole[..whole.len() / 2]).unwrap();
        fs::write(dir.join("world/region"), noise(85, 300_000)).unwrap();
        let there = pieces_there(&world, "a");

        world.backups.look_again().await;
        let listing = world.listing("a").await;
        assert_eq!(listing.unreadable, 0);
        assert!(!world.ids(&listing).contains(&bad.as_str()));
        let told = world.backups.take_failed();
        // Another was made, and then nothing of the damaged one is left.
        assert_eq!(told.len(), usize::from(is_newest));
        assert_eq!(listing.backups.len(), 2);
        assert!(!list.exists());
        assert!(!there.is_subset(&pieces_there(&world, "a")));

        world.backups.look_again().await;
        world.looked_at().await;
        assert!(world.backups.take_failed().is_empty());
        world.change_plan("a", |plan| plan.limit_gb = Some(1));
        let last = world.make("a", EVERY).await.id;
        assert_eq!(world.ids(&world.listing("a").await), [&last]);
    }
}

#[tokio::test]
async fn what_a_damaged_list_named_stays_while_there_is_no_good_one() {
    let world = World::new();
    let dir = world.add_off("a");
    world.make("a", EVERY).await;
    fs::write(dir.join("world/region"), noise(86, 300_000)).unwrap();
    let second = world.make("a", EVERY).await.id;
    let folder = world.plan("a").dir.unwrap().join("auto");
    let list = folder.join("lists").join(format!("{second}.json"));
    fs::write(&list, "{").unwrap();
    let there = pieces_there(&world, "a");
    // Nothing can be made in its place now.
    let away = world.dir.path().join("away");
    fs::rename(dir.join("world"), &away).unwrap();
    world.backups.look_again().await;
    let listing = world.listing("a").await;
    assert_eq!((listing.backups.len(), listing.unreadable), (1, 1));
    assert!(there.is_subset(&pieces_there(&world, "a")));
    assert_eq!(fs::read(&list).unwrap(), b"{");

    // Nor is it left behind by a move, or what it named.
    let to = world.dir.path().join("other/backups");
    let plan = BackupPlan {
        dir: Some(to.clone()),
        ..world.plan("a")
    };
    world.backups.set_plan("a", plan, true).await.unwrap();
    world.looked_at().await;
    assert!(!list.exists());
    let list = to.join("auto/lists").join(format!("{second}.json"));
    assert_eq!(fs::read(&list).unwrap(), b"{");
    assert!(there.is_subset(&pieces_there(&world, "a")));

    fs::rename(&away, dir.join("world")).unwrap();
    fs::write(dir.join("world/region"), noise(96, 300_000)).unwrap();
    world.make("a", EVERY).await;
    assert!(!list.exists());
    assert!(!there.is_subset(&pieces_there(&world, "a")));
}

/// Of another version of the app, or changed by hand: nobody knows what it is.
#[tokio::test]
async fn a_list_that_is_whole_but_not_understood_stays_where_it_is() {
    let world = World::new();
    world.add_off("a");
    world.make("a", EVERY).await;
    let lists = world.plan("a").dir.unwrap().join("auto/lists");
    let body = r#"{"schema":9}"#;
    let hash = Sha256::digest(body);
    let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    let list = lists.join("9000000000000-1.json");
    fs::write(&list, format!(r#"{{"sha256":"{hash}","list":{body}}}"#)).unwrap();
    world.backups.look_again().await;
    assert_eq!(world.listing("a").await.unreadable, 1);
    assert!(list.exists() && world.backups.take_failed().is_empty());
}

#[tokio::test]
async fn one_that_cannot_be_read_now_is_tried_again_and_holds_up_no_other() {
    let world = World::with(|options| {
        options.look_after = vec![Duration::from_millis(500); 40];
        options.gigabyte = 1;
    });
    let dir = world.add_off("a");
    let other = world.add_off("b");
    for id in ["a", "b"] {
        world.change_plan(id, |plan| plan.limit_gb = Some(1));
        world.make(id, EVERY).await;
    }
    fs::write(dir.join("world/region"), noise(87, 3000)).unwrap();
    let pieces = world.plan("a").dir.unwrap().join("auto/pieces");
    let there = pieces_there(&world, "a");
    let held: Arc<Mutex<Option<File>>> = Arc::default();
    let holding = held.clone();
    world.on_step(move |step| {
        if step == Step::Copied && holding.lock().unwrap().is_none() {
            let mut now = all_in(&pieces).into_iter().map(|(path, _)| path);
            let new = now.find(|path| !there.contains(path)).unwrap();
            let mut options = OpenOptions::new();
            let file = options.read(true).share_mode(0).open(pieces.join(new));
            *holding.lock().unwrap() = Some(file.unwrap());
        }
    });
    world.make("a", EVERY).await;
    assert_eq!(world.listing("a").await.backups.len(), 2);
    fs::write(other.join("world/region"), noise(88, 3000)).unwrap();
    world.make("b", EVERY).await;
    assert_eq!(world.listing("b").await.backups.len(), 1);
    held.lock().unwrap().take();
    let end = Instant::now() + PATIENCE;
    while world.listing("a").await.backups.len() > 1 {
        assert!(Instant::now() < end, "it is not tried again");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(world.backups.take_failed().is_empty());
}

#[tokio::test]
async fn a_backup_stops_where_the_room_begins_that_is_to_stay_free() {
    let world = World::new();
    let dir = world.add_off("a");
    world.make("a", EVERY).await;
    let there = pieces_there(&world, "a");
    fs::write(dir.join("world/region"), noise(89, 3_000_000)).unwrap();
    // The server, or whoever else, writes to the drive meanwhile.
    let free = world.free.clone();
    world.on_step(move |step| {
        if step == Step::Copying {
            *free.lock().unwrap() = Some((256 << 20) - 1);
        }
    });
    for cause in [EVERY, Cause::Manual] {
        *world.free.lock().unwrap() = Some(1 << 40);
        let failed = match cause {
            Cause::Manual => world.backups.manual("a", "").await.map(drop),
            cause => world.backups.auto("a", cause).await.map(drop),
        };
        assert!(matches!(failed, Err(Error::DiskFull { .. })), "{failed:?}");
        // Nothing of it is left there.
        assert_eq!(pieces_there(&world, "a"), there);
        let manual = world.plan("a").dir.unwrap().join("manual");
        assert!(fs::read_dir(manual).map_or(0, Iterator::count) == 0);
    }
}

#[tokio::test]
async fn the_room_for_a_file_that_took_the_place_of_another_is_reckoned() {
    let world = World::new();
    let dir = world.add_off("a");
    let region = dir.join("world/region");
    fs::write(&region, noise(90, 300_000)).unwrap();
    world.make("a", EVERY).await;
    let time = fs::metadata(&region).unwrap().modified().unwrap();
    // What was read a moment ago is read again, but is most likely the same.
    *world.free.lock().unwrap() = Some((256 << 20) + 100_000);
    world.make("a", EVERY).await;
    fs::write(dir.join("other"), noise(91, 300_000)).unwrap();
    fs::rename(dir.join("other"), &region).unwrap();
    let file = OpenOptions::new().write(true).open(&region).unwrap();
    file.set_modified(time).unwrap();
    drop(file);
    let failed = world.backups.auto("a", EVERY).await;
    assert!(matches!(failed, Err(Error::NoRoom { .. })), "{failed:?}");
    *world.free.lock().unwrap() = Some(1 << 40);
    let made = world.make("a", EVERY).await.id;
    assert!(world.held("a", &made, "world/region").await == noise(91, 300_000));

    // So is that for a piece that is gone.
    let pieces = world.plan("a").dir.unwrap().join("auto/pieces");
    for path in pieces_there(&world, "a") {
        let path = pieces.join(path);
        if path.is_file() {
            fs::remove_file(path).unwrap();
        }
    }
    *world.free.lock().unwrap() = Some((256 << 20) + 100_000);
    let failed = world.backups.auto("a", EVERY).await;
    assert!(matches!(failed, Err(Error::NoRoom { .. })), "{failed:?}");
}

/// Also what it has in common with an older one, which was whole when that was made.
#[tokio::test]
async fn all_of_a_backup_is_read_back_before_something_goes_for_it() {
    let world = World::new();
    let dir = world.add_off("a");
    fs::write(dir.join("world/region"), noise(92, 3000)).unwrap();
    world.make("a", EVERY).await;
    std::thread::sleep(Duration::from_secs(5));
    world.make("a", EVERY).await;
    let pieces = world.plan("a").dir.unwrap().join("auto/pieces");
    for path in pieces_there(&world, "a") {
        let path = pieces.join(path);
        if path.is_file() {
            let mut bytes = fs::read(&path).unwrap();
            *bytes.last_mut().unwrap() ^= 1;
            fs::write(&path, bytes).unwrap();
        }
    }
    let made = world.make("a", Cause::BeforeWorld).await.id;
    assert!(world.held("a", &made, "world/region").await == noise(92, 3000));
}

#[tokio::test]
async fn a_console_save_on_spoils_the_copy_without_a_retry() {
    let world = World::new();
    let dir = world.add("a", "--world");
    world.run("a").await;
    for (attempt, step) in [Step::Copying, Step::Copied].into_iter().enumerate() {
        let gate = world.hold(step);
        let backup = world.begin("a", Cause::OnStop);
        gate.wait().await;
        world.supervisor.send("a", "save-on").unwrap();
        gate.open();
        let failed = backup.await.unwrap();
        assert!(
            matches!(&failed, Err(Error::NotSaved(id)) if id == "a"),
            "{failed:?}"
        );
        assert_eq!(
            told(&dir, (attempt + 1) * 4).await,
            ["save-off", "save-all flush", "save-on", "save-on"].repeat(attempt + 1)
        );
        assert!(world.listing("a").await.backups.is_empty());
        world.assert_no_mark();
    }
    // What was typed before spoils nothing.
    world.make("a", Cause::OnStop).await;
}

#[tokio::test]
async fn a_server_that_no_longer_listens_may_not_be_saving() {
    let world = World::new();
    let dir = world.add("a", "--world --close-on-save");
    world.run("a").await;
    let gate = world.hold(Step::Copied);
    let backup = world.begin("a", EVERY);
    gate.wait().await;
    // It has closed its console once this is there.
    let start = Instant::now();
    let closed = "[12:00:00] [Server thread/INFO]: closed";
    while !world
        .supervisor
        .console("a")
        .0
        .iter()
        .any(|line| line.text == closed)
    {
        assert!(start.elapsed() < PATIENCE, "it does not close its console");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let changed = *world.backups.changed().borrow();
    gate.open();
    let failed = backup.await.unwrap();
    assert!(
        matches!(&failed, Err(Error::SavingMayBeOff(id)) if id == "a"),
        "{failed:?}"
    );
    assert_eq!(saves(&dir), IN_ORDER[..2]);
    assert_eq!(world.backups.maybe_not_saving(), ["a"]);
    assert_ne!(*world.backups.changed().borrow(), changed);
    world.supervisor.kill("a").unwrap();
    world.until("a", RunState::is_off).await;
    world.assert_no_mark();
}

#[tokio::test]
async fn a_mark_left_behind_names_the_server_only_while_it_runs() {
    let world = World::new();
    world.add("a", "--world");
    world.run("a").await;
    let gate = world.hold(Step::Copying);
    let backup = world.begin("a", EVERY);
    gate.wait().await;
    // As if the app had died just now.
    let ctx = core(&world.paths);
    let next = Backups::new(ctx.clone(), supervisor(&ctx));
    assert_eq!(next.maybe_not_saving(), ["a"]);
    gate.open();
    backup.await.unwrap().unwrap();
    // That one was not told of it.
    assert_eq!(next.maybe_not_saving(), ["a"]);
    world.supervisor.stop("a").await.unwrap();
    assert!(next.maybe_not_saving().is_empty());

    // One whose number went to another process.
    let mark = format!(
        r#"[{{"server_id":"a","pid":{},"started":1}}]"#,
        std::process::id()
    );
    fs::write(world.paths.state.join("saving-off.json"), mark).unwrap();
    let next = Backups::new(ctx.clone(), supervisor(&ctx));
    assert!(next.maybe_not_saving().is_empty());
    world.assert_no_mark();
}

#[tokio::test]
async fn a_stopped_server_can_be_neither_started_nor_removed_meanwhile() {
    let world = World::new();
    let dir = world.add_off("a");
    let gate = world.hold(Step::Copying);
    let backup = world.begin("a", Cause::OnStop);
    gate.wait().await;
    let refused = world.supervisor.start("a", false).await;
    assert!(
        matches!(refused, Err(StartError::Other(Error::Changing(_)))),
        "{refused:?}"
    );
    let refused = world.ctx.store.forget("a");
    assert!(matches!(refused, Err(Error::Changing(_))), "{refused:?}");
    let waiting = tokio::time::timeout(WHILE, world.backups.until_free("a"));
    assert!(waiting.await.is_err());
    gate.open();
    world.backups.until_free("a").await;
    world.run("a").await;
    assert!(matches!(backup.await.unwrap(), Ok(Auto::Made(_))));
    assert!(saves(&dir).is_empty());
}

#[tokio::test]
async fn one_server_is_copied_at_a_time() {
    let world = World::new();
    world.add_off("a");
    world.add_off("b");
    let first = world.make("b", EVERY).await;
    let gate = world.hold(Step::Copying);
    let a = world.begin("a", EVERY);
    gate.wait().await;
    // An export copies no server, so it does not wait.
    let zip = world.dir.path().join("out.zip");
    world.backups.export("b", &first.id, &zip).await.unwrap();
    assert!(zip.is_file());
    let b = world.begin("b", Cause::Manual);
    tokio::time::sleep(WHILE).await;
    let jobs = world.jobs();
    let of_b = jobs.iter().rfind(|job| job.server_id == "b").unwrap();
    assert_eq!((of_b.work, of_b.stage), (Work::Auto, Stage::Waiting));
    // One that waits can be given up.
    world.backups.cancel(of_b.id);
    assert!(matches!(b.await.unwrap(), Err(Error::Cancelled)));
    assert!(world.backups.busy("a") && !world.backups.busy("b"));
    gate.open();
    a.await.unwrap().unwrap();
}

#[tokio::test]
async fn nobody_online_since_the_last_one_means_no_backup() {
    let world = World::new();
    let port = free_port();
    let args = format!("--world --port {port} --answer-when who");
    let dir = world.add_config(&config("a", &args), port);
    let online = |count: u32| {
        let answer = format!(r#"{{"players":{{"max":77,"online":{count}}}}}"#);
        // In one step, since the server may be reading it.
        fs::write(dir.join("next"), answer).unwrap();
        fs::rename(dir.join("next"), dir.join("who")).unwrap();
    };
    let seen = async |count: u32| {
        let mut overview = world.supervisor.overview("a");
        let seen = overview.wait_for(|now| (now.players.max, now.players.online) == (77, count));
        let seen = tokio::time::timeout(PATIENCE, seen).await;
        seen.expect("it does not say so").unwrap();
    };
    online(0);
    world.run("a").await;
    seen(0).await;
    assert_eq!(world.supervisor.seen_online("a"), None);
    world.make("a", EVERY).await;
    // By an answer of just now: if the PC was slow for a moment, the next one.
    let nobody = async || {
        for _ in 0..20 {
            seen(0).await;
            let before = world.listing("a").await;
            if world.backups.auto("a", EVERY).await.unwrap() == Auto::Nobody {
                assert_eq!(world.listing("a").await, before);
                assert!(world.jobs().is_empty());
                return;
            }
        }
        panic!("it is backed up though nobody was there");
    };
    nobody().await;
    // Asked for by someone, or the last chance.
    world.make("a", Cause::OnStop).await;
    world.make("a", Cause::Schedule { name: "x".into() }).await;

    online(1);
    seen(1).await;
    let now = SystemTime::now();
    assert!(world.supervisor.seen_online("a").unwrap() >= now);
    world.make("a", EVERY).await;
    // Still there after it.
    world.make("a", EVERY).await;
    online(0);
    seen(0).await;
    assert!(world.supervisor.seen_online("a").unwrap() < SystemTime::now());
    world.make("a", EVERY).await;
    nobody().await;

    // While one is in doubt there may be none that is whole.
    let last = world.make("a", Cause::Schedule { name: "x".into() }).await;
    let list = format!("auto/lists/{}.json", last.id);
    let count = world.listing("a").await.backups.len();
    fs::write(world.plan("a").dir.unwrap().join(list), "{").unwrap();
    seen(0).await;
    world.backups.look_again().await;
    let listing = world.listing("a").await;
    assert_eq!((listing.backups.len(), listing.unreadable), (count, 0));

    // An answer that is old says nothing of who came since: the server is slow
    // to say, or its turn to be asked has not come.
    fs::write(dir.join("who"), "wait").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    world.make("a", EVERY).await;
    online(0);

    // Who comes to a server that does not answer may go unseen.
    world.add("b", "--world");
    world.run("b").await;
    world.make("b", EVERY).await;
    world.make("b", EVERY).await;
}

#[tokio::test]
async fn a_server_run_elsewhere_or_left_is_refused() {
    let world = World::new();
    let dir = world.add_off("a");
    let refused = |result: Result<Auto>| {
        assert!(
            matches!(&result, Err(Error::CannotPauseSaving(id)) if id == "a"),
            "{result:?}"
        );
    };
    let lock = dir.join("world/session.lock");
    fs::write(&lock, "x").unwrap();
    let held = OpenOptions::new().read(true).share_mode(0).open(&lock);
    refused(world.backups.auto("a", EVERY).await);
    drop(held);
    world.make("a", EVERY).await;

    // Another program starts it while it is copied.
    let (tell, held) = mpsc::channel();
    world.on_step(move |step| {
        if step == Step::Copying {
            let lock = OpenOptions::new().read(true).share_mode(0).open(&lock);
            tell.send(lock.unwrap()).unwrap();
        }
    });
    refused(world.backups.auto("a", EVERY).await);
    drop(held.recv().unwrap());
    world.hook.lock().unwrap().take();
    assert_eq!(world.listing("a").await.backups.len(), 1);

    world.run("a").await;
    let ctx = core(&world.paths);
    let next = Backups::new(ctx.clone(), supervisor(&ctx));
    refused(next.auto("a", EVERY).await);
    let failed = next.manual("a", "").await.map(|made| made.info);
    assert!(
        matches!(failed, Err(Error::CannotPauseSaving(_))),
        "{failed:?}"
    );
    assert!(saves(&dir).is_empty());
}

#[tokio::test]
async fn a_server_without_a_world_has_nothing_to_back_up() {
    let world = World::new();
    world.add("a", "");
    let failed = world.backups.auto("a", EVERY).await;
    assert!(matches!(failed, Err(Error::NoWorld)), "{failed:?}");
    // The whole of it can be kept all the same.
    world.backups.manual("a", "").await.unwrap();

    // That it failed is told all the same, and once.
    let failed = world.backups.take_failed();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(matches!(&failed[0].state, JobState::Failed(why) if matches!(**why, Error::NoWorld)));
    assert!(world.backups.take_failed().is_empty());
}

#[tokio::test]
async fn one_that_may_be_half_written_never_pushes_the_last_good_one_out() {
    let world = World::with(|options| options.gigabyte = 1000);
    let dir = world.add_off("a");
    let change = |seed| fs::write(dir.join("world/region"), noise(seed, 20_000)).unwrap();
    let unclean = async || match world.backups.auto_unclean("a", Cause::OnStop).await {
        Ok(Auto::Made(made)) => made.id,
        other => panic!("{other:?}"),
    };
    world.change_plan("a", |plan| plan.limit_gb = Some(55));
    let mut made = Vec::new();
    for seed in [1, 2] {
        change(seed);
        made.insert(0, world.make("a", EVERY).await.id);
    }
    let good = made[0].clone();
    // Room for two, but the newest three stay as well.
    for seed in [3, 4, 5] {
        change(seed);
        let last = unclean().await;
        let left = world.listing("a").await;
        made.insert(0, last);
        let mut kept = made[..3].to_vec();
        if !kept.contains(&good) {
            kept.push(good.clone());
        }
        assert_eq!(world.ids(&left), kept);
    }
    change(6);
    let next = world.make("a", EVERY).await.id;
    let left = world.listing("a").await;
    assert_eq!(left.backups.len(), 2);
    assert_eq!(world.ids(&left)[0], &next);
}

#[tokio::test]
async fn a_server_that_always_ends_with_another_code_keeps_to_its_limit() {
    let world = World::with(|options| options.gigabyte = 1000);
    let dir = world.add_off("a");
    let mut made = Vec::new();
    for (seed, limit) in [(1, 95), (2, 95), (3, 95), (4, 95), (5, 95), (6, 45)] {
        fs::write(dir.join("world/region"), noise(seed, 20_000)).unwrap();
        world.change_plan("a", |plan| plan.limit_gb = Some(limit));
        // What the page says before it asks is what goes.
        let plan = world.plan("a");
        let said = world.backups.would_delete("a", &plan).await.unwrap();
        let before = world.listing("a").await.backups.len();
        let backup = world.backups.auto_unclean("a", Cause::OnStop).await;
        let Ok(Auto::Made(backup)) = backup else {
            panic!("{backup:?}");
        };
        made.insert(0, backup.id);
        let left = world.listing("a").await;
        let count = if limit == 45 { 3 } else { made.len().min(4) };
        assert_eq!(world.ids(&left), made[..count], "{seed}");
        if limit == 45 {
            assert_eq!(said, before + 1 - count);
        }
    }
}

#[tokio::test]
async fn a_list_says_when_the_server_did_not_end_in_order() {
    let world = World::new();
    world.add("a", "--world");
    let says = |id: &str| {
        let lists = world.plan("a").dir.unwrap().join("auto").join("lists");
        let list = fs::read_to_string(lists.join(format!("{id}.json"))).unwrap();
        list.contains(r#""unclean":true"#)
    };
    world.run("a").await;
    assert!(!says(&world.make("a", EVERY).await.id), "it runs");
    world.supervisor.stop("a").await.unwrap();
    assert!(!says(&world.make("a", EVERY).await.id), "it ended with 0");
    for command in ["exit 3", ""] {
        world.run("a").await;
        match command {
            "" => world.supervisor.kill("a").unwrap(),
            command => world.supervisor.send("a", command).unwrap(),
        }
        let mut state = world.supervisor.state("a");
        state.wait_for(|now| now.state.is_off()).await.unwrap();
        assert!(says(&world.make("a", EVERY).await.id), "{command}");
    }
    // A start that is given up tells nothing of the run before.
    let given_up = async {
        tokio::join!(
            biased;
            world.supervisor.start("a", false),
            world.supervisor.stop("a"),
        )
    };
    assert!(given_up.await.0.is_err());
    let now = world.supervisor.state("a").borrow().state.clone();
    assert_eq!(now, RunState::Stopped);
    let bad = world.make("a", EVERY).await.id;
    assert!(says(&bad), "no other run has ended since");
    // Nor does a new start of the app.
    let next = Backups::new(world.ctx.clone(), supervisor(&world.ctx));
    let Ok(Auto::Made(made)) = next.auto("a", EVERY).await else {
        panic!("nobody was there");
    };
    assert!(says(&made.id), "the app was started anew");
    // It has the folder for itself until then, and the first app goes on.
    let looked = tokio::time::timeout(PATIENCE, next.all_looked_at());
    looked.await.expect("the backups are still looked at");

    world.run("a").await;
    let good = world.make("a", EVERY).await.id;
    assert!(!says(&good), "it runs again");
    world.supervisor.kill("a").unwrap();
    world.until("a", |state| state.is_off()).await;
    // What is put back is as good as it was when it was backed up.
    for (backup, is_bad) in [(good, false), (bad, true)] {
        let put_back = world
            .backups
            .restore("a", Tab::Auto, &backup, What::World, false);
        put_back.await.unwrap();
        assert_eq!(says(&world.make("a", EVERY).await.id), is_bad);
    }
    world.run("a").await;
    world.supervisor.stop("a").await.unwrap();
    assert!(!says(&world.make("a", EVERY).await.id), "it ended with 0");
}

#[tokio::test]
async fn the_limit_takes_old_automatic_ones_only() {
    let world = World::with(|options| options.gigabyte = 1000);
    let dir = world.add_off("a");
    world.change_plan("a", |plan| plan.limit_gb = None);
    let mut made = Vec::new();
    for number in 0..5 {
        fs::write(dir.join("world/region"), noise(10 + number, 20_000)).unwrap();
        made.push(world.make("a", EVERY).await.id);
    }
    made.reverse();
    assert_eq!(world.ids(&world.listing("a").await), made);
    let overview = world.backups.overview("a").await.unwrap();
    assert!(overview.limit.is_none() && !overview.is_over());
    world.backups.keep("a", &made[4], true).await.unwrap();

    // Room for three of them, one of which is kept.
    world.change_plan("a", |plan| plan.limit_gb = Some(75));
    let newest = world.make("a", EVERY).await.id;
    let left = world.listing("a").await;
    assert_eq!(world.ids(&left), [&newest, &made[0], &made[1], &made[4]]);
    let overview = world.backups.overview("a").await.unwrap();
    assert_eq!(overview.limit, Some(75_000));
    assert!(!overview.is_over(), "{overview:?}");

    // The whole ones alone are over it.
    fs::write(dir.join("map"), noise(99, 80_000)).unwrap();
    assert!(world.backups.manual_would_exceed("a").await.unwrap());
    let whole = world.backups.manual("a", "").await.unwrap().info;
    // Nothing goes for a whole one.
    assert_eq!(world.listing("a").await.backups.len(), 4);
    let last = world.make("a", EVERY).await.id;
    let overview = world.backups.overview("a").await.unwrap();
    assert_eq!(world.ids(&overview.auto), [&last, &made[4]]);
    assert_eq!(overview.manual.backups, [whole]);
    assert!(overview.is_over());
    // What they used went too.
    assert!(overview.auto.bytes < 60_000, "{}", overview.auto.bytes);

    // What is made before something is put back takes none away.
    world.backups.keep("a", &made[4], false).await.unwrap();
    world.make("a", Cause::BeforeRestore).await;
    assert_eq!(world.listing("a").await.backups.len(), 3);
}

#[tokio::test]
async fn would_delete_tells_what_a_lower_limit_takes() {
    let world = World::with(|options| options.gigabyte = 1000);
    let dir = world.add_off("a");
    world.change_plan("a", |plan| plan.limit_gb = None);
    let plan = world.plan("a");
    assert_eq!(world.backups.would_delete("a", &plan).await.unwrap(), 0);
    for number in 0..6 {
        fs::write(dir.join("world/region"), noise(10 + number, 20_000)).unwrap();
        world.make("a", EVERY).await;
    }
    let mut sum = 0;
    for limit in [500, 110, 70, 45, 0] {
        let plan = BackupPlan {
            limit_gb: Some(limit),
            ..world.plan("a")
        };
        let before = world.listing("a").await.backups.len();
        let said = world.backups.would_delete("a", &plan).await.unwrap();
        // Asking changes nothing, and neither does the plan by itself.
        world.backups.set_plan("a", plan, false).await.unwrap();
        assert_eq!(world.listing("a").await.backups.len(), before);
        world.make("a", EVERY).await;
        let after = world.listing("a").await.backups.len();
        assert_eq!(said, before + 1 - after, "{limit}");
        sum += said;
    }
    assert!(sum > 5);
    assert_eq!(world.listing("a").await.backups.len(), 1);
}

/// Which of them, the oldest first, and of which server.
#[tokio::test]
async fn would_delete_which_names_what_a_lower_limit_takes() {
    let world = World::with(|options| options.gigabyte = 1000);
    let dir = world.add_off("a");
    world.change_plan("a", |plan| plan.limit_gb = None);
    for number in 0..6 {
        fs::write(dir.join("world/region"), noise(10 + number, 20_000)).unwrap();
        world.make("a", EVERY).await;
    }
    let plan = BackupPlan {
        limit_gb: Some(70),
        ..world.plan("a")
    };
    let doomed = world.backups.would_delete_which("a", &plan).await.unwrap();
    assert!(!doomed.is_empty());
    assert!(doomed.iter().all(|one| one.server == "a"));
    assert!(doomed.windows(2).all(|two| two[0].at <= two[1].at));
    world.backups.set_plan("a", plan, false).await.unwrap();
    world.make("a", EVERY).await;
    let left = world.listing("a").await;
    let left = world.ids(&left);
    assert!(
        doomed.iter().all(|one| !left.contains(&one.id.as_str())),
        "{left:?}"
    );
}

#[tokio::test]
async fn the_limit_leaves_the_last_one_from_before_a_restore() {
    let world = World::with(|options| options.gigabyte = 1000);
    let dir = world.add_off("a");
    world.change_plan("a", |plan| plan.limit_gb = None);
    let mut made = Vec::new();
    for (number, cause) in [EVERY, Cause::BeforeRestore, Cause::BeforeRestore, EVERY]
        .into_iter()
        .enumerate()
    {
        fs::write(dir.join("world/region"), noise(40 + number as u64, 20_000)).unwrap();
        made.push(world.make("a", cause).await.id);
    }
    // Room for one of them beside the next.
    let plan = BackupPlan {
        limit_gb: Some(30),
        ..world.plan("a")
    };
    let said = world.backups.would_delete("a", &plan).await.unwrap();
    world.backups.set_plan("a", plan, false).await.unwrap();
    fs::write(dir.join("world/region"), noise(50, 20_000)).unwrap();
    let newest = world.make("a", EVERY).await.id;
    // The world as it was before the last restore is only in that one.
    let left = world.listing("a").await;
    assert_eq!(world.ids(&left), [&newest, &made[2]]);
    assert_eq!(said, 3);
}

#[tokio::test]
async fn backups_are_used_though_a_server_lies_in_their_folder() {
    let world = World::new();
    let dir = world.add_off("a");
    // As it could come about before such a server was refused: one right in the
    // folder of the backups, and one in a backup that was unpacked beside its zip.
    let place = world.dir.path().join("kept");
    let inner = [place.join("birch"), place.join("manual").join("unpacked")];
    let piece = "0a".to_string() + &"1".repeat(62);
    let server = world
        .ctx
        .store
        .with_server("a", |server| Ok(server.clone()));
    drop(Home::create(&place, &server.unwrap()).unwrap());
    for (id, inner) in ["b", "c"].into_iter().zip(&inner) {
        world.ctx.store.add(inner, &config(id, "")).unwrap();
        // Named as what the app removes of its own.
        for name in [".tmpAbC123", "backup.json", "x.zip", "abcdef.part", &piece] {
            fs::write(inner.join(name), name).unwrap();
        }
        fs::create_dir_all(inner.join("auto/pieces/0a")).unwrap();
        fs::write(inner.join("auto/pieces/0a").join(&piece), "piece").unwrap();
        fs::create_dir_all(inner.join("auto/lists")).unwrap();
        fs::write(inner.join("auto/lists/.tmpAbC123"), "list").unwrap();
    }
    world.change_plan("a", |plan| plan.dir = Some(place.clone()));
    let there: Vec<_> = inner.iter().map(|inner| all_in(inner)).collect();

    // Listed, made, deleted, written out and put back.
    assert!(world.listing("a").await.backups.is_empty());
    let first = world.make("a", EVERY).await;
    fs::write(dir.join("world/region"), noise(3, 400_000)).unwrap();
    let second = world.make("a", EVERY).await;
    world.backups.manual("a", "").await.unwrap();
    world
        .backups
        .delete("a", Tab::Auto, &first.id)
        .await
        .unwrap();
    let zip = world.dir.path().join("out.zip");
    world.backups.export("a", &second.id, &zip).await.unwrap();
    assert!(zip.is_file());
    fs::write(dir.join("world/region"), "later").unwrap();
    let restored = world
        .backups
        .restore("a", Tab::Auto, &second.id, What::World, false);
    restored.await.unwrap();
    assert_eq!(
        fs::read(dir.join("world/region")).unwrap(),
        noise(3, 400_000)
    );
    for (inner, there) in inner.iter().zip(&there) {
        assert_eq!(&all_in(inner), there);
    }

    // And taken along to another folder. The servers stay where they are.
    let new = world.dir.path().join("other");
    let plan = BackupPlan {
        dir: Some(new.clone()),
        ..world.plan("a")
    };
    let before = world.listing("a").await.backups;
    assert_eq!(before.len(), 2);
    world.backups.set_plan("a", plan, true).await.unwrap();
    assert_eq!(world.listing("a").await.backups, before);
    assert!(!place.join("auto").exists());
    for (inner, there) in inner.iter().zip(&there) {
        assert_eq!(&all_in(inner), there);
    }
    // No backups are put where a server lies, as before.
    let back = BackupPlan {
        dir: Some(place.clone()),
        ..world.plan("a")
    };
    let refused = world.backups.set_plan("a", back, true).await;
    assert!(
        matches!(refused, Err(Error::BackupPlace(BadPlace::HoldsServer))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn the_folders_of_both_places_are_held_while_the_backups_move() {
    let world = World::new();
    let dir = world.add_off("a");
    world.make("a", EVERY).await;
    fs::write(dir.join("world/region"), noise(7, 300_000)).unwrap();
    world.make("a", EVERY).await;
    let old = world.plan("a").dir.unwrap();
    let new = world.dir.path().join("other");
    // What whoever puts a link in the place of a folder has to do first.
    let folders: Vec<PathBuf> = [&old, &new]
        .into_iter()
        .flat_map(|place| ["auto", "auto/lists", "auto/pieces"].map(|name| place.join(name)))
        .collect();
    let loose: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let (tried, found) = (folders.clone(), loose.clone());
    world.on_step(move |step| {
        if step != Step::Moved {
            return;
        }
        for folder in tried.iter().rev() {
            let aside = folder.with_extension("aside");
            if fs::rename(folder, &aside).is_ok() {
                fs::rename(&aside, folder).unwrap();
                found.lock().unwrap().push(folder.clone());
            }
        }
    });
    let plan = BackupPlan {
        dir: Some(new.clone()),
        ..world.plan("a")
    };
    world.backups.set_plan("a", plan, true).await.unwrap();
    assert_eq!(*loose.lock().unwrap(), Vec::<PathBuf>::new());
    assert_eq!(world.listing("a").await.backups.len(), 2);
    assert!(!old.join("auto").exists());
}

#[tokio::test]
async fn moving_the_folder_takes_all_or_nothing() {
    let world = World::new();
    let dir = world.add_off("a");
    let first = world.make("a", EVERY).await;
    fs::write(dir.join("world/region"), noise(7, 700_000)).unwrap();
    world.make("a", EVERY).await;
    world.backups.keep("a", &first.id, true).await.unwrap();
    world.backups.manual("a", "all").await.unwrap();
    let old = world.plan("a").dir.unwrap();
    // What the user put there.
    for own in ["mine.txt", "manual/mine.zip", "auto/lists/mine.json.txt"] {
        fs::write(old.join(own), "mine").unwrap();
    }
    let (plan, there) = (world.plan("a"), all_in(&old));
    let overview = world.backups.overview("a").await.unwrap();
    let new = world.dir.path().join("other").join("backups");
    let to = |dir: &Path| BackupPlan {
        dir: Some(dir.to_path_buf()),
        on_stop: true,
        ..plan.clone()
    };
    let unchanged = async || {
        assert_eq!(world.plan("a"), plan);
        assert_eq!(all_in(&old), there);
        assert!(!new.parent().unwrap().exists());
        let now = world.backups.overview("a").await.unwrap();
        assert_eq!(now.auto, overview.auto);
    };

    // A piece that does not arrive as it was.
    let pieces = new.join("auto/pieces");
    world.on_step(move |step| {
        if step == Step::Moved {
            let folder = fs::read_dir(&pieces).unwrap().next().unwrap().unwrap();
            let piece = fs::read_dir(folder.path()).unwrap().next().unwrap();
            fs::write(piece.unwrap().path(), "\0broken").unwrap();
        }
    });
    let failed = world.backups.set_plan("a", to(&new), true).await;
    assert!(matches!(failed, Err(Error::BackupDamaged(_))), "{failed:?}");
    unchanged().await;

    // Stopped by the user.
    let gate = world.hold(Step::Moved);
    let (backups, wanted) = (world.backups.clone(), to(&new));
    let moving = tokio::spawn(async move { backups.set_plan("a", wanted, true).await });
    gate.wait().await;
    let job = world.jobs().remove(0);
    assert_eq!(job.work, Work::Move);
    world.backups.cancel(job.id);
    gate.open();
    assert!(matches!(moving.await.unwrap(), Err(Error::Cancelled)));
    unchanged().await;

    // No room there.
    *world.free.lock().unwrap() = Some(5);
    let failed = world.backups.set_plan("a", to(&new), true).await;
    assert!(matches!(failed, Err(Error::NoRoom { .. })), "{failed:?}");
    *world.free.lock().unwrap() = None;
    unchanged().await;

    // A folder that cannot take them.
    let failed = world.backups.set_plan("a", to(&dir.join("b")), true).await;
    let is_inside = matches!(failed, Err(Error::BackupPlace(BadPlace::InServer)));
    assert!(is_inside, "{failed:?}");
    unchanged().await;

    world.backups.set_plan("a", to(&new), true).await.unwrap();
    assert_eq!(world.plan("a"), to(&new));
    let now = world.backups.overview("a").await.unwrap();
    assert_eq!(now.auto.backups, overview.auto.backups);
    // A file that was copied was written anew: whoever had chosen it before is told
    // that it is gone, and chooses again.
    let without_stamps = |listing: &Listing| {
        let mut backups = listing.backups.clone();
        backups.iter_mut().for_each(|one| one.stamp.clear());
        backups
    };
    assert_eq!(
        without_stamps(&now.manual),
        without_stamps(&overview.manual)
    );
    assert!(
        now.auto
            .backups
            .iter()
            .any(|one| one.id == first.id && one.kept)
    );
    // The record stays with what the user has there: without it nobody could tell
    // whose the folder is.
    let left: Vec<PathBuf> = all_in(&old).into_iter().map(|(path, _)| path).collect();
    let own = [
        "auto/lists/mine.json.txt",
        "backup.json",
        "manual/mine.zip",
        "mine.txt",
    ];
    assert_eq!(left, own.map(PathBuf::from));
    world.make("a", EVERY).await;

    // Without them: they stay, unlisted, and are found again.
    let third = world.dir.path().join("third");
    world
        .backups
        .set_plan("a", to(&third), false)
        .await
        .unwrap();
    assert!(world.listing("a").await.backups.is_empty());
    world.backups.set_plan("a", to(&new), false).await.unwrap();
    assert_eq!(world.listing("a").await.backups.len(), 3);
    // Into one that has some of its own, and then nothing is left behind.
    world.backups.set_plan("a", to(&third), true).await.unwrap();
    assert_eq!(world.listing("a").await.backups.len(), 3);
    assert!(all_in(&new).is_empty());
}

#[tokio::test]
async fn a_folder_with_an_unreadable_automatic_backup_cannot_move() {
    let world = World::new();
    world.add_off("a");
    let made = world.make("a", EVERY).await;
    let plan = world.plan("a");
    let old = plan.dir.as_ref().unwrap();
    let files = all_in(old);
    let list = old.join("auto/lists").join(format!("{}.json", made.id));
    let mut options = OpenOptions::new();
    let held = options.read(true).share_mode(0).open(list).unwrap();
    let new = world.dir.path().join("new");
    let wanted = BackupPlan {
        dir: Some(new.clone()),
        ..plan.clone()
    };
    let failed = world.backups.set_plan("a", wanted, true).await;
    assert!(matches!(failed, Err(Error::BackupDamaged(_))), "{failed:?}");
    drop(held);
    assert_eq!(world.plan("a"), plan);
    assert_eq!(all_in(old), files);
    assert!(!new.exists());
}

#[tokio::test]
async fn a_folder_with_a_busy_whole_backup_cannot_move() {
    let world = World::new();
    world.add_off("a");
    world.make("a", EVERY).await;
    let made = world.backups.manual("a", "").await.unwrap();
    let plan = world.plan("a");
    let old = plan.dir.as_ref().unwrap();
    let files = all_in(old);
    let zip = old.join("manual").join(made.info.id);
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(zip)
        .unwrap();
    let new = world.dir.path().join("new");
    let wanted = BackupPlan {
        dir: Some(new.clone()),
        ..plan.clone()
    };
    let failed = world.backups.set_plan("a", wanted, true).await;
    drop(held);
    assert!(matches!(failed, Err(Error::InUse { .. })), "{failed:?}");
    assert_eq!(world.plan("a"), plan);
    assert_eq!(all_in(old), files);
    assert!(!new.exists());
}

#[tokio::test]
async fn a_piece_already_missing_does_not_prevent_a_move() {
    let world = World::new();
    world.add_off("a");
    let made = world.make("a", EVERY).await;
    let plan = world.plan("a");
    let old = plan.dir.as_ref().unwrap();
    let piece = &all_in(old)
        .into_iter()
        .find(|(path, _)| path.starts_with("auto/pieces"))
        .unwrap()
        .0;
    fs::remove_file(old.join(piece)).unwrap();
    let new = world.dir.path().join("new");
    let wanted = BackupPlan {
        dir: Some(new.clone()),
        ..plan
    };
    world
        .backups
        .set_plan("a", wanted.clone(), true)
        .await
        .unwrap();
    assert_eq!(world.plan("a"), wanted);
    assert_eq!(world.ids(&world.listing("a").await), [&made.id]);
    assert!(!new.join(piece).exists());
}

#[tokio::test]
async fn a_queued_move_to_the_same_folder_succeeds() {
    let world = World::new();
    world.add_off("a");
    let made = world.make("a", EVERY).await;
    let new = world.dir.path().join("new");
    let wanted = BackupPlan {
        dir: Some(new.clone()),
        ..world.plan("a")
    };
    let gate = world.hold(Step::Moved);
    let (backups, plan) = (world.backups.clone(), wanted.clone());
    let first = tokio::spawn(async move { backups.set_plan("a", plan, true).await });
    gate.wait().await;
    let (backups, plan) = (world.backups.clone(), wanted.clone());
    let second = tokio::spawn(async move { backups.set_plan("a", plan, true).await });
    world.until_stage(Stage::Waiting).await;
    let files = all_in(&new);
    gate.open();
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    assert_eq!(world.plan("a"), wanted);
    assert_eq!(world.ids(&world.listing("a").await), [&made.id]);
    assert_eq!(all_in(&new), files);
}

#[tokio::test]
async fn choosing_the_old_folder_waits_for_the_move_away() {
    let world = World::new();
    world.add_off("a");
    let made = world.make("a", EVERY).await;
    let old = world.plan("a");
    let new = world.dir.path().join("new");
    let wanted = BackupPlan {
        dir: Some(new),
        ..old.clone()
    };
    let gate = world.hold(Step::Moved);
    let backups = world.backups.clone();
    let first = tokio::spawn(async move { backups.set_plan("a", wanted, true).await });
    gate.wait().await;
    let (backups, plan) = (world.backups.clone(), old.clone());
    let mut second = tokio::spawn(async move { backups.set_plan("a", plan, true).await });
    assert!(
        tokio::time::timeout(WHILE, &mut second).await.is_err(),
        "the second move used the old plan"
    );
    gate.open();
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    assert_eq!(world.plan("a"), old);
    assert_eq!(world.ids(&world.listing("a").await), [&made.id]);
}

#[tokio::test]
async fn a_plan_can_be_changed_while_a_backup_is_made() {
    let world = World::new();
    world.add_off("a");
    let gate = world.hold(Step::Copying);
    let backup = world.begin("a", EVERY);
    gate.wait().await;
    let dir = world.plan("a").dir;
    // The screen may not know of the folder yet.
    let plan = BackupPlan {
        dir: None,
        keep_days: None,
        ..world.plan("a")
    };
    world.backups.set_plan("a", plan, true).await.unwrap();
    assert_eq!(
        (world.plan("a").dir, world.plan("a").keep_days),
        (dir, None)
    );
    gate.open();
    backup.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_unplugged_drive_is_told_and_nothing_is_made() {
    let world = World::new();
    world.add_off("a");
    world.make("a", EVERY).await;
    let home = world.plan("a").dir.unwrap();
    let away = world.dir.path().join("away");
    fs::rename(&home, &away).unwrap();
    let is_missing = |error: Error| {
        assert!(
            matches!(error, Error::BackupPlace(BadPlace::Missing)),
            "{error:?}"
        );
        assert!(!home.exists());
    };
    is_missing(world.backups.auto("a", EVERY).await.unwrap_err());
    is_missing(world.backups.manual("a", "").await.unwrap_err());
    is_missing(world.backups.overview("a").await.unwrap_err());
    let plan = BackupPlan {
        dir: Some(world.dir.path().join("new")),
        ..world.plan("a")
    };
    is_missing(world.backups.set_plan("a", plan, true).await.unwrap_err());
    assert!(!world.dir.path().join("new").exists());
    fs::rename(&away, &home).unwrap();
    assert_eq!(world.listing("a").await.backups.len(), 1);
}

#[tokio::test]
async fn backups_are_deleted_and_noted_one_by_one() {
    let world = World::new();
    let dir = world.add_off("a");
    let before = world.backups.overview("a").await.unwrap();
    assert_eq!((before.auto, before.manual), Default::default());
    let first = world.make("a", EVERY).await.id;
    fs::write(dir.join("world/region"), noise(7, 30_000)).unwrap();
    let second = world.make("a", EVERY).await.id;
    let whole = world.backups.manual("a", "").await.unwrap().info.id;
    let changed = *world.backups.changed().borrow();

    world.backups.set_note("a", &whole, "later").await.unwrap();
    world.backups.keep("a", &first, true).await.unwrap();
    let kept = world.backups.delete("a", Tab::Auto, &first).await;
    assert!(matches!(kept, Err(Error::BackupKept)), "{kept:?}");
    world.backups.delete("a", Tab::Auto, &second).await.unwrap();
    let now = world.backups.overview("a").await.unwrap();
    assert_eq!(now.manual.backups[0].note, "later");
    assert_eq!(world.ids(&now.auto), [first]);
    assert!(now.auto.bytes < 10_000, "{}", now.auto.bytes);
    world
        .backups
        .delete("a", Tab::Manual, &whole)
        .await
        .unwrap();
    let now = world.backups.overview("a").await.unwrap();
    assert!(now.manual.backups.is_empty());
    assert_ne!(*world.backups.changed().borrow(), changed);
}

#[tokio::test]
async fn what_a_stopped_app_left_goes_at_the_first_use() {
    let world = World::new();
    world.add_off("a");
    world.make("a", EVERY).await;
    let home = world.plan("a").dir.unwrap();
    let left = home.join("auto/lists/.tmpabc123");
    File::create(&left).unwrap();
    let ctx = core(&world.paths);
    let next = Backups::new(ctx.clone(), supervisor(&ctx));
    next.overview("a").await.unwrap();
    assert!(left.exists());
    next.manual("a", "").await.unwrap();
    assert!(!left.exists());
}

/// The curve of the overview marks a backup that succeeded, automatic or whole,
/// and none that failed.
#[tokio::test]
async fn a_backup_that_succeeds_is_marked_on_the_curve() {
    let world = World::new();
    world.add_off("a");
    let overview = world.supervisor.overview("a");
    let marks = || -> Vec<MarkKind> {
        let marks = overview.borrow().marks.clone();
        marks.into_iter().map(|mark| mark.kind).collect()
    };

    *world.free.lock().unwrap() = Some(0);
    assert!(world.backups.auto("a", EVERY).await.is_err());
    assert_eq!(marks(), []);

    *world.free.lock().unwrap() = Some(1 << 40);
    world.make("a", EVERY).await;
    assert_eq!(marks(), [MarkKind::Backup { manual: false }]);

    world.backups.manual("a", "").await.unwrap();
    assert_eq!(
        marks(),
        [
            MarkKind::Backup { manual: false },
            MarkKind::Backup { manual: true }
        ]
    );
}

/// Only a whole backup that is listed has a place to be shown.
#[tokio::test]
async fn only_a_listed_whole_backup_has_a_place_to_be_shown() {
    let world = World::new();
    world.add_off("a");
    let made = world.backups.manual("a", "").await.unwrap().info;

    let (dir, at) = world.backups.whole_place("a", &made.id).await.unwrap();
    assert!(dir.join(at.as_str()).is_file());
    assert!(!dir.to_string_lossy().starts_with(r"\\?\"));

    // A file beside the backups is none of them.
    fs::write(dir.join("manual/other.zip"), "not a backup").unwrap();
    for unlisted in ["other.zip", "none.zip", "..", "../backup.json"] {
        let shown = world.backups.whole_place("a", unlisted).await;
        assert!(matches!(shown, Err(Error::UnknownBackup(_))), "{unlisted}");
    }
}

/// What an archive or a tool that syncs made of the names: Windows finds a file
/// in whatever letters, and so the backups are read.
/// There are backups in the new folder from when they were there before, and one of
/// their pieces is bad. The move mends it, and does not take it away when it fails.
#[tokio::test]
async fn a_move_that_fails_leaves_what_backups_there_need() {
    let world = World::new();
    let dir = world.add_off("a");
    fs::write(dir.join("world/region"), noise(71, 300_000)).unwrap();
    let first = world.make("a", EVERY).await.id;
    let old = world.plan("a").dir.unwrap();
    let new = world.dir.path().join("other");
    for (name, _) in all_in(&old) {
        fs::create_dir_all(new.join(&name).parent().unwrap()).unwrap();
        fs::copy(old.join(&name), new.join(&name)).unwrap();
    }
    let before = all_in(&new);
    let is_piece = |name: &Path| name.starts_with("auto/pieces");
    let bad = before.iter().find(|(name, _)| is_piece(name)).unwrap();
    fs::write(new.join(&bad.0), b"\0another").unwrap();
    fs::write(dir.join("world/region"), noise(72, 300_000)).unwrap();
    world.make("a", EVERY).await;

    let plan = BackupPlan {
        dir: Some(new.clone()),
        ..world.plan("a")
    };
    let backups = world.backups.clone();
    let (server, cancelled) = (world.backups.clone(), plan.clone());
    world.on_step(move |step| {
        if step == Step::Moved {
            let job = server.jobs().borrow()[0].id;
            server.cancel(job);
        }
    });
    let failed = backups.set_plan("a", cancelled, true).await;
    assert!(matches!(failed, Err(Error::Cancelled)), "{failed:?}");
    assert_eq!(world.plan("a").dir.unwrap(), old);
    assert_eq!(all_in(&new), before);

    // A list that cannot be removed keeps its pieces.
    world.on_step(|_| {});
    let list = old.join(format!("auto/lists/{first}.json"));
    let held = OpenOptions::new().read(true).share_mode(1).open(&list);
    let pieces = pieces_there(&world, "a");
    world.backups.set_plan("a", plan, true).await.unwrap();
    drop(held);
    assert!(list.exists());
    let left = all_in(&old.join("auto/pieces"));
    let left: HashSet<PathBuf> = left.into_iter().map(|(name, _)| name).collect();
    assert_eq!(left, pieces);
}

/// One of the pieces is bad in both folders. That of the new one is not made another bad
/// one, and is in the way of nothing.
#[tokio::test]
async fn a_bad_piece_is_moved_over_none() {
    let world = World::new();
    let dir = world.add_off("a");
    fs::write(dir.join("world/region"), noise(73, 300_000)).unwrap();
    world.make("a", EVERY).await;
    let old = world.plan("a").dir.unwrap();
    let new = world.dir.path().join("other");
    for (name, _) in all_in(&old) {
        fs::create_dir_all(new.join(&name).parent().unwrap()).unwrap();
        fs::copy(old.join(&name), new.join(&name)).unwrap();
    }
    let all = all_in(&new);
    let is_piece = |name: &Path| name.starts_with("auto/pieces");
    let (bad, _) = all.iter().find(|(name, _)| is_piece(name)).unwrap();
    fs::write(old.join(bad), b"\0one").unwrap();
    fs::write(new.join(bad), b"\0another").unwrap();
    let before = all_in(&new);

    let plan = BackupPlan {
        dir: Some(new.clone()),
        ..world.plan("a")
    };
    let server = world.backups.clone();
    world.on_step(move |step| {
        if step == Step::Moved {
            let job = server.jobs().borrow()[0].id;
            server.cancel(job);
        }
    });
    let failed = world.backups.set_plan("a", plan.clone(), true).await;
    assert!(matches!(failed, Err(Error::Cancelled)), "{failed:?}");
    assert_eq!(all_in(&new), before);
    world.on_step(|_| {});
    world.backups.set_plan("a", plan, true).await.unwrap();
    assert_eq!(fs::read(new.join(bad)).unwrap(), b"\0another");
    assert_eq!(world.plan("a").dir.unwrap(), new);
}

/// A damaged list keeps all pieces, and on a drive that is full there is no other
/// backup for which it could go. What the user deletes makes the room for that.
#[tokio::test]
async fn deleting_by_hand_is_the_way_out_of_a_full_drive() {
    const SPARE: u64 = 256 << 20;
    let world = World::new();
    let dir = world.add_off("a");
    let mut ids = Vec::new();
    for seed in [61, 62, 63] {
        fs::write(dir.join("world/region"), noise(seed, 300_000)).unwrap();
        ids.push(world.make("a", EVERY).await.id);
    }
    let auto = world.plan("a").dir.unwrap().join("auto");
    let taken = {
        let pieces = auto.join("pieces");
        move || {
            let all = all_in(&pieces).into_iter();
            all.map(|(_, bytes)| bytes.len() as u64).sum::<u64>()
        }
    };
    // As much as there is now, and not enough for another one.
    let all = taken() + 200_000;
    let full = SPARE + all;
    let free = world.free.clone();
    let count = taken.clone();
    let left = move || *free.lock().unwrap() = Some(full.saturating_sub(count()));
    left();
    let list = auto.join(format!("lists/{}.json", ids[1]));
    fs::write(&list, "{").unwrap();
    fs::write(dir.join("world/region"), noise(64, 300_000)).unwrap();
    world.backups.look_again().await;
    let listing = world.listing("a").await;
    assert_eq!((listing.backups.len(), listing.unreadable), (2, 1));

    let before = taken();
    world.backups.delete("a", Tab::Auto, &ids[0]).await.unwrap();
    assert!(taken() + 290_000 < before);
    // What a list needs that can be read is there.
    assert!(world.held("a", &ids[2], "world/region").await == noise(63, 300_000));
    left();
    let last = world.make("a", EVERY).await.id;
    let listing = world.listing("a").await;
    assert_eq!(world.ids(&listing), [&last, &ids[2]]);
    assert!(listing.unreadable == 0 && !list.exists());
}

#[tokio::test]
async fn a_move_takes_along_what_is_named_in_other_letters() {
    let world = World::new();
    let dir = world.add_off("a");
    let first = world.make("a", EVERY).await;
    fs::write(dir.join("world/region"), noise(7, 700_000)).unwrap();
    let second = world.make("a", EVERY).await;
    world.backups.keep("a", &first.id, true).await.unwrap();
    let old = world.plan("a").dir.unwrap();
    let lists = old.join("auto/lists");
    let upper = |path: PathBuf| {
        let name = path.file_name().unwrap().to_str().unwrap().to_uppercase();
        fs::rename(&path, path.with_file_name(name)).unwrap();
    };
    upper(lists.join(format!("{}.json", first.id)));
    upper(lists.join(format!("{}.keep", first.id)));
    for shard in fs::read_dir(old.join("auto/pieces")).unwrap() {
        let shard = shard.unwrap().path();
        for piece in fs::read_dir(&shard).unwrap() {
            upper(piece.unwrap().path());
        }
        upper(shard);
    }
    let before = world.backups.overview("a").await.unwrap().auto;
    assert_eq!(before.backups.len(), 2);
    assert_eq!(before.unreadable, 0);

    let new = world.dir.path().join("other");
    let plan = BackupPlan {
        dir: Some(new.clone()),
        ..world.plan("a")
    };
    world.backups.set_plan("a", plan, true).await.unwrap();

    let now = world.backups.overview("a").await.unwrap().auto;
    assert_eq!(now.backups, before.backups);
    assert_eq!(now.unreadable, 0);
    assert!(now.backups.iter().any(|one| one.id == first.id && one.kept));
    // Each can be read to its end there.
    world.looked_at().await;
    let home = Home::open(&new, "a").unwrap();
    for id in [&first.id, &second.id] {
        let mut contents = home.auto_contents(id).unwrap();
        for entry in 0..contents.entries().len() {
            contents.copy(entry, &mut std::io::sink()).unwrap();
        }
    }
    // And nothing of them is left behind.
    assert!(!old.join("auto").exists());
}

/// A mark says that a backup is kept by being there: it holds nothing, and
/// whatever one holds is not read.
#[tokio::test]
async fn a_mark_that_holds_something_is_not_taken_along() {
    let world = World::new();
    world.add_off("a");
    let first = world.make("a", EVERY).await;
    world.backups.keep("a", &first.id, true).await.unwrap();
    let old = world.plan("a").dir.unwrap();
    let mark = old.join("auto/lists").join(format!("{}.keep", first.id));
    let new = world.dir.path().join("other");
    let plan = BackupPlan {
        dir: Some(new.clone()),
        ..world.plan("a")
    };

    fs::write(&mark, "not ours").unwrap();
    let (before, there) = (world.plan("a"), all_in(&old));
    let failed = world.backups.set_plan("a", plan.clone(), true).await;
    assert!(
        matches!(&failed, Err(Error::BackupDamaged(name)) if name.ends_with(".keep")),
        "{failed:?}"
    );
    assert_eq!(world.plan("a"), before);
    assert_eq!(all_in(&old), there);
    assert!(!new.exists());

    // An empty one is made anew there.
    fs::write(&mark, "").unwrap();
    world.backups.set_plan("a", plan, true).await.unwrap();
    let moved = new.join("auto/lists").join(format!("{}.keep", first.id));
    assert_eq!(fs::read(moved).unwrap(), b"");
    assert!(world.listing("a").await.backups[0].kept);
}

/// Another program can write to the old place while the backups move: what it
/// puts where a backup was is not that backup, and is not removed for it.
#[tokio::test]
async fn only_what_was_copied_is_removed_at_the_old_place() {
    let world = World::new();
    world.add_off("a");
    world.make("a", EVERY).await;
    let whole = world.backups.manual("a", "all").await.unwrap().info;
    let old = world.plan("a").dir.unwrap();
    let new = world.dir.path().join("other");
    let zip = old.join("manual").join(&whole.id);
    let shard = fs::read_dir(old.join("auto/pieces")).unwrap().next();
    let piece = fs::read_dir(shard.unwrap().unwrap().path()).unwrap().next();
    let piece = piece.unwrap().unwrap().path();
    let loose = Arc::new(Mutex::new(false));
    let (manual, replaced, found) = (
        old.join("manual"),
        [zip.clone(), piece.clone()],
        loose.clone(),
    );
    world.on_step(move |step| {
        if step != Step::Moved {
            return;
        }
        let aside = manual.with_extension("aside");
        if fs::rename(&manual, &aside).is_ok() {
            fs::rename(&aside, &manual).unwrap();
            *found.lock().unwrap() = true;
        }
        for file in &replaced {
            fs::remove_file(file).unwrap();
            fs::write(file, "mine").unwrap();
        }
    });
    let plan = BackupPlan {
        dir: Some(new.clone()),
        ..world.plan("a")
    };
    world.backups.set_plan("a", plan, true).await.unwrap();

    assert!(
        !*loose.lock().unwrap(),
        "the old folder of the whole backups was not held"
    );
    assert_eq!(fs::read(&zip).unwrap(), b"mine");
    assert_eq!(fs::read(&piece).unwrap(), b"mine");
    // The backups themselves are at the new place.
    let overview = world.backups.overview("a").await.unwrap();
    assert_eq!(overview.auto.backups.len(), 1);
    assert_eq!(overview.manual.backups.len(), 1);
}

/// The folders of the app are chosen in another place than those of the
/// backups: what was free when a folder was asked for may be the app's by the
/// time the backups are there.
#[tokio::test]
async fn a_folder_the_app_took_meanwhile_gets_no_backups() {
    let world = World::new();
    world.add_off("a");
    world.make("a", EVERY).await;
    let old = world.plan("a").dir.unwrap();
    let new = world.dir.path().join("other");
    let (paths, taken) = (world.paths.clone(), new.clone());
    world.on_step(move |step| {
        if step == Step::Moved {
            mcsm_core::places::change(&paths, mcsm_core::places::Kind::Cache, &taken).unwrap();
        }
    });
    let (before, there) = (world.plan("a"), all_in(&old));
    let plan = BackupPlan {
        dir: Some(new.clone()),
        ..world.plan("a")
    };
    let failed = world.backups.set_plan("a", plan, true).await;
    assert!(
        matches!(failed, Err(Error::BackupPlace(BadPlace::AppFolder))),
        "{failed:?}"
    );
    assert_eq!(world.plan("a"), before);
    assert_eq!(all_in(&old), there);
    assert_eq!(world.listing("a").await.backups.len(), 1);
    // Nothing of the backups is left where the app keeps its own.
    assert!(!new.join("backup.json").exists());
    assert!(!new.join("auto").exists());
}
