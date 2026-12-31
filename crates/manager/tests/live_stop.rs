//! A real Paper server and the app's own back end, at the moments where the two
//! can get in each other's way:
//!
//!     MCSM_ACCEPT_EULA=yes cargo test -p mcsm-manager --test live_stop -- --ignored --test-threads=1 --nocapture
//!
//! Whoever sets `MCSM_ACCEPT_EULA=yes` accepts the Minecraft EULA
//! (<https://aka.ms/MinecraftEULA>) for these servers. Each trial makes its own,
//! which listens on 127.0.0.1 only and is removed with it. With `MCSM_LIVE_DIR`
//! set to a folder they are made there: one stays if its trial fails, and the Java
//! that they share stays in `stage2-stop-java`.

use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use mcsm_core::CoreCtx;
use mcsm_core::backup::moment::{self, Moment};
use mcsm_core::backup::{Auto, BackupJob, Cause, Stage, Tab, What, Work};
use mcsm_core::catalog::Catalog;
use mcsm_core::config::{self, Value};
use mcsm_core::http::Http;
use mcsm_core::install::{InstallRequest, install};
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::{JobState, Jobs};
use mcsm_core::layout::LayoutStore;
use mcsm_core::model::{JavaChoice, LaunchSpec, Server, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::plans::{AUTO_BACKUP, PlanStore, RunResult, Step, When};
use mcsm_core::provider::provider;
use mcsm_core::run::{ConsoleLine, Level, RunState};
use mcsm_core::schedule::Told;
use mcsm_core::store::Store;
use mcsm_manager::{Backend, CoreBackend, ScheduleChange, Template};
use tokio::runtime::Handle;
use tokio::sync::mpsc::unbounded_channel;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};

/// The program ending during a change of the core.
#[path = "live_stop/stage25.rs"]
mod stage25;

/// How much memory of the PC, in MB, has to be free before a server is started.
const FREE_MEMORY: u64 = 3584;
const PATIENCE: Duration = Duration::from_secs(45);
/// Also for a backup that a build without optimisation makes.
const LONG: Duration = Duration::from_secs(10 * 60);
const POLL: Duration = Duration::from_millis(5);
const NOTE_FILE: &str = "backup-on-start.txt";
const BLOCK: &str = "0 200 0 minecraft:";
const MARK: &str = "0 200 0 minecraft:gold_block";
/// What the child is to do: `what|folder|name|id|backup`.
const CHILD: &str = "MCSM_STOP_CHILD";
/// How the child ends, unlike a test that passes or fails.
const ENDED: u32 = 77;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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
    let store = Arc::new(Store::open(paths).unwrap());
    let ctx = CoreCtx {
        contents: mcsm_core::content::Contents::new(
            paths,
            store.clone(),
            http.clone(),
            mcsm_core::content::modrinth::Modrinth::at(http.clone(), "http://127.0.0.1:1".into()),
        ),
        store,
        java: Arc::new(JavaStore::new(paths)),
        catalog: Catalog::open(paths, http.clone()),
        jobs: Arc::new(Jobs::new()),
        layout: Arc::new(LayoutStore::open(paths)),
        plans: Arc::new(PlanStore::open(paths)),
        paths: paths.clone(),
        cores: mcsm_core::cores::Cores::open(paths),
        reach: mcsm_core::reach::Reach::open(paths),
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

/// Where one trial keeps its server. The Java is shared by all of them.
fn places(dir: &Path, name: &str) -> (PathBuf, Paths) {
    let root = std::path::absolute(dir.join(format!("stage2-stop-{name}"))).unwrap();
    let mut paths = Paths::with_roots(&root.join("home"), &root.join("data"));
    paths.java = std::path::absolute(dir.join("stage2-stop-java")).unwrap();
    // With nothing but ASCII the Java of a server needs no folder that all
    // accounts of this PC share.
    assert!(root.to_str().unwrap().is_ascii());
    assert!(paths.java.to_str().unwrap().is_ascii());
    (root, paths)
}

fn files_below(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            files_below(&entry.path(), found);
        } else {
            found.push(entry.path());
        }
    }
}

struct Trial {
    dir: PathBuf,
    name: &'static str,
    root: PathBuf,
    paths: Paths,
    id: String,
    server: PathBuf,
    port: u16,
    app: Mutex<Option<Arc<CoreBackend>>>,
    wrong: Mutex<Vec<String>>,
}

