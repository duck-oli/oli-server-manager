//! A real Paper server that is told to stop in the middle of a backup of it, as
//! the app joins the two:
//!
//!     MCSM_ACCEPT_EULA=yes cargo test -p mcsm-manager --test live_stop -- --ignored --nocapture
//!
//! Whoever sets `MCSM_ACCEPT_EULA=yes` accepts the Minecraft EULA
//! (<https://aka.ms/MinecraftEULA>) for this server. It listens on 127.0.0.1 only
//! and is removed with all that was downloaded. With `MCSM_LIVE_DIR` set to a
//! folder it is made there, and stays if the test fails.

use std::future::Future;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use mcsm_core::CoreCtx;
use mcsm_core::backup::{BackupJob, Cause, Stage, Work};
use mcsm_core::catalog::Catalog;
use mcsm_core::config::{self, Value};
use mcsm_core::http::Http;
use mcsm_core::install::{InstallRequest, install};
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::{JobState, Jobs};
use mcsm_core::layout::LayoutStore;
use mcsm_core::model::{JavaChoice, Server, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::plans::PlanStore;
use mcsm_core::provider::provider;
use mcsm_core::run::{ConsoleLine, Level, RunState};
use mcsm_core::store::Store;
use mcsm_manager::{Backend, CoreBackend};
use tokio::runtime::Handle;
use tokio::sync::mpsc::unbounded_channel;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

/// How much memory of the PC, in MB, has to be free before a server is started.
const FREE_MEMORY: u64 = 3584;
const PATIENCE: Duration = Duration::from_secs(45);
/// Also for a backup that a build without optimisation makes.
const LONG: Duration = Duration::from_secs(10 * 60);
const POLL: Duration = Duration::from_millis(5);
const NOTE_FILE: &str = "backup-on-start.txt";
const MARK: &str = "0 200 0 minecraft:gold_block";

async fn room() {
    let start = Instant::now();
    loop {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `status` says how large it is.
        assert_ne!(unsafe { GlobalMemoryStatusEx(&mut status) }, 0);
        let free = status.ullAvailPhys.min(status.ullAvailPageFile) / (1024 * 1024);
        if free >= FREE_MEMORY {
            return;
        }
        assert!(start.elapsed() < LONG, "only {free} MB are free");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// The `java.exe` processes that run a program below `root`: only this test's.
fn javas_of(root: &Path) -> Vec<u32> {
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
        if name == "java.exe" && image(entry.th32ProcessID).is_some_and(|at| at.starts_with(root)) {
            found.push(entry.th32ProcessID);
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    // SAFETY: it is not used any more.
    unsafe { CloseHandle(snapshot) };
    found
}

fn image(pid: u32) -> Option<PathBuf> {
    let mut path = vec![0u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the path is as long as is said, and the handle is closed once.
    let named = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let named =
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut length);
        CloseHandle(process);
        named
    };
    let text = String::from_utf16_lossy(&path[..length as usize]);
    (named != 0).then(|| PathBuf::from(text))
}

/// Installs the newest Paper below `paths` and gives its id and port.
async fn made(paths: &Paths) -> (String, PathBuf, u16) {
    let http = Arc::new(Http::new(paths).unwrap());
    let ctx = CoreCtx {
        store: Arc::new(Store::open(paths).unwrap()),
        java: Arc::new(JavaStore::new(paths)),
        catalog: Catalog::open(paths, http.clone()),
        jobs: Arc::new(Jobs::new()),
        layout: Arc::new(LayoutStore::open(paths)),
        plans: Arc::new(PlanStore::open(paths)),
        paths: paths.clone(),
        cores: mcsm_core::cores::Cores::open(paths),
        http: http.clone(),
    };
    let paper = provider(ServerKind::Paper, None);
    let mut game = None;
    for version in paper.versions(http.as_ref()).await.unwrap() {
        if version.stable && paper.builds(http.as_ref(), &version.id).await.is_ok() {
            game = Some(version.id);
            break;
        }
    }
    let request = InstallRequest {
        name: "Paper".to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: game.unwrap(),
        build: None,
        memory_mb: 1024,
        java: JavaChoice::Auto,
        parent_dir: None,
        eula_accepted: true,
    };
    let (tx, mut rx) = unbounded_channel();
    let watching = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let server = install(&ctx, request, tx, CancellationToken::new()).await;
    let Server { dir, config } = server.unwrap();
    watching.await.unwrap();
    println!("installed Paper {} build {}", config.game, config.build);

    let port = (26_000..30_000)
        .find(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).is_ok())
        .unwrap();
    let files = config::discover(&dir, config.kind);
    let file = files.iter().find(|file| file.path == "server.properties");
    let changes = [
        (
            vec!["server-ip".to_string()],
            Value::Text("127.0.0.1".to_string()),
        ),
        (vec!["server-port".to_string()], Value::Int(port.into())),
    ];
    config::save(&dir, file.unwrap(), &changes).unwrap();
    // No backup by the clock: only those that are asked for here, and at a stop.
    let plans = ctx.plans.change(&config.id, |plans| {
        plans.set_auto_backup(None);
        assert!(plans.backup.on_stop);
        Ok(())
    });
    plans.unwrap();
    (config.id, dir, port)
}

struct Trial {
    app: Arc<CoreBackend>,
    paths: Paths,
    id: String,
    wrong: Mutex<Vec<String>>,
}

impl Trial {
    fn check(&self, is_so: bool, what: impl AsRef<str>) {
        let what = what.as_ref();
        if is_so {
            println!("as designed: {what}");
        } else {
            println!("NOT AS DESIGNED: {what}");
            self.wrong.lock().unwrap().push(what.to_string());
        }
    }

    fn note_file(&self) -> Option<String> {
        std::fs::read_to_string(self.paths.state.join(NOTE_FILE)).ok()
    }

    /// The note of the servers that may not be saving.
    fn marks(&self) -> String {
        let file = self.paths.state.join("saving-off.json");
        std::fs::read_to_string(file).unwrap_or_else(|_| "no file".to_string())
    }

    fn lines_since(&self, seq: u64) -> Vec<ConsoleLine> {
        let (lines, _) = self.app.console(&self.id);
        lines.into_iter().filter(|line| line.seq > seq).collect()
    }

    fn last_line(&self) -> u64 {
        let (lines, _) = self.app.console(&self.id);
        lines.last().map_or(0, |line| line.seq)
    }

    async fn start(&self) {
        room().await;
        self.app.start(&self.id, false).await.unwrap();
        let mut state = self.app.state(&self.id);
        let settled = state.wait_for(|now| !matches!(now.state, RunState::Starting { .. }));
        let settled = tokio::time::timeout(LONG, settled).await;
        let now = settled.expect("not ready in time").unwrap().state.clone();
        assert!(matches!(now, RunState::Running { .. }), "{now:?}");
    }

    /// Types a command and waits for a line of the server that holds one of these.
    async fn answer(&self, command: &str, any: &[&str]) -> String {
        let before = self.last_line();
        let run = self.app.state(&self.id).borrow().run;
        self.app.send(&self.id, run, command).await.unwrap();
        let start = Instant::now();
        loop {
            let found = self.lines_since(before).into_iter().find(|line| {
                line.level != Level::Input && any.iter().any(|part| line.text.contains(part))
            });
            if let Some(line) = found {
                return line.text;
            }
            assert!(start.elapsed() < PATIENCE, "no answer to {command:?}");
            tokio::time::sleep(POLL).await;
        }
    }

    /// How often a backup of each kind is listed, and why each automatic one was
    /// made.
    async fn listed(&self) -> (Vec<Cause>, usize) {
        let overview = self.app.backups(&self.id).await.unwrap();
        let causes = overview.auto.backups.iter().map(|one| one.cause.clone());
        (causes.collect(), overview.manual.backups.len())
    }

    async fn run(&self) {
        let trial = self;
        trial.start().await;
        let told = trial.answer("forceload add 0 0", &["force loaded"]).await;
        println!("{told}");
        let set = format!("setblock {MARK}");
        let told = trial.answer(&set, &["Changed the block"]).await;
        println!("{told}");

        // A whole backup, which takes long enough to be met in the middle.
        let before = trial.last_line();
        let start = Instant::now();
        let from = SystemTime::now();
        let ms = move || start.elapsed().as_millis();
        let whole = tokio::spawn(trial.app.back_up(&trial.id, "멈추는 중".to_string()));
        let jobs = trial.app.backup_jobs();
        let in_the_middle = |job: &BackupJob| {
            job.work == Work::Manual
                && job.stage == Stage::Copying
                && job.total.is_some_and(|total| job.done > total / 10)
        };
        let (done, total) = loop {
            if let Some(job) = jobs.borrow().iter().find(|job| in_the_middle(job)) {
                break (job.done, job.total.unwrap());
            }
            assert!(!whole.is_finished(), "the backup was over before the stop");
            assert!(start.elapsed() < LONG);
            tokio::time::sleep(Duration::from_millis(1)).await;
        };
        println!("+{} ms stop asked, {done} of {total} bytes copied", ms());
        let stop = tokio::spawn(trial.app.stop(&trial.id));

        // What the note and the jobs say while it goes on.
        let mut notes: Vec<Option<String>> = Vec::new();
        let mut seen = Vec::new();
        let mut last_state = None;
        while !(stop.is_finished() && whole.is_finished()) {
            let note = trial.note_file();
            if notes.last() != Some(&note) {
                println!("+{} ms the note: {note:?}", ms());
                notes.push(note);
            }
            let now: Vec<_> = jobs
                .borrow()
                .iter()
                .map(|job| {
                    let state = match &job.state {
                        JobState::Active => "active".to_string(),
                        JobState::Done => "done".to_string(),
                        other => format!("{other:?}"),
                    };
                    (job.id, job.work, job.stage, state)
                })
                .collect();
            if seen != now {
                println!("+{} ms jobs: {now:?}", ms());
                seen = now;
            }
            let state = trial.app.state(&trial.id).borrow().state.clone();
            let kind = std::mem::discriminant(&state);
            if last_state != Some(kind) {
                println!("+{} ms state: {state:?}", ms());
                last_state = Some(kind);
            }
            assert!(start.elapsed() < LONG, "it does not end");
            tokio::time::sleep(POLL).await;
        }
        let stopped = stop.await.unwrap();
        let whole = whole.await.unwrap();
        println!("+{} ms both are over", ms());
        println!("the console meanwhile:");
        let lines = trial.lines_since(before);
        for line in &lines {
            let after = line.time.duration_since(from).unwrap_or_default();
            let typed = if line.level == Level::Input { ">" } else { " " };
            println!("  +{:>6} ms {typed} {}", after.as_millis(), line.text);
        }

        trial.check(stopped.is_ok(), format!("the stop ends well: {stopped:?}"));
        trial.check(
            whole.as_ref().is_ok_and(|made| made.info.left_out == 0),
            format!(
                "the backup that was met is made of the stopped server: {:?}",
                whole.map(|made| (made.info.cause, made.info.whole_bytes, made.info.left_out))
            ),
        );
        let typed: Vec<&str> = lines
            .iter()
            .filter(|line| line.level == Level::Input)
            .map(|line| line.text.as_str())
            .collect();
        trial.check(
            typed.first() == Some(&"save-off") && typed.contains(&"save-on"),
            format!("saving is stopped and told to go on again: {typed:?}"),
        );
        let state = trial.app.state(&trial.id).borrow().state.clone();
        trial.check(state == RunState::Stopped, format!("it is off: {state:?}"));
        trial.check(
            notes.iter().any(|note| note.as_deref() == Some(&trial.id)),
            "the stop is noted while its backup is owed, as one that ended in order",
        );
        trial.check(
            trial.note_file().is_none(),
            format!("the note is gone: {:?}", trial.note_file()),
        );
        let (auto, manual) = trial.listed().await;
        trial.check(
            auto == [Cause::OnStop] && manual == 1,
            format!("listed: automatic {auto:?}, {manual} whole"),
        );
        trial.saving_is_noted_nowhere("the stop").await;

        // The next start.
        let before = trial.last_line();
        trial.start().await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        let lines = trial.lines_since(before);
        let typed: Vec<&str> = lines
            .iter()
            .filter(|line| line.level == Level::Input)
            .map(|line| line.text.as_str())
            .collect();
        trial.check(
            typed.is_empty(),
            format!("nothing is typed to the next run: {typed:?}"),
        );
        let told = trial
            .answer("save-on", &["already turned on", "enabled"])
            .await;
        trial.check(
            told.contains("already turned on"),
            format!("the next run saves: {told:?}"),
        );
        let test = format!("execute if block {MARK}");
        let told = trial.answer(&test, &["Test passed", "Test failed"]).await;
        trial.check(
            told.contains("Test passed"),
            format!("what was set before the stop is there: {told:?}"),
        );
        for line in trial.lines_since(before) {
            if matches!(line.level, Level::Warn | Level::Error) {
                println!("  warned at the next start: {}", line.text);
            }
        }
        let (auto, manual) = trial.listed().await;
        trial.check(
            auto == [Cause::OnStop] && manual == 1,
            format!("the next start makes no backup: {auto:?}, {manual} whole"),
        );
        trial.saving_is_noted_nowhere("the next start").await;
        trial.app.stop(&trial.id).await.unwrap();
    }

    async fn saving_is_noted_nowhere(&self, after_what: &str) {
        let maybe = self.app.maybe_not_saving().await;
        let marks = self.marks();
        self.check(
            maybe.is_empty() && (marks == "no file" || marks == "[]"),
            format!("no note of saving being off after {after_what}: {maybe:?}, {marks}"),
        );
    }
}

/// Runs the trial and ends its server, however it went.
async fn cleaned<F>(root: &Path, app: Arc<CoreBackend>, body: F) -> Vec<u32>
where
    F: Future<Output = ()> + Send + 'static,
{
    let ended = tokio::spawn(body).await;
    app.stop_all(Duration::from_secs(90)).await;
    let left = javas_of(root);
    if let Err(error) = ended {
        assert_eq!(left, [0; 0], "a server is left");
        std::panic::resume_unwind(error.into_panic());
    }
    left
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn paper_stops_in_the_middle_of_a_backup() {
    let yes = std::env::var("MCSM_ACCEPT_EULA").is_ok_and(|value| value == "yes");
    assert!(
        yes,
        "set MCSM_ACCEPT_EULA=yes: https://aka.ms/MinecraftEULA"
    );
    let own = tempfile::tempdir().unwrap();
    let chosen = std::env::var_os("MCSM_LIVE_DIR").map(PathBuf::from);
    let dir = chosen.unwrap_or_else(|| own.path().to_path_buf());
    let root = std::path::absolute(dir.join("stage2-stop")).unwrap();
    assert!(!root.exists(), "{} is left", root.display());
    // With nothing but ASCII the Java of the server needs no folder that all
    // accounts of this PC share.
    assert!(root.to_str().unwrap().is_ascii());
    let paths = Paths::with_roots(&root.join("home"), &root.join("data"));

    room().await;
    let (id, server_dir, port) = made(&paths).await;
    let app = Arc::new(CoreBackend::open(&paths, Handle::current()).unwrap());
    assert_eq!(app.servers().await.len(), 1);
    let trial = Arc::new(Trial {
        app: app.clone(),
        paths: paths.clone(),
        id: id.clone(),
        wrong: Mutex::default(),
    });
    let running = trial.clone();
    let left = cleaned(&root, app, async move { running.run().await }).await;
    assert_eq!(left, [0; 0], "a server is left");

    let log = std::fs::read_to_string(server_dir.join("logs/latest.log")).unwrap();
    let listens = format!("Starting Minecraft server on 127.0.0.1:{port}");
    assert!(log.contains(&listens), "where does it listen?");

    // The app is started anew: nothing is owed.
    let trial = Arc::into_inner(trial).expect("the trial is still held");
    let mut wrong = trial.wrong.into_inner().unwrap();
    let before = {
        let app = trial.app;
        let overview = app.backups(&id).await.unwrap();
        (overview.auto.backups.len(), overview.manual.backups.len())
    };
    let anew = CoreBackend::open(&paths, Handle::current()).unwrap();
    assert_eq!(anew.servers().await.len(), 1);
    tokio::time::sleep(Duration::from_secs(10)).await;
    let overview = anew.backups(&id).await.unwrap();
    let after = (overview.auto.backups.len(), overview.manual.backups.len());
    let note = paths.state.join(NOTE_FILE);
    let maybe = anew.maybe_not_saving().await;
    let is_quiet = after == before && !note.exists() && maybe.is_empty();
    let what = format!(
        "the app started anew makes nothing up: {before:?} then {after:?}, note {}, {maybe:?}",
        note.exists()
    );
    if is_quiet {
        println!("as designed: {what}");
    } else {
        println!("NOT AS DESIGNED: {what}");
        wrong.push(what);
    }
    drop(anew);
    assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
    assert!(wrong.is_empty(), "not as designed: {wrong:#?}");

    let start = Instant::now();
    while let Err(error) = std::fs::remove_dir_all(&root) {
        assert!(start.elapsed() < PATIENCE, "{error}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