impl Trial {
    fn app(&self) -> Arc<CoreBackend> {
        self.app.lock().unwrap().clone().expect("the app is closed")
    }

    async fn open(&self) {
        let app = Arc::new(CoreBackend::open(&self.paths, Handle::current()).unwrap());
        assert_eq!(app.servers().await.len(), 1);
        *self.app.lock().unwrap() = Some(app);
    }

    /// The app ends. No server of it is on.
    async fn close(&self) {
        let app = self.app.lock().unwrap().take().expect("the app is closed");
        assert_eq!(Arc::strong_count(&app), 1, "the app is still held");
        drop(app);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    /// Waits until nothing is done with backups and no schedule goes on.
    async fn idle(&self) {
        let app = self.app();
        let work = app.backup_work();
        let running = app.running_schedules();
        let start = Instant::now();
        let mut since = Instant::now();
        while since.elapsed() < Duration::from_secs(1) {
            if *work.borrow() != 0 || !running.borrow().is_empty() {
                since = Instant::now();
            }
            assert!(start.elapsed() < LONG, "the work does not end");
            tokio::time::sleep(POLL).await;
        }
    }

    async fn stop(&self) {
        let stopped = self.app().stop(&self.id).await;
        stopped.unwrap();
        self.idle().await;
    }

    fn state_now(&self) -> RunState {
        self.app().state(&self.id).borrow().state.clone()
    }

    fn typed_since(&self, seq: u64) -> Vec<String> {
        let lines = self.lines_since(seq).into_iter();
        let typed = lines.filter(|line| line.level == Level::Input);
        typed.map(|line| line.text).collect()
    }

    /// Why each automatic backup on the disk was made, and whether it is marked
    /// as not in order; the oldest first.
    fn lists(&self) -> Vec<(String, bool)> {
        let mut files = Vec::new();
        files_below(&self.root, &mut files);
        files.retain(|file| {
            file.parent().is_some_and(|at| at.ends_with("lists"))
                && file.extension().is_some_and(|end| end == "json")
        });
        files.sort();
        files
            .iter()
            .map(|file| {
                let text = std::fs::read_to_string(file).unwrap();
                let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                let list = &value["list"];
                let unclean = list["unclean"].as_bool().unwrap_or(false);
                (list["cause"].to_string(), unclean)
            })
            .collect()
    }

    fn mark_is(&self, block: &str) -> String {
        format!("execute if block {BLOCK}{block}")
    }

    async fn mark_passes(&self, block: &str, when: &str) {
        let test = self.mark_is(block);
        let start = Instant::now();
        let told = loop {
            let told = self
                .answer(&test, &["Test passed", "Test failed", "not loaded"])
                .await;
            // Right after "Done" the chunk may not be there yet.
            if !told.contains("not loaded") || start.elapsed() > PATIENCE {
                break told;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        self.check(
            told.contains("Test passed"),
            format!("{when}, the mark is {block}: {told:?}"),
        );
    }

    /// Puts a mark into the world of the running server.
    async fn set_mark(&self, block: &str) {
        let told = self.answer("forceload add 0 0", &["force", "Force"]).await;
        println!("{told}");
        let set = format!("setblock {BLOCK}{block}");
        let told = self.answer(&set, &["Changed the block"]).await;
        println!("{told}");
    }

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
        let (lines, _) = self.app().console(&self.id);
        lines.into_iter().filter(|line| line.seq > seq).collect()
    }

    fn last_line(&self) -> u64 {
        let (lines, _) = self.app().console(&self.id);
        lines.last().map_or(0, |line| line.seq)
    }

    async fn start(&self) {
        room().await;
        self.app().start(&self.id, false).await.unwrap();
        let mut state = self.app().state(&self.id);
        let settled = state.wait_for(|now| !matches!(now.state, RunState::Starting { .. }));
        let settled = tokio::time::timeout(LONG, settled).await;
        let now = settled.expect("not ready in time").unwrap().state.clone();
        assert!(matches!(now, RunState::Running { .. }), "{now:?}");
    }

    /// Types a command and waits for a line of the server that holds one of these.
    async fn answer(&self, command: &str, any: &[&str]) -> String {
        let before = self.last_line();
        let run = self.app().state(&self.id).borrow().run;
        self.app().send(&self.id, run, command).await.unwrap();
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
        let overview = self.app().backups(&self.id).await.unwrap();
        let causes = overview.auto.backups.iter().map(|one| one.cause.clone());
        (causes.collect(), overview.manual.backups.len())
    }

    async fn run(&self) {
        let trial = self;
        let app = self.app();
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
        let whole = tokio::spawn(app.back_up(&trial.id, "멈추는 중".to_string()));
        let jobs = app.backup_jobs();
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
        let stop = tokio::spawn(app.stop(&trial.id));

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
            let state = app.state(&trial.id).borrow().state.clone();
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
        let state = app.state(&trial.id).borrow().state.clone();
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
        app.stop(&trial.id).await.unwrap();
    }

    async fn saving_is_noted_nowhere(&self, after_what: &str) {
        let maybe = self.app().maybe_not_saving().await;
        let marks = self.marks();
        self.check(
            maybe.is_empty() && (marks == "no file" || marks == "[]"),
            format!("no note of saving being off after {after_what}: {maybe:?}, {marks}"),
        );
    }

    /// Writes `megabytes` that do not compress into the world, so that a backup
    /// of the worlds takes long enough to be met in the middle.
    fn pad(&self, megabytes: usize) {
        let file = self.server.join("world").join("mcsm-padding.bin");
        let mut file = std::io::BufWriter::new(std::fs::File::create(file).unwrap());
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..megabytes * 1024 * 1024 / 8 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            file.write_all(&seed.to_le_bytes()).unwrap();
        }
        file.flush().unwrap();
    }

    fn last_result(&self, plans: &mcsm_core::plans::Plans, schedule: &str) -> Option<RunResult> {
        let one = plans.schedules.iter().find(|one| one.id == schedule);
        one.and_then(|one| one.last.clone()).map(|last| last.result)
    }

    async fn during_automatic(&self) {
        let app = self.app();
        self.start().await;
        self.set_mark("gold_block").await;
        self.pad(96);
        let every = ScheduleChange::SetInterval(Some(When::Every { minutes: 180 }));
        app.change_schedules(&self.id, every).await.unwrap();

        let before = self.last_line();
        let start = Instant::now();
        let from = SystemTime::now();
        let ms = move || start.elapsed().as_millis();
        app.run_schedule(&self.id, AUTO_BACKUP).await.unwrap();
        let jobs = app.backup_jobs();
        let (done, total) = loop {
            let job = jobs
                .borrow()
                .iter()
                .find(|job| job.work == Work::Auto)
                .cloned();
            if let Some(job) = job {
                let BackupJob {
                    stage,
                    done,
                    total,
                    state,
                    ..
                } = job;
                assert!(
                    matches!(state, JobState::Active),
                    "the backup was over before the stop: {state:?}"
                );
                if stage == Stage::Copying && total.is_some_and(|total| done > total / 10) {
                    break (done, total.unwrap());
                }
            }
            assert!(start.elapsed() < LONG, "no automatic backup begins");
            tokio::time::sleep(Duration::from_millis(1)).await;
        };
        println!("+{} ms stop asked, {done} of {total} bytes copied", ms());
        let stop = tokio::spawn(app.stop(&self.id));

        let work = app.backup_work();
        let running = app.running_schedules();
        let mut notes: Vec<Option<String>> = Vec::new();
        let mut seen = Vec::new();
        let mut last_state = None;
        while !(stop.is_finished() && *work.borrow() == 0 && running.borrow().is_empty()) {
            let note = self.note_file();
            if notes.last() != Some(&note) {
                println!("+{} ms the note: {note:?}", ms());
                notes.push(note);
            }
            let now: Vec<_> = jobs
                .borrow()
                .iter()
                .map(|job| (job.id, job.work, job.stage, format!("{:?}", job.state)))
                .collect();
            if seen != now {
                println!("+{} ms jobs: {now:?}", ms());
                seen = now;
            }
            let state = self.state_now();
            let kind = std::mem::discriminant(&state);
            if last_state != Some(kind) {
                println!("+{} ms state: {state:?}", ms());
                last_state = Some(kind);
            }
            assert!(start.elapsed() < LONG, "it does not end");
            tokio::time::sleep(POLL).await;
        }
        let stopped = stop.await.unwrap();
        self.idle().await;
        println!("+{} ms all is over", ms());
        println!("the console meanwhile:");
        for line in self.lines_since(before) {
            let after = line.time.duration_since(from).unwrap_or_default();
            let typed = if line.level == Level::Input { ">" } else { " " };
            println!("  +{:>6} ms {typed} {}", after.as_millis(), line.text);
        }

        self.check(stopped.is_ok(), format!("the stop ends well: {stopped:?}"));
        let typed = self.typed_since(before);
        self.check(
            typed.first().map(String::as_str) == Some("save-off")
                && typed.iter().any(|line| line == "save-on"),
            format!("saving is stopped and told to go on again: {typed:?}"),
        );
        let state = self.state_now();
        self.check(state == RunState::Stopped, format!("it is off: {state:?}"));
        self.check(
            notes.iter().any(|note| note.as_deref() == Some(&self.id)),
            "the stop is noted while its backup is owed, as one that ended in order",
        );
        self.check(
            self.note_file().is_none(),
            format!("the note is gone: {:?}", self.note_file()),
        );
        let plans = app.plans(&self.id).await.unwrap();
        let result = self.last_result(&plans, AUTO_BACKUP);
        self.check(
            result == Some(RunResult::Done),
            format!("the automatic backup is noted as done: {result:?}"),
        );
        let (auto, manual) = self.listed().await;
        self.check(
            auto == [Cause::OnStop, Cause::Every { minutes: 180 }] && manual == 0,
            format!("listed, the newest first: {auto:?}, {manual} whole"),
        );
        let lists = self.lists();
        self.check(
            lists.iter().all(|(_, unclean)| !unclean),
            format!("none is marked as not in order: {lists:?}"),
        );
        self.saving_is_noted_nowhere("the stop").await;

        let before = self.last_line();
        self.start().await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        let typed = self.typed_since(before);
        self.check(
            typed.is_empty(),
            format!("nothing is typed to the next run: {typed:?}"),
        );
        let told = self
            .answer("save-on", &["already turned on", "enabled"])
            .await;
        self.check(
            told.contains("already turned on"),
            format!("the next run saves: {told:?}"),
        );
        self.mark_passes("gold_block", "after the next start").await;
        let never = ScheduleChange::SetInterval(None);
        app.change_schedules(&self.id, never).await.unwrap();
        self.stop().await;
    }

    /// The user's stop while a restart of `schedule` goes on, asked as soon as the
    /// state is one that `meets` says yes to.
    async fn stop_during_restart(
        &self,
        schedule: &str,
        during: &str,
        meets: impl Fn(&RunState) -> bool,
    ) {
        let app = self.app();
        self.start().await;
        let run = app.state(&self.id).borrow().run;
        let backups = self.listed().await.0.len();
        let mut told = app.schedules_told();
        let before = self.last_line();
        app.run_schedule(&self.id, schedule).await.unwrap();
        let mut state = app.state(&self.id);
        let reached = state.wait_for(|now| {
            meets(&now.state) && (during == "the stop of the restart" || now.run > run)
        });
        let reached = tokio::time::timeout(LONG, reached).await;
        let reached = reached.expect("not met").unwrap().state.clone();
        println!("stop asked during {during}: {reached:?}");
        let stopped = app.stop(&self.id).await;
        self.check(
            stopped.is_ok(),
            format!("{during}: the stop ends well: {stopped:?}"),
        );
        self.idle().await;
        let start = Instant::now();
        let mut other = None;
        while start.elapsed() < Duration::from_secs(20) {
            let now = self.state_now();
            if now != RunState::Stopped {
                other = Some(now);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.check(
            other.is_none(),
            format!("{during}: it stays off for 20 s: {other:?}"),
        );
        for line in self.lines_since(before) {
            let typed = if line.level == Level::Input { ">" } else { " " };
            println!("  {typed} {}", line.text);
        }
        let (auto, _) = self.listed().await;
        self.check(
            auto.len() == backups + 1 && auto.first() == Some(&Cause::OnStop),
            format!("{during}: one backup of the stop is made: {backups} before, now {auto:?}"),
        );
        self.check(
            self.note_file().is_none(),
            format!("{during}: the note is gone: {:?}", self.note_file()),
        );
        let plans = app.plans(&self.id).await.unwrap();
        let result = self.last_result(&plans, schedule);
        self.check(
            result == Some(RunResult::Stopped),
            format!("{during}: the run of the schedule is noted as stopped: {result:?}"),
        );
        let mut said = Vec::new();
        while let Ok(one) = told.try_recv() {
            said.push(one);
        }
        self.check(
            !said
                .iter()
                .any(|one| matches!(one, Told::Failed { .. } | Told::NotRevived { .. })),
            format!("{during}: nothing is said to have failed: {said:?}"),
        );
    }

    async fn scheduled_restart(&self) {
        let app = self.app();
        let add = ScheduleChange::Add(Template::DailyRestart);
        let plans = app.change_schedules(&self.id, add).await.unwrap();
        let mut schedule = plans.schedules.last().unwrap().clone();
        for step in &mut schedule.steps {
            if let Step::Wait { seconds } = step {
                *seconds = 5;
            }
        }
        let id = schedule.id.clone();
        app.change_schedules(&self.id, ScheduleChange::Save(schedule))
            .await
            .unwrap();
        self.stop_during_restart(&id, "the stop of the restart", |state| {
            matches!(state, RunState::Stopping { .. })
        })
        .await;
        self.stop_during_restart(&id, "the start of the restart", |state| {
            matches!(state, RunState::Starting { .. })
        })
        .await;
        self.saving_is_noted_nowhere("both stops").await;
    }

    async fn broken_off_restore(&self) {
        let app = self.app();
        // The world of the backup: iron. The world from before the restore: gold.
        self.start().await;
        self.set_mark("iron_block").await;
        self.stop().await;
        let made = app.back_up_auto(&self.id, Cause::Manual).await.unwrap();
        let Auto::Made(made) = made else {
            panic!("no backup is made: {made:?}");
        };
        self.start().await;
        self.set_mark("gold_block").await;
        self.stop().await;
        drop(app);
        self.close().await;

        let status = self.child("restore", &made.id);
        self.check(
            status == Some(ENDED as i32),
            format!("the app ends in the middle of the restore: {status:?}"),
        );
        let scratch = self.server.join(".mcsm-restore");
        let record = self
            .paths
            .state
            .join("restoring")
            .join(format!("{}.json", self.id));
        assert!(scratch.exists(), "nothing is left of the restore");
        assert!(record.exists(), "no record of the restore");

        println!("the server is started from its folder, without the app");
        let hand = Hand::start(self).await;
        hand.mark_passes(self, "iron_block", "the backup is in place")
            .await;
        hand.set(self, "diamond_block").await;
        hand.answer("save-all flush", &["Saved the game"]).await;
        hand.stop(self).await;

        self.open().await;
        let recovered = self.app().recovered().await;
        println!("recovered: {recovered:?}");
        let beside = matches!(
            recovered.as_slice(),
            [(id, Ok(names))] if *id == self.id && names.iter().any(|name| name == "world.edited")
        );
        self.check(
            beside,
            format!("the app says that it kept world.edited: {recovered:?}"),
        );
        self.check(!scratch.exists(), "nothing is left of .mcsm-restore");
        self.check(!record.exists(), "the record of the restore is gone");
        self.start().await;
        self.mark_passes("gold_block", "after the app is opened anew")
            .await;
        self.stop().await;
        self.close().await;

        let played = self.server.join("world.edited");
        self.check(played.is_dir(), "world.edited is there");
        if played.is_dir() {
            self.level_name("world.edited");
            let hand = Hand::start(self).await;
            hand.mark_passes(self, "diamond_block", "world.edited, what was played")
                .await;
            hand.stop(self).await;
            self.level_name("world");
        }
        self.open().await;
    }

    fn level_name(&self, name: &str) {
        let files = config::discover(&self.server, ServerKind::Paper);
        let file = files.iter().find(|file| file.path == "server.properties");
        let change = (
            vec!["level-name".to_string()],
            Value::Text(name.to_string()),
        );
        config::save(&self.server, file.unwrap(), &[change]).unwrap();
    }

    /// Runs this very test program again as an app that ends itself, and gives
    /// what it ended with.
    fn child(&self, what: &str, backup: &str) -> Option<i32> {
        let task = format!(
            "{what}|{}|{}|{}|{backup}",
            self.dir.display(),
            self.name,
            self.id
        );
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "the_app_that_ends", "--ignored", "--nocapture"])
            .env(CHILD, task)
            .status()
            .unwrap();
        status.code()
    }

    /// An app starts the server and is gone while it runs. Gives its process.
    async fn left_running(&self) -> u32 {
        self.start().await;
        self.set_mark("gold_block").await;
        self.stop().await;
        self.close().await;
        let before = self.lists();

        let status = self.child("start", "");
        assert_eq!(status, Some(ENDED as i32), "the app did not get there");
        let javas = javas_of(&self.paths.java);
        assert_eq!(javas.len(), 1, "the server does not run on: {javas:?}");
        assert_eq!(self.lists(), before, "a backup while it runs");
        javas[0]
    }

    async fn ended_while_closed(&self) {
        let pid = self.left_running().await;
        let before = self.lists();
        end_by_force(pid);
        println!("the server is ended by force while the app is closed");

        self.open().await;
        tokio::time::sleep(Duration::from_secs(20)).await;
        self.idle().await;
        let after = self.lists();
        println!("on the disk: {after:?}");
        let new: Vec<_> = after.iter().skip(before.len()).collect();
        self.check(
            after.len() == before.len() + 1 && new == [&("\"on_stop\"".to_string(), true)],
            format!("one backup at the next start, marked as not in order: {new:?}"),
        );
        self.check(
            self.note_file().is_none(),
            format!("the note is gone: {:?}", self.note_file()),
        );
        let state = self.state_now();
        self.check(state == RunState::Stopped, format!("it is off: {state:?}"));
        self.close().await;

        self.open().await;
        tokio::time::sleep(Duration::from_secs(20)).await;
        self.idle().await;
        let again = self.lists();
        let jobs = self.app().backup_jobs().borrow().len();
        self.check(
            again == after && jobs == 0,
            format!("no second one at the start after that: {again:?}, {jobs} jobs"),
        );
        self.saving_is_noted_nowhere("all of it").await;
        self.start().await;
        self.mark_passes("gold_block", "after all of it").await;
        self.stop().await;
    }

    /// Not asked for by the design: the app is opened again while the server that
    /// was left still runs, and it ends then.
    async fn ended_while_followed(&self) {
        let pid = self.left_running().await;
        let before = self.lists();
        self.open().await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        let state = self.state_now();
        self.check(
            matches!(state, RunState::Left { .. }),
            format!("the app knows that it was left running: {state:?}"),
        );
        end_by_force(pid);
        tokio::time::sleep(Duration::from_secs(20)).await;
        self.idle().await;
        let state = self.state_now();
        self.check(state == RunState::Stopped, format!("it is off: {state:?}"));
        let at_once = self.lists();
        println!(
            "OBSERVED, while the app stays open: {} new backup(s): {:?}",
            at_once.len() - before.len(),
            &at_once[before.len()..]
        );
        self.close().await;
        self.open().await;
        tokio::time::sleep(Duration::from_secs(20)).await;
        self.idle().await;
        let later = self.lists();
        println!(
            "OBSERVED, at the start after that: {} new backup(s): {:?}",
            later.len() - at_once.len(),
            &later[at_once.len()..]
        );
        self.check(
            later.len() == before.len() + 1,
            format!("one backup of that end is made, in the end: {later:?}"),
        );
    }
}

/// Ends a server of these trials by force, and returns once its process is over:
/// it is off the list of processes before that.
fn end_by_force(pid: u32) {
    // SAFETY: the handle is checked, and closed once.
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(!process.is_null(), "the server is gone already");
    let ended = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .unwrap();
    assert!(ended.success());
    // SAFETY: as above.
    let waited = unsafe { WaitForSingleObject(process, 45_000) };
    // SAFETY: as above.
    unsafe { CloseHandle(process) };
    assert_eq!(waited, WAIT_OBJECT_0, "it does not end");
}

/// A server started by hand from its folder, as without the app.
struct Hand {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Hand {
    async fn start(trial: &Trial) -> Hand {
        room().await;
        let mut files = Vec::new();
        files_below(&trial.paths.java, &mut files);
        let java = files.iter().find(|file| file.ends_with("bin/java.exe"));
        let store = Store::open(&trial.paths).unwrap();
        let jar = store
            .with_server(&trial.id, |server| match &server.config.launch {
                LaunchSpec::Jar { file } => Ok(file.clone()),
                other => panic!("{other:?}"),
            })
            .unwrap();
        let mut child = Command::new(java.expect("no Java"))
            .args(["-Xms256M", "-Xmx1024M", "-jar", &jar, "nogui"])
            .current_dir(&trial.server)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let said = lines.clone();
        std::thread::spawn(move || {
            let mut line = Vec::new();
            while out.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
                let text = String::from_utf8_lossy(&line).trim_end().to_string();
                said.lock().unwrap().push(text);
                line.clear();
            }
        });
        let mut hand = Hand { child, lines };
        let start = Instant::now();
        while !hand.said_since(0, &["Done ("]).is_some() {
            assert!(hand.child.try_wait().unwrap().is_none(), "it ended");
            assert!(start.elapsed() < LONG, "not ready in time");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let listens = format!("on 127.0.0.1:{}", trial.port);
        assert!(
            hand.said_since(0, &[&listens]).is_some(),
            "where does it listen?"
        );
        hand
    }

    fn said_since(&self, from: usize, any: &[&str]) -> Option<String> {
        let lines = self.lines.lock().unwrap();
        let found = lines
            .iter()
            .skip(from)
            .find(|line| any.iter().any(|part| line.contains(part)));
        found.cloned()
    }

    async fn answer(&self, command: &str, any: &[&str]) -> String {
        let from = self.lines.lock().unwrap().len();
        let mut stdin = self.child.stdin.as_ref().unwrap();
        writeln!(stdin, "{command}").unwrap();
        let start = Instant::now();
        loop {
            if let Some(line) = self.said_since(from, any) {
                println!("  by hand, {command}: {line}");
                return line;
            }
            assert!(start.elapsed() < PATIENCE, "no answer to {command:?}");
            tokio::time::sleep(POLL).await;
        }
    }

    async fn mark_passes(&self, trial: &Trial, block: &str, when: &str) {
        let test = trial.mark_is(block);
        let start = Instant::now();
        let told = loop {
            let told = self
                .answer(&test, &["Test passed", "Test failed", "not loaded"])
                .await;
            if !told.contains("not loaded") || start.elapsed() > PATIENCE {
                break told;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        trial.check(
            told.contains("Test passed"),
            format!("{when}, the mark is {block}: {told:?}"),
        );
    }

    async fn set(&self, trial: &Trial, block: &str) {
        let set = format!("setblock {BLOCK}{block}");
        let start = Instant::now();
        let told = loop {
            let told = self
                .answer(&set, &["Changed the block", "not loaded"])
                .await;
            if !told.contains("not loaded") || start.elapsed() > PATIENCE {
                break told;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        trial.check(
            told.contains("Changed the block"),
            format!("the mark {block} is set by hand: {told:?}"),
        );
    }

    /// Ends it in the ordinary way.
    async fn stop(mut self, trial: &Trial) {
        let mut stdin = self.child.stdin.as_ref().unwrap();
        writeln!(stdin, "stop").unwrap();
        let start = Instant::now();
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                start.elapsed() < Duration::from_secs(90),
                "it does not stop"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        trial.check(true, "the server started by hand stops");
    }
}

impl Drop for Hand {
    fn drop(&mut self) {
        // Only if the trial broke off: this process is one that it started.
        if self.child.try_wait().is_ok_and(|status| status.is_none()) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn eula() {
    let yes = std::env::var("MCSM_ACCEPT_EULA").is_ok_and(|value| value == "yes");
    assert!(
        yes,
        "set MCSM_ACCEPT_EULA=yes: https://aka.ms/MinecraftEULA"
    );
}

/// Makes a server for one trial, opens the app on it, runs the trial, and ends
/// and removes all of it.
async fn trial<F, Fut>(name: &'static str, body: F)
where
    F: FnOnce(Arc<Trial>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    eula();
    let own = tempfile::tempdir().unwrap();
    let chosen = std::env::var_os("MCSM_LIVE_DIR").map(PathBuf::from);
    let dir = chosen.unwrap_or_else(|| own.path().to_path_buf());
    let (root, paths) = places(&dir, name);
    assert!(!root.exists(), "{} is left", root.display());

    room().await;
    let (id, server, port) = made(&paths).await;
    let trial = Arc::new(Trial {
        dir,
        name,
        root: root.clone(),
        paths: paths.clone(),
        id,
        server: server.clone(),
        port,
        app: Mutex::default(),
        wrong: Mutex::default(),
    });
    trial.open().await;

    let ended = tokio::spawn(body(trial.clone())).await;
    let app = trial.app.lock().unwrap().take();
    if let Some(app) = app {
        app.stop_all(Duration::from_secs(90)).await;
    }
    let left = javas_of(&paths.java);
    for pid in &left {
        // Only programs of the Java of these trials: they started them.
        println!("a server is left, and is ended by force: {pid}");
        let _ = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    if let Err(error) = ended {
        std::panic::resume_unwind(error.into_panic());
    }
    assert_eq!(left, [0; 0], "a server is left");

    let log = std::fs::read_to_string(server.join("logs/latest.log")).unwrap();
    let listens = format!("Starting Minecraft server on 127.0.0.1:{port}");
    assert!(log.contains(&listens), "where does it listen?");
    assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
    let wrong = trial.wrong.lock().unwrap().clone();
    assert!(wrong.is_empty(), "not as designed: {wrong:#?}");

    let start = Instant::now();
    while let Err(error) = std::fs::remove_dir_all(&root) {
        assert!(start.elapsed() < PATIENCE, "{error}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn paper_stops_in_the_middle_of_a_backup() {
    trial("whole", |trial| async move {
        trial.run().await;
        // The app is started anew: nothing is owed.
        let before = trial.listed().await;
        trial.close().await;
        trial.open().await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        let after = trial.listed().await;
        let maybe = trial.app().maybe_not_saving().await;
        let note = trial.note_file();
        trial.check(
            after == before && note.is_none() && maybe.is_empty(),
            format!("the app started anew makes nothing up: {before:?} then {after:?}, {note:?}, {maybe:?}"),
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn paper_stops_in_the_middle_of_an_automatic_backup() {
    trial(
        "auto",
        |trial| async move { trial.during_automatic().await },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn paper_is_stopped_during_a_scheduled_restart() {
    trial(
        "restart",
        |trial| async move { trial.scheduled_restart().await },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn paper_restore_broken_off_by_the_end_of_the_program() {
    trial("restore", |trial| async move {
        trial.broken_off_restore().await
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn paper_ended_while_the_app_is_closed() {
    trial(
        "unseen",
        |trial| async move { trial.ended_while_closed().await },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads and runs a real server"]
async fn paper_left_running_ends_while_the_app_is_open() {
    trial(
        "left",
        |trial| async move { trial.ended_while_followed().await },
    )
    .await;
}

/// Ends this process where it stands, leaving no report of a crash with Windows.
fn end() -> ! {
    // SAFETY: the handle is that of this process and needs no closing.
    unsafe { TerminateProcess(GetCurrentProcess(), ENDED) };
    unreachable!("the process has ended")
}

/// The app of a child process, which ends without seeing to anything.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "is started by other tests, to be ended"]
async fn the_app_that_ends() {
    let Ok(task) = std::env::var(CHILD) else {
        return;
    };
    eula();
    let parts: Vec<&str> = task.split('|').collect();
    let [what, dir, name, id, backup] = parts[..] else {
        panic!("{task}");
    };
    let (_, paths) = places(Path::new(dir), name);
    let app = CoreBackend::open(&paths, Handle::current()).unwrap();
    assert_eq!(app.servers().await.len(), 1);
    assert!(app.recovered().await.is_empty());
    if what == "restore" {
        moment::watch(|reached| {
            if reached == Moment::Unmarked {
                println!("the app ends itself: {reached:?}");
                end();
            }
        });
        let restored = app.restore_backup(id, Tab::Auto, backup.into(), What::World, false.into());
        panic!("the restore came to its end: {:?}", restored.await);
    }
    room().await;
    app.start(id, false).await.unwrap();
    let mut state = app.state(id);
    let settled = state.wait_for(|now| !matches!(now.state, RunState::Starting { .. }));
    let settled = tokio::time::timeout(LONG, settled).await;
    let now = settled.expect("not ready in time").unwrap().state.clone();
    assert!(matches!(now, RunState::Running { .. }), "{now:?}");
    println!("the app ends itself while the server runs");
    end();
}
