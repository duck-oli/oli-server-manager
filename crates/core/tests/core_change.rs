//! Changing the core of a server and changing it back. In place of Java runs
//! `examples/fake_server.rs`, and the cores are a few small files that were
//! never a server: no real server is downloaded or started.

mod fake;
// Not all of it is for these tests.
#[allow(dead_code)]
mod restore;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use flate2::Compression;
use flate2::write::GzEncoder;
use mcsm_core::backup::moment::{self, Moment};
use mcsm_core::backup::service::{Options, Step};
use mcsm_core::backup::{
    Auto, BackupInfo, Backups, Cause, EntryKind, MayStop, Stage, Tab, TakenBack, What, Work,
};
use mcsm_core::content::ChangeId;
use mcsm_core::copy::{CopyPick, CopyRequest};
use mcsm_core::core_change::{CanChange, Concern, CoreWish, Why};
use mcsm_core::cores::{CoreFile, CoreKey, CoreList};
use mcsm_core::http::{Artifact, Fetch, Hash};
use mcsm_core::jobs::{JobState, JobView, Jobs};
use mcsm_core::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::packs::Leave;
use mcsm_core::provider::{Build, Channel, GameVersion, InstallPlan, Method, Provider};
use mcsm_core::run::{RunState, StartError};
use mcsm_core::{Error, Instead, Result};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::runtime::Runtime;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

use fake::{Unwritable, config, fake_server, free_port, java_exe, stand_in};
use restore::{PATIENCE, Place, Snapshot, all_in, looked_at, write};

/// How long it is watched that something does not happen.
const WHILE: Duration = Duration::from_millis(400);
/// What the app makes in the folder of a server while it exchanges something.
const SCRATCH: &str = ".mcsm-restore";
const GAME: &str = "26.4.1";
/// What the publisher says of every core here.
const PUBLISHED: &str = "0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a";
/// The files of the core that comes.
const NEW: [(&str, &[u8]); 3] = [
    ("server.jar", b"the new jar"),
    ("libraries/lib.jar", b"a new library"),
    ("versions/26.4.1/game.jar", b"the game"),
];

/// What the publisher of the cores does when it is asked.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Answers,
    Offline,
    /// Does not answer while it is this.
    Hangs,
}

/// A publisher that offers one build of everything, which is downloaded from
/// nowhere: what a test wants to come is in the store already.
#[derive(Clone)]
struct Offer(Arc<Mutex<Mode>>, Arc<AtomicU32>);

impl Offer {
    async fn asked(&self) -> Result<()> {
        loop {
            let mode = *self.0.lock().unwrap();
            match mode {
                Mode::Answers => return Ok(()),
                Mode::Offline => return Err(Error::Offline),
                Mode::Hangs => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    }
}

#[async_trait]
impl Provider for Offer {
    async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
        unreachable!("changing a core asks for no versions")
    }

    async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
        self.asked().await?;
        Ok(vec![Build {
            id: "9".to_string(),
            channel: Channel::Stable,
            recommended: false,
        }])
    }

    async fn plan(&self, _: &dyn Fetch, _: &str, _: &str) -> Result<InstallPlan> {
        self.asked().await?;
        Ok(InstallPlan {
            java_major: self.1.load(Ordering::SeqCst),
            artifact: Artifact {
                url: "http://127.0.0.1:1/server.jar".to_string(),
                file_name: "server.jar".to_string(),
                hash: Some(Hash::Sha256(PUBLISHED.to_string())),
                size: Some(1),
            },
            method: Method::RunJar,
        })
    }
}

type Hook = Box<dyn FnMut(Step) + Send>;

struct World {
    place: Place,
    offer: Offer,
    hook: Arc<Mutex<Option<Hook>>>,
    /// What the drive of the backups has left.
    free: Arc<Mutex<Option<u64>>>,
    servers: Mutex<Vec<PathBuf>>,
    root: PathBuf,
    /// Removes the folder of a world that was made for one test.
    _dir: Option<TempDir>,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        World::open(dir.path().to_path_buf()).owning(dir)
    }

    /// The app in `root`, with what an earlier one may have left there.
    fn open(root: PathBuf) -> World {
        let hook: Arc<Mutex<Option<Hook>>> = Arc::default();
        let free = Arc::new(Mutex::new(Some(1 << 40)));
        let (hooked, told) = (hook.clone(), free.clone());
        let backups = root.join("home/MinecraftServers/_backups");
        let major = Arc::new(AtomicU32::new(25));
        let offer = Offer(Arc::new(Mutex::new(Mode::Answers)), major);
        let asked = offer.clone();
        let jobs = Jobs::new().with_providers(move |_, _| Box::new(asked.clone()));
        let options = |options: &mut Options| {
            options.free_disk = Arc::new(move |dir| match dir.starts_with(&backups) {
                true => *told.lock().unwrap(),
                false => Some(1 << 40),
            });
            options.on_step = Arc::new(move |step| {
                // Not kept locked: it can wait, or panic.
                let hook = hooked.lock().unwrap().take();
                if let Some(mut hook) = hook {
                    hook(step);
                    hooked.lock().unwrap().get_or_insert(hook);
                }
            });
        };
        let place = Place::open_with(&root, options, jobs);
        // The Java that every core here is said to need: it is never run but
        // by a test that starts a server.
        let exe = java_exe(&place.paths);
        stand_in(&exe, fake_server());
        World {
            place,
            offer,
            hook,
            free,
            servers: Mutex::default(),
            root,
            _dir: None,
        }
    }

    fn owning(mut self, dir: TempDir) -> World {
        self._dir = Some(dir);
        self
    }

    fn backups(&self) -> &Arc<Backups> {
        &self.place.backups
    }

    /// Has the store keep a core of these files, the first of which starts it.
    fn keep(&self, kind: ServerKind, files: &[(&str, &[u8])]) {
        let launch = LaunchSpec::Jar {
            file: files[0].0.to_string(),
        };
        self.keep_started(kind, files, launch);
    }

    /// Has the store keep a core of these files that is started this way.
    fn keep_started(&self, kind: ServerKind, files: &[(&str, &[u8])], launch: LaunchSpec) {
        let from = tempfile::tempdir_in(&self.root).unwrap();
        for (at, bytes) in files {
            write(from.path(), at, bytes);
        }
        let cores = &self.place.ctx.cores;
        cores
            .keep(from.path(), &key(kind), &launch, 25, Some(PUBLISHED))
            .unwrap();
    }

    /// A server of Paper that is off, with a world, settings and a plugin, and
    /// with the core that comes for Purpur in the store.
    fn add(&self, id: &str) -> PathBuf {
        let dir = self.place.add(&config(id, ""));
        write(&dir, "server.jar", b"the old jar");
        write(&dir, "eula.txt", b"eula=false\n");
        write(&dir, "server.properties", b"motd=oak\n");
        write(&dir, "plugins/essentials.jar", b"a plugin");
        write(&dir, "plugins/essentials/config.yml", b"homes: 3\n");
        write(&dir, "world/level.dat", &level(Some(GAME)));
        write(&dir, "world/region/r.0.0.mca", b"a region");
        write(&dir, "world_nether/level.dat", b"nether");
        self.keep(ServerKind::Purpur, &NEW);
        dir
    }

    /// A server that can be started: the fake one, which holds nothing of the
    /// game, so nobody agrees to anything here.
    fn add_fake(&self, id: &str) -> PathBuf {
        self.add_fake_with(id, "")
    }

    /// As `add_fake`, with what the fake server is told to do.
    fn add_fake_with(&self, id: &str, told: &str) -> PathBuf {
        let dir = self.place.add(&config(id, told));
        self.servers.lock().unwrap().push(dir.clone());
        fs::write(dir.join("server.jar"), "").unwrap();
        fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
        let settings = format!("server-ip=127.0.0.1\nserver-port={}\n", free_port());
        fs::write(dir.join("server.properties"), settings).unwrap();
        // What comes starts the fake server as well as what is there.
        self.keep(ServerKind::Purpur, &[("server.jar", b"")]);
        dir
    }

    /// Notes these files as the core that the app put into the server.
    fn note(&self, id: &str, files: &[(&str, &[u8])]) {
        let files = files.iter().map(|(path, bytes)| CoreFile {
            path: path.to_string(),
            size: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
        });
        let list = CoreList {
            key: CoreKey {
                kind: ServerKind::Paper,
                loader: None,
                game: GAME.to_string(),
                build: "7".to_string(),
            },
            files: files.collect(),
            launch: LaunchSpec::Jar {
                file: "server.jar".to_string(),
            },
            java_major: 25,
            published: None,
        };
        let file = self.note_file(id);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, serde_json::to_vec(&list).unwrap()).unwrap();
    }

    fn note_file(&self, id: &str) -> PathBuf {
        let cores = self.place.paths.state.join("cores");
        cores.join(format!("{id}.json"))
    }

    fn undo_file(&self, id: &str) -> PathBuf {
        let undos = self.place.paths.state.join("undo");
        undos.join(format!("{id}.json"))
    }

    /// Where a change or an undo that is not at its end yet is written down.
    fn pending_file(&self, id: &str) -> PathBuf {
        self.undo_file(id).with_extension("next")
    }

    /// The file of a whole backup.
    fn zip(&self, id: &str, backup: &str) -> PathBuf {
        let dir = self.place.ctx.plans.get(id).unwrap().backup.dir.unwrap();
        dir.join("manual").join(backup)
    }

    /// Has the next job wait at `step` until what this gives is sent to, and
    /// tells when it is there.
    fn pause_at(&self, step: Step) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, waiting) = std::sync::mpsc::channel();
        let (go_on, gone_on) = std::sync::mpsc::channel::<()>();
        let gone_on = Mutex::new(gone_on);
        let mut told = false;
        self.on_step(move |now| {
            if now == step && !told {
                told = true;
                reached.send(()).unwrap();
                let _ = gone_on.lock().unwrap().recv();
            }
        });
        (waiting, go_on)
    }

    async fn change(&self, id: &str, kind: ServerKind) -> Result<()> {
        change_of(self.backups().clone(), id, kind).await
    }

    async fn run(&self, id: &str) {
        self.place.supervisor.start(id, false).await.unwrap();
        self.until(id, |state| matches!(state, RunState::Running { .. }))
            .await;
    }

    async fn until(&self, id: &str, mut done: impl FnMut(&RunState) -> bool) {
        let mut state = self.place.supervisor.state(id);
        let reached = state.wait_for(|now| done(&now.state));
        tokio::time::timeout(PATIENCE, reached)
            .await
            .expect("it does not come to that state")
            .unwrap();
    }

    fn state(&self, id: &str) -> RunState {
        self.place.supervisor.state(id).borrow().state.clone()
    }

    async fn listed(&self, id: &str) -> Vec<BackupInfo> {
        let overview = self.backups().overview(id).await.unwrap();
        overview.manual.backups
    }

    /// What a whole backup holds of a file, `None` if it has none there.
    fn held(&self, id: &str, backup: &str, path: &str) -> Option<Vec<u8>> {
        let dir = self.place.ctx.plans.get(id).unwrap().backup.dir.unwrap();
        let home = mcsm_core::backup::place::Home::open(&dir, id).unwrap();
        let mut contents = home.full_contents(backup).unwrap();
        let is_it = |entry: &mcsm_core::backup::Entry| {
            entry.path == path && matches!(entry.kind, EntryKind::File { .. })
        };
        let at = contents.entries().iter().position(is_it)?;
        let mut bytes = Vec::new();
        contents.copy(at, &mut bytes).unwrap();
        Some(bytes)
    }

    fn config(&self, id: &str) -> ServerConfig {
        let read = |server: &mcsm_core::model::Server| Ok(server.config.clone());
        self.place.ctx.store.with_server(id, read).unwrap()
    }

    fn on_step(&self, hook: impl FnMut(Step) + Send + 'static) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }

    /// Returns once a change of the core is at this stage, with its job.
    async fn until_stage(&self, stage: Stage) -> u64 {
        let mut jobs = self.backups().jobs();
        let is_there = |job: &&mcsm_core::backup::BackupJob| {
            (job.work, job.stage) == (Work::Core, stage) && matches!(job.state, JobState::Active)
        };
        let reached = jobs.wait_for(|jobs| jobs.iter().any(|job| is_there(&job)));
        let reached = tokio::time::timeout(PATIENCE, reached).await;
        let jobs = reached.expect("no job comes to that stage").unwrap();
        jobs.iter().find(is_there).unwrap().id
    }

    /// Fails unless nothing is left of a change that did not come about.
    #[track_caller]
    fn assert_untouched(&self, id: &str, before: &Snapshot) {
        let dir = self.place.dir(id);
        assert_eq!(differing(&all_in(&dir), before), Vec::<String>::new());
        assert!(!self.place.record(id).exists());
        assert!(!self.undo_file(id).exists());
        assert!(self.backups().undo_of_core(id).is_none());
        // Nor of the folder in which the core was made ready.
        let holder = dir.parent().unwrap().join(".installing");
        let left = fs::read_dir(holder).map_or(0, Iterator::count);
        assert_eq!(left, 0);
    }
}

impl Drop for World {
    /// Ends the servers of this test, also when it failed.
    fn drop(&mut self) {
        for dir in self.servers.get_mut().unwrap() {
            let _ = fs::write(dir.join("end-of-test"), "");
        }
        if self.servers.get_mut().unwrap().is_empty() {
            return;
        }
        let start = Instant::now();
        let exe = java_exe(&self.place.paths);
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

/// Asks whether the core can be changed and, if so, changes it as a user
/// does who agrees at once.
async fn change_of(backups: Arc<Backups>, id: &str, kind: ServerKind) -> Result<()> {
    match backups.can_change_core(id, &wish(kind)).await {
        CanChange::Yes { seen, .. } => backups.change_core(id, wish(kind), seen, true).await,
        CanChange::No(error) => Err(error),
    }
}

fn key(kind: ServerKind) -> CoreKey {
    CoreKey {
        kind,
        loader: None,
        game: GAME.to_string(),
        build: "9".to_string(),
    }
}

fn wish(kind: ServerKind) -> CoreWish {
    CoreWish {
        kind,
        loader: None,
        game: GAME.to_string(),
        build: None,
    }
}

/// A `level.dat` that a game of this version saved, or one from before the
/// game wrote its version there.
fn level(version: Option<&str>) -> Vec<u8> {
    fn named(out: &mut Vec<u8>, id: u8, name: &str) {
        out.push(id);
        out.extend((name.len() as u16).to_be_bytes());
        out.extend(name.as_bytes());
    }
    let mut nbt = Vec::new();
    named(&mut nbt, 10, "");
    named(&mut nbt, 10, "Data");
    named(&mut nbt, 3, "DataVersion");
    nbt.extend(4000_i32.to_be_bytes());
    if let Some(version) = version {
        named(&mut nbt, 10, "Version");
        named(&mut nbt, 8, "Name");
        nbt.extend((version.len() as u16).to_be_bytes());
        nbt.extend(version.as_bytes());
        nbt.push(0);
    }
    nbt.extend([0, 0]);
    let mut packed = GzEncoder::new(Vec::new(), Compression::default());
    packed.write_all(&nbt).unwrap();
    packed.finish().unwrap()
}

/// What differs between two folders but the `server.json`, of which only what
/// it says counts, and that is asked apart.
fn differing(now: &Snapshot, expected: &Snapshot) -> Vec<String> {
    let mut differing = restore::differences(now, expected);
    differing.retain(|name| name != "server.json");
    differing
}

/// Only these of a folder.
fn only(all: &Snapshot, tops: &[&str]) -> Snapshot {
    let is_in = |name: &str| {
        let top = name.split('/').next().unwrap_or(name);
        tops.contains(&top)
    };
    let kept = all.iter().filter(|(name, _)| is_in(name));
    kept.map(|(name, what)| (name.clone(), what.clone()))
        .collect()
}

fn bytes_of(all: &Snapshot, name: &str) -> Option<Vec<u8>> {
    all.get(name)?.as_ref().map(|(bytes, _)| bytes.clone())
}

fn json_of(dir: &Path) -> BTreeMap<String, serde_json::Value> {
    serde_json::from_slice(&fs::read(dir.join("server.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn a_change_leaves_worlds_settings_and_plugins_alone() {
    let world = World::new();
    let dir = world.add("a");
    let rest = [
        "world",
        "world_nether",
        "plugins",
        "server.properties",
        "eula.txt",
    ];
    let before = only(&all_in(&dir), &rest);

    world.change("a", ServerKind::Purpur).await.unwrap();

    let now = all_in(&dir);
    // Byte for byte and with the times they had.
    assert_eq!(differing(&only(&now, &rest), &before), Vec::<String>::new());
    for (at, bytes) in NEW {
        assert_eq!(bytes_of(&now, at).as_deref(), Some(bytes), "{at}");
    }
    assert!(!dir.join(SCRATCH).exists());
    assert!(!world.place.record("a").exists());
    // The server can be started as what it is now.
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    // What was there is in a backup of all of it, named for what it was made.
    let listed = world.listed("a").await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].cause, Cause::BeforeCoreChange);
    assert_eq!(listed[0].kind, ServerKind::Paper);
    let backup = &listed[0].id;
    assert_eq!(
        world.held("a", backup, "server.jar").as_deref(),
        Some(&b"the old jar"[..])
    );
    // And the app knows which files it put there this time.
    let noted: CoreList = serde_json::from_slice(&fs::read(world.note_file("a")).unwrap()).unwrap();
    assert_eq!(noted.key, key(ServerKind::Purpur));
    assert_eq!(noted.files.len(), NEW.len());
}

#[tokio::test]
async fn only_the_core_and_its_six_entries_change() {
    let world = World::new();
    let dir = world.add("a");
    // What a later version of the app wrote there stays too.
    let mut before = json_of(&dir);
    before.insert("later".to_string(), serde_json::json!({"a": 1}));
    fs::write(
        dir.join("server.json"),
        serde_json::to_vec(&before).unwrap(),
    )
    .unwrap();
    world.place.ctx.cores.empty().unwrap();
    world.keep(ServerKind::Purpur, &[("purpur.jar", b"another name")]);

    world.change("a", ServerKind::Purpur).await.unwrap();

    let now = json_of(&dir);
    let changed: Vec<&String> = now
        .keys()
        .filter(|key| now.get(*key) != before.get(*key))
        .collect();
    assert_eq!(changed, ["build", "kind", "launch"]);
    assert_eq!(now.len(), before.len());
    let config = world.config("a");
    assert_eq!(config.kind, ServerKind::Purpur);
    assert_eq!(config.build, "9");
    assert_eq!(config.java_major, 25);
    assert_eq!(
        config.launch,
        LaunchSpec::Jar {
            file: "purpur.jar".to_string()
        }
    );
    // The file that started the old core is gone, as nothing uses it.
    assert!(!dir.join("server.jar").exists());
    assert!(dir.join("purpur.jar").is_file());
}

#[tokio::test]
async fn a_file_of_the_users_in_the_place_of_a_new_one_is_in_the_backup() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "libraries/lib.jar", b"the user's own");
    write(&dir, "libraries/other.jar", b"another of theirs");

    world.change("a", ServerKind::Purpur).await.unwrap();

    let now = all_in(&dir);
    assert_eq!(
        bytes_of(&now, "libraries/lib.jar").as_deref(),
        Some(&b"a new library"[..])
    );
    // What is beside it in the folder is not touched.
    assert_eq!(
        bytes_of(&now, "libraries/other.jar").as_deref(),
        Some(&b"another of theirs"[..])
    );
    let listed = world.listed("a").await;
    let held = world.held("a", &listed[0].id, "libraries/lib.jar");
    assert_eq!(held.as_deref(), Some(&b"the user's own"[..]));
    assert!(!dir.join(SCRATCH).exists());
}

#[tokio::test]
async fn a_changed_file_of_the_old_core_stays() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "libraries/old/same.jar", b"as it came");
    write(&dir, "libraries/old/changed.jar", b"patched by the user");
    write(&dir, "cache/unpacked.jar", b"unpacked by the server");
    world.note(
        "a",
        &[
            ("server.jar", b"the old jar"),
            ("libraries/old/same.jar", b"as it came"),
            ("libraries/old/changed.jar", b"as it came, before"),
            ("libraries/old/gone.jar", b"removed since"),
        ],
    );

    world.change("a", ServerKind::Purpur).await.unwrap();

    let now = all_in(&dir);
    assert!(!now.contains_key("libraries/old/same.jar"));
    assert_eq!(
        bytes_of(&now, "libraries/old/changed.jar").as_deref(),
        Some(&b"patched by the user"[..])
    );
    // What the app does not know of stays, and so does a folder that is empty.
    assert_eq!(
        bytes_of(&now, "cache/unpacked.jar").as_deref(),
        Some(&b"unpacked by the server"[..])
    );
    assert!(now.contains_key("libraries/old"));
    assert_eq!(
        bytes_of(&now, "server.jar").as_deref(),
        Some(&b"the new jar"[..])
    );
}

/// Some programs put the time of a file back, and the size is often the same.
#[tokio::test]
async fn what_is_written_late_keeps_the_core_whatever_its_time_says() {
    for (late, taken_back) in [(Step::Copied, false), (Step::Copied, true)] {
        let world = World::new();
        let dir = world.add("a");
        if taken_back {
            world.change("a", ServerKind::Purpur).await.unwrap();
        }
        let config = world.config("a");
        let jar = dir.join("server.jar");
        let text = vec![b'x'; fs::read(&jar).unwrap().len()];
        let written = text.clone();
        world.on_step(move |step| {
            if step == late {
                let time = fs::metadata(&jar).unwrap().modified().unwrap();
                fs::write(&jar, &written).unwrap();
                let jar = fs::File::options().write(true).open(&jar).unwrap();
                jar.set_modified(time).unwrap();
            }
        });
        let failed = match taken_back {
            true => {
                let undo = world.backups().undo_of_core("a").unwrap();
                world.backups().undo_core("a", &undo, true).await
            }
            false => world.change("a", ServerKind::Purpur).await,
        };
        assert!(
            matches!(failed, Err(Error::ChangedOnDisk(_))),
            "{taken_back}: {failed:?}"
        );
        assert_eq!(world.config("a"), config);
        assert_eq!(fs::read(dir.join("server.jar")).unwrap(), text);
    }
}

#[tokio::test]
async fn a_server_without_a_note_loses_only_what_started_it() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "libraries/old/lib.jar", b"of the old core");
    world.place.ctx.cores.empty().unwrap();
    world.keep(ServerKind::Purpur, &[("purpur.jar", b"another name")]);

    world.change("a", ServerKind::Purpur).await.unwrap();

    assert!(!dir.join("server.jar").exists());
    assert!(dir.join("libraries/old/lib.jar").is_file());
}

#[tokio::test]
async fn nothing_changes_when_the_download_the_backup_or_the_copy_fails() {
    let world = World::new();
    let dir = world.add("a");
    let before = all_in(&dir);
    let config = world.config("a");

    // The publisher cannot be reached.
    *world.offer.0.lock().unwrap() = Mode::Offline;
    let failed = world.change("a", ServerKind::Purpur).await;
    assert!(matches!(failed, Err(Error::Offline)), "{failed:?}");
    world.assert_untouched("a", &before);
    assert!(world.listed("a").await.is_empty());
    *world.offer.0.lock().unwrap() = Mode::Answers;

    // The backup has no room, which is seen before anything is begun.
    *world.free.lock().unwrap() = Some(1000);
    let failed = world.change("a", ServerKind::Purpur).await;
    assert!(matches!(failed, Err(Error::NoRoom { .. })), "{failed:?}");
    world.assert_untouched("a", &before);
    assert!(world.listed("a").await.is_empty());
    *world.free.lock().unwrap() = Some(1 << 40);

    // The backup cannot read a file.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(dir.join("world/region/r.0.0.mca"))
        .unwrap();
    let failed = world.change("a", ServerKind::Purpur).await;
    assert!(failed.is_err(), "{failed:?}");
    drop(held);
    world.assert_untouched("a", &before);
    assert!(world.listed("a").await.is_empty());

    // A file of the user's is where a folder of the new core has to be: what
    // comes cannot be put there, which is seen before the server is stopped.
    write(&dir, "versions", b"a file");
    let before = all_in(&dir);
    let failed = world.change("a", ServerKind::Purpur).await;
    assert!(
        matches!(&failed, Err(Error::Exists { name }) if name == "versions"),
        "{failed:?}"
    );
    world.assert_untouched("a", &before);
    assert_eq!(world.config("a"), config);
    // Whatever failed, the server starts as it was.
    assert!(!mcsm_core_unfinished(&world, "a"));
}

/// Without a folder for its backups yet, and with none that could be made.
#[tokio::test]
async fn nothing_is_asked_of_the_publisher_without_a_folder_for_the_backup() {
    let world = World::new();
    let dir = world.add("a");
    let before = all_in(&dir);
    // Where the backups go unless the user chooses.
    let servers = world.root.join("locked");
    let _locked = Unwritable::new(&servers);
    let store = &world.place.ctx.store;
    let mut app = store.settings();
    app.servers_dir = servers;
    store.save_settings(&app).unwrap();
    // Whoever asks the publisher hears this and nothing else.
    *world.offer.0.lock().unwrap() = Mode::Offline;

    let failed = world.change("a", ServerKind::Purpur).await;

    assert!(matches!(failed, Err(Error::NoRights(_))), "{failed:?}");
    world.assert_untouched("a", &before);
    assert!(world.backups().jobs().borrow().is_empty());
}

/// Whether the server is refused as one whose folder is not whole.
fn mcsm_core_unfinished(world: &World, id: &str) -> bool {
    let wrote = world.place.ctx.store.with_server_to_write(id, |_| Ok(()));
    matches!(wrote, Err(Error::RestoreUnfinished(_)))
}

#[tokio::test]
async fn cancelling_before_the_swap_leaves_all_as_it_was() {
    let world = World::new();
    let dir = world.add("a");
    let before = all_in(&dir);

    // While the core is made ready.
    *world.offer.0.lock().unwrap() = Mode::Hangs;
    let backups = world.backups().clone();
    let changing = tokio::spawn(async move { change_of(backups, "a", ServerKind::Purpur).await });
    let job = world.until_stage(Stage::Fetching).await;
    world.backups().cancel(job);
    let cancelled = changing.await.unwrap();
    assert!(matches!(cancelled, Err(Error::Cancelled)), "{cancelled:?}");
    world.assert_untouched("a", &before);
    *world.offer.0.lock().unwrap() = Mode::Answers;

    // While the server is backed up.
    let (backups, stop) = (world.backups().clone(), world.backups().clone());
    world.on_step(move |step| {
        if step == Step::Copying {
            let jobs = stop.jobs().borrow().clone();
            let active = jobs
                .iter()
                .find(|job| matches!(job.state, JobState::Active));
            stop.cancel(active.unwrap().id);
        }
    });
    let cancelled = change_of(backups, "a", ServerKind::Purpur).await;
    assert!(matches!(cancelled, Err(Error::Cancelled)), "{cancelled:?}");
    world.assert_untouched("a", &before);
    assert!(world.listed("a").await.is_empty());

    // Once the first thing is moved it goes to its end, whoever stops it.
    let stop = world.backups().clone();
    world.on_step(move |step| {
        if step == Step::Swapping {
            let jobs = stop.jobs().borrow().clone();
            let active = jobs
                .iter()
                .find(|job| matches!(job.state, JobState::Active));
            stop.cancel(active.unwrap().id);
        }
    });
    world.change("a", ServerKind::Purpur).await.unwrap();
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    assert_eq!(fs::read(dir.join("server.jar")).unwrap(), b"the new jar");
}

/// The Java is the one `server.json` names, and the folder may be anybody's:
/// one off the drives of this PC is not run to be asked its version.
#[tokio::test]
async fn a_java_off_the_drives_of_this_pc_is_not_run_before_a_change_of_the_core() {
    let world = World::new();
    world.add("a");
    // The core needs another Java than the one of the user's own is.
    world.offer.1.store(21, Ordering::SeqCst);
    let own = java_exe(&world.place.paths);
    // The same file, by a way that is not of a drive of this PC.
    let away = PathBuf::from(format!(r"\\.\{}", own.display()));
    for (path, told) in [(own, vec![Concern::JavaDoesNotFit]), (away, Vec::new())] {
        let java = JavaChoice::Custom { path };
        let set = move |config: &mut ServerConfig| config.java = java.clone();
        world.place.ctx.store.change("a", set).unwrap();
        let wish = wish(ServerKind::Purpur);
        let asked = world.backups().can_change_core("a", &wish).await;
        let CanChange::Yes { concerns, .. } = asked else {
            panic!("{asked:?}");
        };
        assert_eq!(concerns, told);
    }
}

#[tokio::test]
async fn a_running_server_is_stopped_first_and_not_started_after() {
    let world = World::new();
    let dir = world.add_fake_with("a", "--world");
    world.run("a").await;
    // As the game does, it has the lock of its world: that is no other
    // program's.
    let lock = fs::read(dir.join("world/session.lock"));
    assert!(lock.is_err(), "the fake server holds no lock");
    let asked = world
        .backups()
        .can_change_core("a", &wish(ServerKind::Purpur))
        .await;
    assert!(matches!(asked, CanChange::Yes { .. }), "{asked:?}");

    world.change("a", ServerKind::Purpur).await.unwrap();

    assert_eq!(world.state("a"), RunState::Stopped);
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    // Nor a while later.
    tokio::time::sleep(WHILE).await;
    assert_eq!(world.state("a"), RunState::Stopped);
    // It was off when it was backed up: nothing of it was left out.
    let listed = world.listed("a").await;
    assert_eq!(listed[0].left_out, 0);
    // No yes to the EULA was written for it.
    assert_eq!(fs::read(dir.join("eula.txt")).unwrap(), b"eula=true\n");
    // And it starts as what it is now.
    world.run("a").await;
    world.place.supervisor.stop("a").await.unwrap();
}

#[tokio::test]
async fn starting_deleting_and_schedules_wait_or_are_refused_meanwhile() {
    let world = World::new();
    let dir = world.add_fake("a");
    let before = all_in(&dir);
    // The change waits at its first unit until it is let go.
    let (reached, waiting) = std::sync::mpsc::channel();
    let (go_on, gone_on) = std::sync::mpsc::channel::<()>();
    let gone_on = Mutex::new(gone_on);
    let mut told = false;
    world.on_step(move |step| {
        if step == Step::Swapping && !told {
            told = true;
            reached.send(()).unwrap();
            let _ = gone_on.lock().unwrap().recv();
        }
    });
    let backups = world.backups().clone();
    let changing = tokio::spawn(async move { change_of(backups, "a", ServerKind::Purpur).await });
    tokio::task::spawn_blocking(move || waiting.recv().unwrap())
        .await
        .unwrap();

    // It is not started, by the user or by a schedule, which start it the same way.
    let refused = world.place.supervisor.start("a", false).await;
    assert!(
        matches!(&refused, Err(StartError::Other(Error::Changing(id) | Error::RestoreUnfinished(id))) if id == "a"),
        "{refused:?}"
    );
    assert_eq!(world.state("a"), RunState::Stopped);
    // Nor is it removed, from the list or to the Recycle Bin.
    let store = &world.place.ctx.store;
    assert!(store.forget("a").is_err());
    assert!(store.trash("a").is_err());
    assert!(dir.join("server.json").is_file());
    // A backup waits for its turn.
    let backups = world.backups().clone();
    let backing_up = tokio::spawn(async move { backups.manual("a", "meanwhile").await });
    tokio::time::sleep(WHILE).await;
    assert!(!backing_up.is_finished());
    // And so does another change of the core.
    let again = world
        .backups()
        .can_change_core("a", &wish(ServerKind::Purpur))
        .await;
    assert!(matches!(again, CanChange::No(_)), "{again:?}");

    go_on.send(()).unwrap();
    changing.await.unwrap().unwrap();
    let made = backing_up.await.unwrap().unwrap();
    // It holds the server as it is after the change.
    assert_eq!(made.info.kind, ServerKind::Purpur);
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    assert_ne!(differing(&all_in(&dir), &before), Vec::<String>::new());
}

#[tokio::test]
async fn the_nether_of_paper_is_found_by_vanilla() {
    let world = World::new();
    world.keep(ServerKind::Vanilla, &NEW);
    // A world from before 26.1, as Paper kept it then.
    let old = world.add("old");
    write(&old, "world/level.dat", &level(Some("1.20.1")));
    write(&old, "world_nether/DIM-1/region/r.0.0.mca", b"the nether");
    write(&old, "world_the_end/DIM1/region/r.0.0.mca", b"the end");
    world.change("old", ServerKind::Vanilla).await.unwrap();
    let now = all_in(&old);
    assert_eq!(
        bytes_of(&now, "world/DIM-1/region/r.0.0.mca").as_deref(),
        Some(&b"the nether"[..])
    );
    assert_eq!(
        bytes_of(&now, "world/DIM1/region/r.0.0.mca").as_deref(),
        Some(&b"the end"[..])
    );
    assert!(!now.contains_key("world_nether/DIM-1"));
    assert!(!now.contains_key("world_the_end/DIM1"));

    // One of 26.1 or later: what Paper keeps with the overworld goes into a
    // folder of the world that is not there yet.
    let new = world.add("new");
    let of_paper = "world/dimensions/minecraft/overworld/data/minecraft";
    for name in ["game_rules.dat", "weather.dat", "world_gen_settings.dat"] {
        write(&new, &format!("{of_paper}/{name}"), name.as_bytes());
    }
    write(&new, &format!("{of_paper}/raids.dat"), b"stays");
    // The clock lies at both places, the one Paper does not use at 0.
    write(&new, &format!("{of_paper}/world_clocks.dat"), b"day 12");
    write(&new, "world/data/minecraft/world_clocks.dat", b"day 0");
    world.change("new", ServerKind::Vanilla).await.unwrap();
    let now = all_in(&new);
    for name in ["game_rules.dat", "weather.dat", "world_gen_settings.dat"] {
        let moved = bytes_of(&now, &format!("world/data/minecraft/{name}"));
        assert_eq!(moved.as_deref(), Some(name.as_bytes()), "{name}");
        assert!(!now.contains_key(&format!("{of_paper}/{name}")), "{name}");
    }
    assert!(now.contains_key(&format!("{of_paper}/raids.dat")));
    let clock = bytes_of(&now, "world/data/minecraft/world_clocks.dat");
    assert_eq!(clock.as_deref(), Some(&b"day 12"[..]));
    assert!(!now.contains_key(&format!("{of_paper}/world_clocks.dat")));
    let is_old =
        |held: &Option<(Vec<u8>, _)>| held.as_ref().is_some_and(|(held, _)| held == b"day 0");
    assert!(!now.values().any(is_old));
    // The one that went is in the backup of before, and comes back with it.
    let undo = world.backups().undo_of_core("new").expect("there is one");
    world.backups().undo_core("new", &undo, true).await.unwrap();
    let now = all_in(&new);
    let clock = bytes_of(&now, "world/data/minecraft/world_clocks.dat");
    assert_eq!(clock.as_deref(), Some(&b"day 0"[..]));
    let clock = bytes_of(&now, &format!("{of_paper}/world_clocks.dat"));
    assert_eq!(clock.as_deref(), Some(&b"day 12"[..]));

    // Where the Nether is at both places nothing is changed, and it is said why
    // before anything is asked for.
    let both = world.add("both");
    write(&both, "world/level.dat", &level(Some("1.20.1")));
    write(&both, "world_nether/DIM-1/region/r.0.0.mca", b"of Paper");
    write(&both, "world/DIM-1/region/r.0.0.mca", b"of Vanilla");
    let before = all_in(&both);
    let asked = world
        .backups()
        .can_change_core("both", &wish(ServerKind::Vanilla))
        .await;
    assert!(
        matches!(&asked, CanChange::No(Error::CoreChangeRefused(Why::InTheWay(at))) if at == "world/DIM-1"),
        "{asked:?}"
    );
    let refused = world.change("both", ServerKind::Vanilla).await;
    assert!(
        matches!(&refused, Err(Error::CoreChangeRefused(Why::InTheWay(_)))),
        "{refused:?}"
    );
    world.assert_untouched("both", &before);
    // What nobody has tried with a real server is not offered either.
    let asked = world
        .backups()
        .can_change_core("both", &wish(ServerKind::Spigot))
        .await;
    assert!(
        matches!(
            &asked,
            CanChange::No(Error::CoreChangeRefused(Why::NotTried))
        ),
        "{asked:?}"
    );
}

fn junction(link: &Path, to: &Path) {
    // `mklink` takes a `/` for the start of an option.
    let plain = |path: &Path| path.components().collect::<PathBuf>();
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([plain(link), plain(to)])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[tokio::test]
async fn a_folder_beside_the_world_that_stays_refuses_worlds_that_paper_would_not_take() {
    for (beside, dimension) in [("world_nether", "DIM-1"), ("world_the_end", "DIM1")] {
        let world = World::new();
        world.keep(ServerKind::Vanilla, &NEW);
        world.keep(ServerKind::Paper, &NEW);
        let backups = world.backups();
        // A backup as Vanilla keeps a world from before 26.1: no folder
        // beside it.
        let dir = world.add("a");
        fs::remove_dir_all(dir.join("world_nether")).unwrap();
        write(&dir, "world/level.dat", &level(Some("1.20.1")));
        let config = |config: &mut ServerConfig| config.kind = ServerKind::Vanilla;
        world.place.ctx.store.change("a", config).unwrap();
        write(
            &dir,
            &format!("world/{dimension}/region/r.0.0.mca"),
            b"then",
        );
        let auto = worlds_backed_up(&world, "a").await;
        let whole = backups.manual("a", "").await.unwrap().info.id;

        // Paper has it since, with a link in its folder beside the world,
        // which no restore takes away: the folder stays.
        world.change("a", ServerKind::Paper).await.unwrap();
        fs::remove_dir_all(dir.join("world").join(dimension)).unwrap();
        write(
            &dir,
            &format!("{beside}/{dimension}/region/r.0.0.mca"),
            b"since",
        );
        let maps = tempfile::tempdir().unwrap();
        junction(&dir.join(beside).join("maps"), maps.path());
        let before = all_in(&dir);

        // Paper takes a dimension out of the world only into a folder it can
        // make: with this one left, what was put back would look lost.
        for (tab, backup) in [(Tab::Auto, &auto), (Tab::Manual, &whole)] {
            let refused = backups.restore("a", tab, backup, What::World, true).await;
            assert!(
                matches!(refused, Err(Error::WorldOfOtherKind(_))),
                "{beside} {tab:?}: {refused:?}"
            );
            assert_eq!(differing(&all_in(&dir), &before), Vec::<String>::new());
            assert!(!dir.join(SCRATCH).exists());
            assert!(!world.place.record("a").exists());
        }
    }
}

#[tokio::test]
async fn a_folder_beside_the_world_that_goes_with_the_folder_it_is_in_refuses_nothing() {
    let world = World::new();
    let backups = world.backups();
    // A world in a folder, as Vanilla keeps one from before 26.1.
    let dir = world.add("a");
    fs::remove_dir_all(dir.join("world_nether")).unwrap();
    fs::rename(dir.join("world"), dir.join("Realm")).unwrap();
    fs::create_dir(dir.join("maps")).unwrap();
    fs::rename(dir.join("Realm"), dir.join("maps/Realm")).unwrap();
    write(&dir, "maps/Realm/level.dat", &level(Some("1.20.1")));
    write(&dir, "maps/Realm/DIM-1/region/r.0.0.mca", b"then");
    write(&dir, "server.properties", b"level-name=maps/Realm\n");
    let vanilla = |config: &mut ServerConfig| config.kind = ServerKind::Vanilla;
    world.place.ctx.store.change("a", vanilla).unwrap();
    let auto = worlds_backed_up(&world, "a").await;

    // Paper has it since, and its world is the folder that the other one
    // was in, with a folder in it that is named as the Nether of that one.
    let paper = |config: &mut ServerConfig| config.kind = ServerKind::Paper;
    world.place.ctx.store.change("a", paper).unwrap();
    fs::remove_dir_all(dir.join("maps")).unwrap();
    write(&dir, "maps/level.dat", &level(Some("1.20.1")));
    write(&dir, "maps/Realm_nether/DIM-1/region/r.0.0.mca", b"since");
    write(&dir, "server.properties", b"level-name=maps\n");

    // All of that folder goes, and the one beside the world with it.
    let put_back = backups.restore("a", Tab::Auto, &auto, What::World, true);
    put_back.await.unwrap();
    let now = all_in(&dir);
    let nether = bytes_of(&now, "maps/Realm/DIM-1/region/r.0.0.mca");
    assert_eq!(nether.as_deref(), Some(&b"then"[..]), "{:?}", now.keys());
    assert!(!now.contains_key("maps/Realm_nether"), "{:?}", now.keys());
}

#[tokio::test]
async fn a_file_named_as_a_nether_is_none() {
    let world = World::new();
    let backups = world.backups();
    let dir = world.add("a");
    fs::remove_dir_all(dir.join("world_nether")).unwrap();
    write(&dir, "world/level.dat", &level(Some("1.20.1")));
    write(&dir, "world/region/r.0.0.mca", b"then");
    // No world, and so not what a restore of the worlds unpacks.
    write(&dir, "world_nether", b"a file");
    let vanilla = |config: &mut ServerConfig| config.kind = ServerKind::Vanilla;
    world.place.ctx.store.change("a", vanilla).unwrap();
    let whole = backups.manual("a", "").await.unwrap().info.id;

    // Between kinds that nobody tried, a world with only its overworld goes.
    let spigot = |config: &mut ServerConfig| config.kind = ServerKind::Spigot;
    world.place.ctx.store.change("a", spigot).unwrap();
    write(&dir, "world/region/r.0.0.mca", b"since");
    let put_back = backups.restore("a", Tab::Manual, &whole, What::World, true);
    put_back.await.unwrap();
    let now = all_in(&dir);
    assert_eq!(bytes_of(&now, "world/region/r.0.0.mca").unwrap(), b"then");
    assert_eq!(bytes_of(&now, "world_nether").unwrap(), b"a file");
}

#[tokio::test]
async fn a_nether_that_the_list_of_worlds_does_not_name_refuses_all_the_same() {
    let world = World::new();
    let backups = world.backups();
    let dir = world.add("a");
    fs::remove_dir_all(dir.join("world_nether")).unwrap();
    write(&dir, "world/level.dat", &level(Some("1.20.1")));
    write(&dir, "world/region/r.0.0.mca", b"then");
    let vanilla = |config: &mut ServerConfig| config.kind = ServerKind::Vanilla;
    world.place.ctx.store.change("a", vanilla).unwrap();
    // A backup from when there was no Nether names only the world. The same
    // zip with a Nether in it is one whose list is behind its files.
    let whole = backups.manual("a", "").await.unwrap().info.id;
    let honest = world.zip("a", &whole);
    let forged = honest.with_file_name("forged.zip");
    let mut from = zip::ZipArchive::new(fs::File::open(&honest).unwrap()).unwrap();
    let mut to = zip::ZipWriter::new(fs::File::create(&forged).unwrap());
    for at in 0..from.len() {
        to.raw_copy_file(from.by_index_raw(at).unwrap()).unwrap();
    }
    let plain = zip::write::SimpleFileOptions::default();
    to.start_file("world_nether/DIM-1/region/r.0.0.mca", plain)
        .unwrap();
    to.write_all(b"the nether of then").unwrap();
    to.set_raw_comment(from.comment().to_vec().into()).unwrap();
    to.finish().unwrap();

    let spigot = |config: &mut ServerConfig| config.kind = ServerKind::Spigot;
    world.place.ctx.store.change("a", spigot).unwrap();
    write(&dir, "world/region/r.0.0.mca", b"since");
    write(
        &dir,
        "world_nether/DIM-1/region/r.0.0.mca",
        b"the nether of now",
    );
    let before = all_in(&dir);
    let refused = backups.restore("a", Tab::Manual, "forged.zip", What::World, true);
    let refused = refused.await;
    assert!(
        matches!(refused, Err(Error::WorldOfOtherKind(_))),
        "{refused:?}"
    );
    assert_eq!(all_in(&dir), before);
}

#[tokio::test]
async fn a_start_file_that_is_named_in_other_letters_than_the_disk_has_is_in_the_backup() {
    let world = World::new();
    let dir = world.add("a");
    // Windows starts it by either spelling, and a backup lists the disk's.
    fs::rename(dir.join("server.jar"), dir.join("\u{c9}.jar")).unwrap();
    let named = |config: &mut ServerConfig| {
        config.launch = LaunchSpec::Jar {
            file: "\u{e9}.jar".to_string(),
        }
    };
    world.place.ctx.store.change("a", named).unwrap();
    world.change("a", ServerKind::Purpur).await.unwrap();
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
}

#[tokio::test]
async fn a_start_file_that_is_named_by_its_short_name_has_no_way_back() {
    let world = World::new();
    let dir = world.add("a");
    fs::rename(dir.join("server.jar"), dir.join("the server of old.jar")).unwrap();
    // A short name is the disk's to give: the same file unpacked elsewhere
    // can have another, and the server would not find what starts it.
    let short = "THESER~1.JAR";
    if !dir.join(short).is_file() {
        // The disk gives no short names.
        return;
    }
    let named = |config: &mut ServerConfig| {
        config.launch = LaunchSpec::Jar {
            file: short.to_string(),
        }
    };
    world.place.ctx.store.change("a", named).unwrap();
    let before = all_in(&dir);
    let refused = world.change("a", ServerKind::Purpur).await;
    assert!(
        matches!(&refused, Err(Error::CoreChangeRefused(Why::NoWayBack(file))) if file == short),
        "{refused:?}"
    );
    assert_eq!(all_in(&dir), before);
    assert_eq!(world.config("a").kind, ServerKind::Paper);
}

#[tokio::test]
async fn a_server_is_not_stopped_for_worlds_that_its_kind_never_takes() {
    let world = World::new();
    let dir = world.add_fake("a");
    write(&dir, "world/level.dat", &level(Some("1.20.1")));
    write(&dir, "world/DIM-1/region/r.0.0.mca", b"the nether");
    let auto = worlds_backed_up(&world, "a").await;
    let spigot = |config: &mut ServerConfig| config.kind = ServerKind::Spigot;
    world.place.ctx.store.change("a", spigot).unwrap();
    world.run("a").await;

    let refused = world
        .backups()
        .restore("a", Tab::Auto, &auto, What::World, true);
    let refused = refused.await;
    assert!(
        matches!(refused, Err(Error::WorldOfOtherKind(_))),
        "{refused:?}"
    );
    let now = world.state("a");
    assert!(matches!(now, RunState::Running { .. }), "{now:?}");
    world.place.supervisor.stop("a").await.unwrap();
}

/// Makes an automatic backup of the worlds of a server and gives its name.
async fn worlds_backed_up(world: &World, id: &str) -> String {
    match world.backups().auto(id, Cause::Manual).await.unwrap() {
        Auto::Made(made) => made.id,
        Auto::Nobody => panic!("nothing was backed up"),
    }
}

#[tokio::test]
async fn worlds_from_before_a_change_go_back_to_where_the_core_of_now_looks() {
    let world = World::new();
    world.keep(ServerKind::Vanilla, &NEW);
    let backups = world.backups();
    let held = |now: &Snapshot, at: &str| bytes_of(now, at);

    // A world from before 26.1, as Paper kept it then, in an automatic backup
    // and in a whole one.
    let old = world.add("old");
    write(&old, "world/level.dat", &level(Some("1.20.1")));
    write(&old, "world/region/r.0.0.mca", b"then");
    write(&old, "world_nether/DIM-1/region/r.0.0.mca", b"the nether");
    write(&old, "world_the_end/DIM1/region/r.0.0.mca", b"the end");
    let auto = worlds_backed_up(&world, "old").await;
    let whole = backups.manual("old", "").await.unwrap().info.id;
    world.change("old", ServerKind::Vanilla).await.unwrap();
    for (tab, backup) in [(Tab::Auto, &auto), (Tab::Manual, &whole)] {
        // It is played on with the new core.
        write(&old, "world/region/r.0.0.mca", b"since");
        write(&old, "world/DIM-1/region/r.0.0.mca", b"since");
        write(&old, "world/DIM-1/region/r.1.1.mca", b"since");
        let put_back = backups.restore("old", tab, backup, What::World, true);
        put_back.await.unwrap();
        let now = all_in(&old);
        let name = format!("{tab:?}: {:?}", now.keys().collect::<Vec<_>>());
        assert_eq!(world.config("old").kind, ServerKind::Vanilla, "{name}");
        assert_eq!(held(&now, "world/region/r.0.0.mca").unwrap(), b"then");
        let nether = held(&now, "world/DIM-1/region/r.0.0.mca");
        assert_eq!(nether.as_deref(), Some(&b"the nether"[..]), "{name}");
        let end = held(&now, "world/DIM1/region/r.0.0.mca");
        assert_eq!(end.as_deref(), Some(&b"the end"[..]), "{name}");
        assert!(!now.contains_key("world/DIM-1/region/r.1.1.mca"), "{name}");
        // Nothing of them is where only Paper looks, as after the change.
        assert!(!now.contains_key("world_nether/DIM-1"), "{name}");
        assert!(!now.contains_key("world_the_end/DIM1"), "{name}");
        assert!(!old.join(SCRATCH).exists(), "{name}");
    }

    // One of 26.1 or later.
    let new = world.add("new");
    let of_paper = "world/dimensions/minecraft/overworld/data/minecraft";
    for name in ["game_rules.dat", "weather.dat", "world_gen_settings.dat"] {
        write(&new, &format!("{of_paper}/{name}"), name.as_bytes());
    }
    write(&new, &format!("{of_paper}/raids.dat"), b"stays");
    write(&new, &format!("{of_paper}/world_clocks.dat"), b"day 12");
    write(&new, "world/data/minecraft/world_clocks.dat", b"day 0");
    let auto = worlds_backed_up(&world, "new").await;
    world.change("new", ServerKind::Vanilla).await.unwrap();
    write(&new, "world/data/minecraft/weather.dat", b"since");
    write(&new, "world/data/minecraft/world_clocks.dat", b"day 40");
    let put_back = backups.restore("new", Tab::Auto, &auto, What::World, true);
    put_back.await.unwrap();
    let now = all_in(&new);
    // The clock of the backup, from where Paper kept it: one, and whole.
    let clock = held(&now, "world/data/minecraft/world_clocks.dat");
    assert_eq!(clock.as_deref(), Some(&b"day 12"[..]));
    assert!(!now.contains_key(&format!("{of_paper}/world_clocks.dat")));
    for name in ["game_rules.dat", "weather.dat", "world_gen_settings.dat"] {
        let moved = held(&now, &format!("world/data/minecraft/{name}"));
        assert_eq!(moved.as_deref(), Some(name.as_bytes()), "{name}");
        assert!(!now.contains_key(&format!("{of_paper}/{name}")), "{name}");
    }
    assert!(now.contains_key(&format!("{of_paper}/raids.dat")));
}

#[tokio::test]
async fn worlds_that_the_core_of_now_cannot_take_go_back_only_with_all_of_the_server() {
    let world = World::new();
    world.keep(ServerKind::Vanilla, &NEW);
    let backups = world.backups();
    let only = |refused: &Result<()>, instead: Instead| matches!(refused, Err(Error::WorldOfOtherKind(told)) if *told == instead);

    // The backup has a Nether at both places, so one is in the way of the other.
    let both = world.add("both");
    write(&both, "world/level.dat", &level(Some("1.20.1")));
    write(&both, "world_nether/DIM-1/region/r.0.0.mca", b"of Paper");
    write(&both, "world/DIM-1/region/r.0.0.mca", b"of Vanilla");
    let auto = worlds_backed_up(&world, "both").await;
    let auto_of_both = auto.clone();
    let whole = backups.manual("both", "").await.unwrap().info.id;
    fs::remove_dir_all(both.join("world/DIM-1")).unwrap();
    world.change("both", ServerKind::Vanilla).await.unwrap();
    let before = all_in(&both);
    for (tab, backup) in [(Tab::Auto, &auto), (Tab::Manual, &whole)] {
        let refused = backups
            .restore("both", tab, backup, What::World, true)
            .await;
        // An automatic backup has no "all of the server": the change is
        // taken back first.
        let instead = match tab {
            Tab::Auto => Instead::UndoFirst,
            Tab::Manual => Instead::Whole,
        };
        assert!(only(&refused, instead), "{tab:?}: {refused:?}");
        assert_eq!(differing(&all_in(&both), &before), Vec::<String>::new());
        assert!(!both.join(SCRATCH).exists());
        assert!(!world.place.record("both").exists());
    }

    // A pair of kinds that nobody has tried with a real server.
    let untried = world.add("untried");
    let auto = worlds_backed_up(&world, "untried").await;
    let spigot = |config: &mut ServerConfig| config.kind = ServerKind::Spigot;
    world.place.ctx.store.change("untried", spigot).unwrap();
    let before = all_in(&untried);
    let refused = backups.restore("untried", Tab::Auto, &auto, What::World, true);
    let refused = refused.await;
    // No change of the core can be taken back here.
    assert!(only(&refused, Instead::Export), "{refused:?}");
    assert_eq!(all_in(&untried), before);

    // Nothing to move is nothing to refuse: a world from before 26.1 that
    // has only its overworld lies alike for every kind.
    let plain = world.add("plain");
    fs::remove_dir_all(plain.join("world_nether")).unwrap();
    write(&plain, "world/level.dat", &level(Some("1.20.1")));
    write(&plain, "world/region/r.0.0.mca", b"then");
    let auto = worlds_backed_up(&world, "plain").await;
    world.place.ctx.store.change("plain", spigot).unwrap();
    write(&plain, "world/region/r.0.0.mca", b"since");
    let put_back = backups.restore("plain", Tab::Auto, &auto, What::World, true);
    put_back.await.unwrap();
    let now = all_in(&plain);
    assert_eq!(bytes_of(&now, "world/region/r.0.0.mca").unwrap(), b"then");

    // A way back whose backup is gone is not what helps.
    let undo = backups.undo_of_core("both").expect("there is one");
    fs::remove_file(world.zip("both", &undo.backup)).unwrap();
    let refused = backups.restore("both", Tab::Auto, &auto_of_both, What::World, true);
    let refused = refused.await;
    assert!(only(&refused, Instead::Export), "{refused:?}");

    // All of the server goes back, with the kind it had.
    let put_back = backups.restore("both", Tab::Manual, &whole, What::Whole, true);
    put_back.await.unwrap();
    assert_eq!(world.config("both").kind, ServerKind::Paper);
    let now = all_in(&both);
    let nether = bytes_of(&now, "world_nether/DIM-1/region/r.0.0.mca");
    assert_eq!(nether.as_deref(), Some(&b"of Paper"[..]));
}

#[tokio::test]
async fn a_nether_goes_back_to_paper_by_a_second_change_and_with_worlds_from_between() {
    let world = World::new();
    world.keep(ServerKind::Vanilla, &NEW);
    world.keep(ServerKind::Paper, &NEW);
    let backups = world.backups();
    let dir = world.add("a");
    write(&dir, "world/level.dat", &level(Some("1.20.1")));
    write(&dir, "world_nether/DIM-1/region/r.0.0.mca", b"the nether");
    world.change("a", ServerKind::Vanilla).await.unwrap();
    let auto = worlds_backed_up(&world, "a").await;

    // Back to Paper by another change. Its folder for the Nether is still
    // there, into which Paper takes none by itself: it would begin one anew.
    world.change("a", ServerKind::Paper).await.unwrap();
    let now = all_in(&dir);
    let nether = bytes_of(&now, "world_nether/DIM-1/region/r.0.0.mca");
    assert_eq!(nether.as_deref(), Some(&b"the nether"[..]));
    assert!(!now.contains_key("world/DIM-1"), "{:?}", now.keys());
    // What else Paper has in that folder stays.
    assert_eq!(bytes_of(&now, "world_nether/level.dat").unwrap(), b"nether");
    write(
        &dir,
        "world_nether/DIM-1/region/r.0.0.mca",
        b"of Paper since",
    );

    // The worlds of the backup go where Paper looks, by the same rule, and
    // the Nether that is there does not stay.
    let put_back = backups.restore("a", Tab::Auto, &auto, What::World, true);
    put_back.await.unwrap();
    let now = all_in(&dir);
    let nether = bytes_of(&now, "world_nether/DIM-1/region/r.0.0.mca");
    assert_eq!(
        nether.as_deref(),
        Some(&b"the nether"[..]),
        "{:?}",
        now.keys()
    );
    assert!(!now.contains_key("world/DIM-1"), "{:?}", now.keys());
}

#[tokio::test]
async fn what_is_asked_first_tells_what_a_change_would_do() {
    let world = World::new();
    let dir = world.add("a");
    let backups = world.backups();
    // To the kind it is: nothing to say.
    let same = backups.can_change_core("a", &wish(ServerKind::Paper)).await;
    assert!(
        matches!(&same, CanChange::Yes { concerns, may_exceed: false, .. } if concerns.is_empty()),
        "{same:?}"
    );
    // To one that takes no plugins, of which there is one.
    let other = backups
        .can_change_core("a", &wish(ServerKind::Fabric))
        .await;
    assert!(
        matches!(&other, CanChange::Yes { concerns, .. } if concerns == &[Concern::ContentStops]),
        "{other:?}"
    );
    // To an older version of the game.
    let versions = world
        .place
        .ctx
        .catalog
        .versions(ServerKind::Vanilla, None)
        .items;
    let at = versions
        .iter()
        .position(|version| version.id == GAME)
        .unwrap();
    let older = CoreWish {
        game: versions[at + 1].id.clone(),
        ..wish(ServerKind::Paper)
    };
    let asked = backups.can_change_core("a", &older).await;
    assert!(
        matches!(&asked, CanChange::Yes { concerns, .. } if concerns == &[Concern::OlderVersion]),
        "{asked:?}"
    );
    // The backup would take more than the backups may.
    let plans = &world.place.ctx.plans;
    plans
        .change("a", |plans| {
            plans.backup.limit_gb = Some(1);
            Ok(())
        })
        .unwrap();
    write(&dir, "world/region/r.0.1.mca", &restore::noise(1, 4096));
    let small = Place::open_with(
        &world.root,
        |options: &mut Options| options.gigabyte = 1000,
        Jobs::new(),
    );
    let asked = small
        .backups
        .can_change_core("a", &wish(ServerKind::Paper))
        .await;
    assert!(
        matches!(
            asked,
            CanChange::Yes {
                may_exceed: true,
                ..
            }
        ),
        "{asked:?}"
    );
    // Asking changed nothing.
    assert!(world.listed("a").await.is_empty());
}

#[tokio::test]
async fn undoing_brings_back_the_core_and_the_world() {
    let world = World::new();
    let dir = world.add("a");
    world.note("a", &[("server.jar", b"the old jar")]);
    let note = fs::read(world.note_file("a")).unwrap();
    let before = all_in(&dir);
    let config = world.config("a");
    assert!(world.backups().undo_of_core("a").is_none());

    world.change("a", ServerKind::Purpur).await.unwrap();
    // Played on since, and renamed.
    write(&dir, "world/region/r.0.0.mca", b"played on");
    write(&dir, "world/region/r.0.1.mca", b"new land");
    let renamed = |config: &mut ServerConfig| config.name = "renamed".to_string();
    world.place.ctx.store.change("a", renamed).unwrap();

    let undo = world.backups().undo_of_core("a").expect("there is one");
    assert_eq!((undo.kind, undo.game.as_str()), (ServerKind::Paper, GAME));
    assert!(undo.reachable);
    assert_eq!(undo.backup, world.listed("a").await[0].id);

    world.backups().undo_core("a", &undo, true).await.unwrap();

    let now = all_in(&dir);
    // What the new core brought and the old one did not have stays behind, as
    // every file does that a whole backup does not have. All else is as it was.
    let mut differing = differing(&now, &before);
    differing.retain(|name| !name.starts_with("versions") && !name.starts_with("libraries"));
    assert_eq!(differing, Vec::<String>::new());
    let now = world.config("a");
    assert_eq!(
        ServerConfig {
            name: config.name.clone(),
            ..now.clone()
        },
        config
    );
    // What the user chose since stays, as with any backup that is put back.
    assert_eq!(now.name, "renamed");
    // It is undone once, and the files the app put there are known again.
    assert!(world.backups().undo_of_core("a").is_none());
    assert!(!world.undo_file("a").exists());
    let noted = fs::read(world.note_file("a")).unwrap();
    let read = |bytes: &[u8]| serde_json::from_slice::<CoreList>(bytes).unwrap();
    assert_eq!(read(&noted), read(&note));
    // What was there before it was undone is in a backup too.
    let listed = world.listed("a").await;
    let causes: Vec<&Cause> = listed.iter().map(|one| &one.cause).collect();
    assert_eq!(causes, [&Cause::BeforeRestore, &Cause::BeforeCoreChange]);
}

/// What waits was asked of the files that go with the core.
#[tokio::test]
async fn what_waits_goes_with_the_undo_of_a_core_only_if_that_was_said() {
    let world = World::new();
    let dir = world.add("a");
    world.note("a", &[("server.jar", b"the old jar")]);
    world.change("a", ServerKind::Purpur).await.unwrap();
    let file = world.place.waits("a", "one", "plugin", "plugins/x.jar");
    let undo = world.backups().undo_of_core("a").unwrap();
    let new = fs::read(dir.join("server.jar")).unwrap();

    let refused = world.backups().undo_core("a", &undo, true).await;
    assert!(
        matches!(&refused, Err(Error::ContentWaits(id)) if id == "a"),
        "{refused:?}"
    );
    assert_eq!(fs::read(dir.join("server.jar")).unwrap(), new);
    assert!(file.is_file());

    let leave = Leave {
        may_stop: MayStop::Any,
        gives_up: Some(ChangeId::stand_in("one")),
    };
    world.backups().undo_core("a", &undo, leave).await.unwrap();
    assert_ne!(fs::read(dir.join("server.jar")).unwrap(), new);
    assert!(!file.exists());
    assert_eq!(world.place.ctx.contents.waiting("a"), 0);
}

#[tokio::test]
async fn a_world_that_an_undo_brought_back_is_in_order_again() {
    let world = World::new();
    let dir = world.add_fake("a");
    write(&dir, "world/level.dat", &level(Some(GAME)));
    world.change("a", ServerKind::Purpur).await.unwrap();
    let undo = world.backups().undo_of_core("a").expect("there is one");
    // Whether the list of an automatic backup says that the world may be
    // half written.
    let says = |id: &str| {
        let dir = world.place.ctx.plans.get("a").unwrap().backup.dir.unwrap();
        let list = dir.join("auto").join("lists").join(format!("{id}.json"));
        fs::read_to_string(list)
            .unwrap()
            .contains(r#""unclean":true"#)
    };
    // The run with the new core does not end in order.
    world.run("a").await;
    world.place.supervisor.kill("a").unwrap();
    world.until("a", |state| state.is_off()).await;
    assert!(says(&worlds_backed_up(&world, "a").await));

    // The world of before the change was backed up while the server was off.
    world.backups().undo_core("a", &undo, true).await.unwrap();
    assert!(!says(&worlds_backed_up(&world, "a").await));
}

#[tokio::test]
async fn the_undo_is_gone_with_its_backup_and_waits_for_a_drive() {
    let world = World::new();
    world.add("a");
    world.add("b");
    world.add("c");
    for id in ["a", "b", "c"] {
        world.change(id, ServerKind::Purpur).await.unwrap();
        assert!(world.backups().undo_of_core(id).is_some(), "{id}");
    }

    // The drive of the backups is away: it stays, and says so.
    let plans = &world.place.ctx.plans;
    let home = plans.get("a").unwrap().backup.dir.unwrap();
    let away = home.with_file_name("away");
    fs::rename(&home, &away).unwrap();
    let undo = world.backups().undo_of_core("a").expect("it stays");
    assert!(!undo.reachable);
    assert!(world.undo_file("a").exists());
    assert!(world.backups().undo_core("a", &undo, true).await.is_err());
    assert!(world.undo_file("a").exists());
    fs::rename(&away, &home).unwrap();
    assert!(world.backups().undo_of_core("a").unwrap().reachable);

    // The backup is deleted.
    let backup = world.listed("a").await[0].id.clone();
    world
        .backups()
        .delete("a", Tab::Manual, &backup)
        .await
        .unwrap();
    assert!(world.backups().undo_of_core("a").is_none());
    assert!(!world.undo_file("a").exists());

    // The server is taken from the list, or moved to the Recycle Bin: a folder
    // that is added again under that id is not offered the change of another.
    world.place.ctx.store.forget("b").unwrap();
    assert!(!world.undo_file("b").exists());
    assert!(world.backups().undo_of_core("b").is_none());
}

#[tokio::test]
async fn a_server_of_another_program_or_in_another_job_is_refused() {
    let world = World::new();
    let dir = world.add_fake("a");
    // Another program runs it: the game has the lock of its world.
    write(&dir, "world/level.dat", &level(Some(GAME)));
    write(&dir, "world/session.lock", b"");
    let before = all_in(&dir);
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(dir.join("world/session.lock"))
        .unwrap();
    let asked = world
        .backups()
        .can_change_core("a", &wish(ServerKind::Purpur))
        .await;
    assert!(
        matches!(&asked, CanChange::No(Error::RunsElsewhere(id)) if id == "a"),
        "{asked:?}"
    );
    let refused = world.change("a", ServerKind::Purpur).await;
    assert!(
        matches!(&refused, Err(Error::RunsElsewhere(id)) if id == "a"),
        "{refused:?}"
    );
    drop(lock);
    world.assert_untouched("a", &before);
    assert!(world.listed("a").await.is_empty());

    // Something else is done with it: a backup that goes on.
    let (reached, waiting) = std::sync::mpsc::channel();
    let (go_on, gone_on) = std::sync::mpsc::channel::<()>();
    let gone_on = Mutex::new(gone_on);
    world.on_step(move |step| {
        if step == Step::Copying {
            reached.send(()).unwrap();
            let _ = gone_on.lock().unwrap().recv();
        }
    });
    let backups = world.backups().clone();
    let backing_up = tokio::spawn(async move { backups.manual("a", "").await });
    tokio::task::spawn_blocking(move || waiting.recv().unwrap())
        .await
        .unwrap();
    let asked = world
        .backups()
        .can_change_core("a", &wish(ServerKind::Purpur))
        .await;
    assert!(
        matches!(&asked, CanChange::No(Error::Changing(id)) if id == "a"),
        "{asked:?}"
    );
    let refused = world.change("a", ServerKind::Purpur).await;
    assert!(
        matches!(&refused, Err(Error::Changing(id)) if id == "a"),
        "{refused:?}"
    );
    go_on.send(()).unwrap();
    backing_up.await.unwrap().unwrap();
    world.on_step(|_| {});
    assert_eq!(world.config("a").kind, ServerKind::Paper);

    // A server that is not there is not one either.
    let asked = world
        .backups()
        .can_change_core("none", &wish(ServerKind::Purpur))
        .await;
    assert!(
        matches!(asked, CanChange::No(Error::UnknownServer(_))),
        "{asked:?}"
    );
}

#[tokio::test]
async fn a_server_whose_start_file_no_backup_would_hold_is_not_changed() {
    let no_way_back = |refused: &Error, at: &str| matches!(refused, Error::CoreChangeRefused(Why::NoWayBack(file)) if file == at);
    // The jar is gone: the backup of before the change could not bring back
    // a server that starts, so the change could not be taken back.
    let world = World::new();
    let dir = world.add("gone");
    fs::remove_file(dir.join("server.jar")).unwrap();
    // It is started through a link in its folder, which no backup follows.
    let linked = world.add("linked");
    let elsewhere = tempfile::tempdir().unwrap();
    write(elsewhere.path(), "server.jar", b"the old jar");
    junction(&linked.join("bin"), elsewhere.path());
    let through = |config: &mut ServerConfig| {
        config.launch = LaunchSpec::Jar {
            file: "bin/server.jar".to_string(),
        }
    };
    world.place.ctx.store.change("linked", through).unwrap();

    for (id, at) in [("gone", "server.jar"), ("linked", "bin/server.jar")] {
        let before = all_in(&world.place.dir(id));
        let backups = world.backups();
        let asked = backups.can_change_core(id, &wish(ServerKind::Purpur)).await;
        assert!(
            matches!(&asked, CanChange::No(error) if no_way_back(error, at)),
            "{id}: {asked:?}"
        );
        let seen = mcsm_core::core_change::Seen::stand_in(0);
        let refused = backups.change_core(id, wish(ServerKind::Purpur), seen, true);
        let refused = refused.await.unwrap_err();
        assert!(
            no_way_back(&refused, at) || matches!(refused, Error::Changing(_)),
            "{id}: {refused:?}"
        );
        assert_eq!(
            differing(&all_in(&world.place.dir(id)), &before),
            Vec::<String>::new()
        );
        assert!(
            world.listed(id).await.is_empty(),
            "nothing was backed up for it"
        );
    }
}

#[tokio::test]
async fn a_folder_where_a_file_of_the_new_core_comes_refuses_the_change() {
    let world = World::new();
    // The world itself has the name of the file that starts the new core.
    let dir = world.add("a");
    fs::remove_file(dir.join("server.jar")).unwrap();
    write(&dir, "custom.jar", b"the user's own jar");
    let launch = |config: &mut ServerConfig| {
        config.launch = LaunchSpec::Jar {
            file: "custom.jar".to_string(),
        };
    };
    world.place.ctx.store.change("a", launch).unwrap();
    write(&dir, "server.properties", b"level-name=server.jar\n");
    write(&dir, "server.jar/level.dat", &level(Some(GAME)));
    write(&dir, "server.jar/region/r.0.0.mca", b"the world");
    let before = all_in(&dir);

    let refused = world.change("a", ServerKind::Purpur).await;

    assert!(
        matches!(&refused, Err(Error::CoreChangeRefused(Why::FolderInTheWay(at))) if at == "server.jar"),
        "{refused:?}"
    );
    world.assert_untouched("a", &before);
    // It was neither stopped nor backed up for it.
    assert!(world.listed("a").await.is_empty());

    // A folder of the user's that appears after that was looked at, when the
    // server is backed up already.
    let dir = world.add("b");
    let before = all_in(&dir);
    let made = dir.clone();
    world.on_step(move |step| {
        if step == Step::Copied {
            fs::create_dir_all(made.join("libraries/lib.jar")).unwrap();
            fs::write(made.join("libraries/lib.jar/notes.txt"), "mine").unwrap();
        }
    });
    let refused = world.change("b", ServerKind::Purpur).await;
    assert!(
        matches!(&refused, Err(Error::CoreChangeRefused(Why::FolderInTheWay(at))) if at == "libraries/lib.jar"),
        "{refused:?}"
    );
    assert_eq!(
        fs::read(dir.join("libraries/lib.jar/notes.txt")).unwrap(),
        b"mine"
    );
    fs::remove_dir_all(dir.join("libraries")).unwrap();
    world.assert_untouched("b", &before);
    assert_eq!(world.config("b").kind, ServerKind::Paper);
}

#[tokio::test]
async fn what_came_is_read_once_more_where_it_lies_before_the_change_is_done() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "libraries/lib.jar", b"the user's own");
    let before = all_in(&dir);
    let config = world.config("a");
    // While the first thing goes aside, something writes to a file that was
    // read back before: one in a folder that comes as a whole, as long as
    // before.
    let staged = dir.join(SCRATCH).join("new/versions/26.4.1/game.jar");
    let mut written = false;
    world.on_step(move |step| {
        if step == Step::Moving && !written {
            written = true;
            fs::write(&staged, b"the gamE").unwrap();
        }
    });

    let failed = world.change("a", ServerKind::Purpur).await;

    assert!(
        matches!(&failed, Err(Error::HashMismatch { file }) if file == "versions/26.4.1/game.jar"),
        "{failed:?}"
    );
    // All of it was taken back, and the server starts as it was. What was
    // written to since it was read is not deleted with the rest, as nobody
    // knows whose that is: the folder it came in is kept beside.
    let mut expected = before.clone();
    let now = all_in(&dir);
    let kept = "versions.edited/26.4.1/game.jar";
    for kept in ["versions.edited", "versions.edited/26.4.1", kept] {
        expected.insert(kept.to_string(), now[kept].clone());
    }
    assert_eq!(now[kept].as_ref().unwrap().0, b"the gamE");
    world.assert_untouched("a", &expected);
    assert_eq!(world.config("a"), config);
    assert!(!mcsm_core_unfinished(&world, "a"));
    assert!(!dir.join(SCRATCH).exists());
    assert!(!world.pending_file("a").exists());
}

#[tokio::test]
async fn a_server_that_another_program_starts_while_it_is_changed_keeps_its_core() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/session.lock", b"");
    let before = all_in(&dir);
    // Right after it was backed up, when it was off: the game of another
    // program takes the lock of its world.
    let lock = dir.join("world/session.lock");
    let held = Arc::new(Mutex::new(None));
    let keeps = held.clone();
    world.on_step(move |step| {
        if step == Step::Copied {
            let taken = OpenOptions::new().read(true).share_mode(0).open(&lock);
            *keeps.lock().unwrap() = Some(taken.unwrap());
        }
    });

    let refused = world.change("a", ServerKind::Purpur).await;

    assert!(
        matches!(&refused, Err(Error::RunsElsewhere(id)) if id == "a"),
        "{refused:?}"
    );
    drop(held.lock().unwrap().take());
    world.assert_untouched("a", &before);
    assert_eq!(world.config("a").kind, ServerKind::Paper);
}

#[tokio::test]
async fn the_undo_takes_only_the_backup_that_was_made_for_it() {
    let world = World::new();
    let dir = world.add("a");
    world.change("a", ServerKind::Purpur).await.unwrap();
    let undo = world.backups().undo_of_core("a").expect("there is one");
    let zip = world.zip("a", &undo.backup);

    // Another program has it open just now: nobody knows whether it is the
    // one, and what is written down stays.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&zip)
        .unwrap();
    let now = world.backups().undo_of_core("a").expect("it stays");
    assert!(!now.reachable);
    assert!(world.undo_file("a").exists());
    drop(held);
    assert!(world.backups().undo_of_core("a").unwrap().reachable);

    // Another backup of this server lies under its name.
    write(&dir, "world/region/r.0.0.mca", b"played on");
    let other = world.backups().manual("a", "").await.unwrap();
    fs::remove_file(&zip).unwrap();
    fs::rename(world.zip("a", &other.info.id), &zip).unwrap();
    let before = all_in(&dir);

    let refused = world.backups().undo_core("a", &undo, true).await;

    assert!(
        matches!(&refused, Err(Error::UnknownBackup(_))),
        "{refused:?}"
    );
    // Nothing was put back, and nothing was backed up for it.
    assert_eq!(differing(&all_in(&dir), &before), Vec::<String>::new());
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    assert_eq!(world.listed("a").await.len(), 1);
    // The one that was made for it is gone for sure, and so is the way back.
    assert!(world.backups().undo_of_core("a").is_none());
    assert!(!world.undo_file("a").exists());
}

#[tokio::test]
async fn an_undo_that_was_agreed_to_before_another_change_is_refused() {
    let world = World::new();
    world.add("a");
    world.keep(ServerKind::Vanilla, &NEW);
    world.change("a", ServerKind::Purpur).await.unwrap();
    let first = world.backups().undo_of_core("a").expect("there is one");

    // The next change is at its first file.
    let (waiting, go_on) = world.pause_at(Step::Swapping);
    let backups = world.backups().clone();
    let changing = tokio::spawn(async move { change_of(backups, "a", ServerKind::Vanilla).await });
    tokio::task::spawn_blocking(move || waiting.recv().unwrap())
        .await
        .unwrap();
    // Looking at what can be taken back takes nothing away that the change
    // has written down.
    assert!(world.pending_file("a").exists());
    // Nor is anything offered while nobody knows what the change comes to.
    assert_eq!(world.backups().undo_of_core("a"), None);
    assert!(world.pending_file("a").exists());
    // What the user agreed to waits for its turn.
    let (backups, agreed) = (world.backups().clone(), first.clone());
    let undoing = tokio::spawn(async move { backups.undo_core("a", &agreed, true).await });
    tokio::time::sleep(WHILE).await;
    assert!(!undoing.is_finished());

    go_on.send(()).unwrap();
    changing.await.unwrap().unwrap();
    let refused = undoing.await.unwrap();
    assert!(
        matches!(&refused, Err(Error::Changing(id)) if id == "a"),
        "{refused:?}"
    );
    // The server is what the second change made it, and that is what can be
    // taken back.
    assert_eq!(world.config("a").kind, ServerKind::Vanilla);
    let second = world.backups().undo_of_core("a").expect("there is one");
    assert_eq!(second.kind, ServerKind::Purpur);
    assert_ne!(second.backup, first.backup);
    assert_eq!(world.listed("a").await.len(), 2);
    world.backups().undo_core("a", &second, true).await.unwrap();
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    assert!(world.backups().undo_of_core("a").is_none());
}

#[tokio::test]
async fn a_change_that_was_asked_of_a_server_that_is_another_by_now_is_refused() {
    let world = World::new();
    let dir = world.add("a");
    world.keep(ServerKind::Vanilla, &NEW);
    world.change("a", ServerKind::Purpur).await.unwrap();
    let undo = world.backups().undo_of_core("a").expect("there is one");

    // Asked for while it is Purpur, and waiting for the publisher.
    *world.offer.0.lock().unwrap() = Mode::Hangs;
    let backups = world.backups().clone();
    let changing = tokio::spawn(async move { change_of(backups, "a", ServerKind::Vanilla).await });
    world.until_stage(Stage::Fetching).await;
    // Meanwhile the change before it is taken back.
    world.backups().undo_core("a", &undo, true).await.unwrap();
    assert_eq!(world.config("a").kind, ServerKind::Paper);
    let before = all_in(&dir);
    *world.offer.0.lock().unwrap() = Mode::Answers;

    let refused = changing.await.unwrap();

    assert!(
        matches!(&refused, Err(Error::Changing(id)) if id == "a"),
        "{refused:?}"
    );
    world.assert_untouched("a", &before);
    assert_eq!(world.config("a").kind, ServerKind::Paper);
}

#[tokio::test]
async fn kinds_that_were_never_tried_are_refused_for_a_server_without_a_world_too() {
    let world = World::new();
    // It was never started: there is no world yet.
    let dir = world.add_fake("a");
    world.keep(ServerKind::Spigot, &[("server.jar", b"")]);
    world.keep(ServerKind::Vanilla, &[("server.jar", b"")]);
    let before = all_in(&dir);

    let asked = world
        .backups()
        .can_change_core("a", &wish(ServerKind::Spigot))
        .await;
    assert!(
        matches!(
            &asked,
            CanChange::No(Error::CoreChangeRefused(Why::NotTried))
        ),
        "{asked:?}"
    );
    let refused = world.change("a", ServerKind::Spigot).await;
    assert!(
        matches!(&refused, Err(Error::CoreChangeRefused(Why::NotTried))),
        "{refused:?}"
    );
    world.assert_untouched("a", &before);

    // Between kinds that were tried it may change, with no world in the way.
    world.change("a", ServerKind::Vanilla).await.unwrap();
    assert_eq!(world.config("a").kind, ServerKind::Vanilla);
}

#[tokio::test]
async fn only_the_run_that_a_change_stopped_counts_as_stopped_for_it() {
    let world = World::new();
    let dir = world.add_fake_with("a", "--stop-when go");
    let run_of = || world.place.supervisor.state("a").borrow().run.unwrap();
    let backups = world.backups().clone();

    // The user stops it while the new core is fetched: that is none of the
    // change's, and the server is backed up for its stop as ever.
    world.run("a").await;
    let run = run_of();
    *world.offer.0.lock().unwrap() = Mode::Hangs;
    let changes = backups.clone();
    let changing = tokio::spawn(async move { change_of(changes, "a", ServerKind::Purpur).await });
    let job = world.until_stage(Stage::Fetching).await;
    fs::write(dir.join("go"), "").unwrap();
    world.place.supervisor.stop("a").await.unwrap();
    world.until("a", |state| *state == RunState::Stopped).await;
    backups.cancel(job);
    let cancelled = changing.await.unwrap();
    assert!(matches!(cancelled, Err(Error::Cancelled)), "{cancelled:?}");
    assert!(!backups.is_own_stop("a", run));
    *world.offer.0.lock().unwrap() = Mode::Answers;
    fs::remove_file(dir.join("go")).unwrap();

    // The change stops it and fails before it has backed it up: the backup
    // for its stop is still owed.
    world.run("a").await;
    let run = run_of();
    let changes = backups.clone();
    let changing = tokio::spawn(async move { change_of(changes, "a", ServerKind::Purpur).await });
    world.until_stage(Stage::Stopping).await;
    *world.free.lock().unwrap() = Some(1000);
    fs::write(dir.join("go"), "").unwrap();
    let failed = changing.await.unwrap();
    assert!(matches!(failed, Err(Error::NoRoom { .. })), "{failed:?}");
    assert_eq!(world.state("a"), RunState::Stopped);
    assert!(backups.is_own_stop("a", run));
    assert!(!backups.own_stop_over("a", run).await);
    *world.free.lock().unwrap() = Some(1 << 40);

    // The change stops it and backs all of it up.
    world.run("a").await;
    let run = run_of();
    world.change("a", ServerKind::Purpur).await.unwrap();
    assert!(backups.is_own_stop("a", run));
    assert!(backups.own_stop_over("a", run).await);
    // Not any other run.
    assert!(!backups.is_own_stop("a", run + 1));
}

/// Has the first job that comes to `step` wait there until what this gives is
/// sent to or dropped, and tells when it is there.
fn held_at(world: &World, step: Step) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (tell, reached) = mpsc::channel();
    let (open, opened) = mpsc::channel::<()>();
    let mut once = Some((tell, opened));
    world.on_step(move |at| {
        if at == step
            && let Some((tell, opened)) = once.take()
        {
            tell.send(()).unwrap();
            let _ = opened.recv();
        }
    });
    (reached, open)
}

async fn until_reached(reached: &mpsc::Receiver<()>) {
    let start = Instant::now();
    while reached.try_recv().is_err() {
        assert!(start.elapsed() < PATIENCE, "it does not come there");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn begin_copy(world: &World, from: &str) -> u64 {
    let request = CopyRequest {
        from: from.to_string(),
        name: "a copy".to_string(),
        pick: CopyPick::default(),
        eula_accepted: true,
        parent_dir: None,
    };
    let ctx = world.place.ctx.clone();
    ctx.jobs
        .start_copy(ctx.clone(), world.backups().clone(), request)
}

/// How a copy ended.
async fn copied(world: &World, job: u64) -> JobState {
    let mut jobs = world.place.ctx.jobs.watch();
    let of = |jobs: &[JobView]| jobs.iter().find(|one| one.id == job).cloned().unwrap();
    let over = jobs.wait_for(|jobs| !matches!(of(jobs).state, JobState::Active));
    let jobs = tokio::time::timeout(PATIENCE, over).await;
    of(&jobs.expect("the copy does not end").unwrap()).state
}

#[tokio::test]
async fn a_server_that_is_copied_gets_no_other_core_and_not_its_old_one() {
    let world = World::new();
    let dir = world.add("a");
    world.change("a", ServerKind::Purpur).await.unwrap();
    let undo = world.backups().undo_of_core("a").unwrap();
    world.keep(ServerKind::Vanilla, &NEW);
    let before = all_in(&dir);

    let (reached, open) = held_at(&world, Step::Copying);
    let job = begin_copy(&world, "a");
    until_reached(&reached).await;

    // Neither is waited for, nor done once the copy is over.
    let vanilla = wish(ServerKind::Vanilla);
    let asked = world.backups().can_change_core("a", &vanilla).await;
    let is_refused = matches!(&asked, CanChange::No(Error::Changing(id)) if id == "a");
    assert!(is_refused, "{asked:?}");
    let refused = world.change("a", ServerKind::Vanilla).await;
    assert!(matches!(&refused, Err(Error::Changing(_))), "{refused:?}");
    let refused = world.backups().undo_core("a", &undo, true).await;
    assert!(matches!(&refused, Err(Error::Changing(_))), "{refused:?}");
    assert_eq!(differing(&all_in(&dir), &before), Vec::<String>::new());

    drop(open);
    let ended = copied(&world, job).await;
    assert!(matches!(ended, JobState::Done), "{ended:?}");
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    // What could be taken back still can be.
    assert_eq!(world.backups().undo_of_core("a"), Some(undo.clone()));
    world.backups().undo_core("a", &undo, true).await.unwrap();
    assert_eq!(world.config("a").kind, ServerKind::Paper);
}

#[tokio::test]
async fn a_copy_settles_what_is_noted_of_the_core_before_it_reads_it() {
    let world = World::new();
    world.add("a");
    world.note("a", &[("server.jar", b"the old jar")]);
    world.change("a", ServerKind::Purpur).await.unwrap();
    let undo = world.backups().undo_of_core("a").expect("there is one");
    // The change is taken back while something keeps its notes from being
    // settled.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(world.undo_file("a"))
        .unwrap();
    world.backups().undo_core("a", &undo, true).await.unwrap();
    assert!(world.pending_file("a").exists());
    drop(held);

    let job = begin_copy(&world, "a");
    let ended = copied(&world, job).await;
    assert!(matches!(ended, JobState::Done), "{ended:?}");
    // Nothing is left to settle, so what it read is the note as it stays.
    assert!(!world.pending_file("a").exists());
    assert!(!world.undo_file("a").exists());
}

#[tokio::test]
async fn a_server_whose_core_is_changed_is_not_copied() {
    let world = World::new();
    world.add("a");
    let listed = || world.place.ctx.store.servers().len();
    let refused_at_once = |job: JobState| match job {
        JobState::Failed(error) => assert!(matches!(&*error, Error::Changing(_)), "{error:?}"),
        state => panic!("it ended as {state:?}"),
    };

    // While the core is fetched, when nothing of the server is held yet.
    *world.offer.0.lock().unwrap() = Mode::Hangs;
    let changes = world.backups().clone();
    let changing = tokio::spawn(async move { change_of(changes, "a", ServerKind::Purpur).await });
    let job = world.until_stage(Stage::Fetching).await;
    refused_at_once(copied(&world, begin_copy(&world, "a")).await);
    world.backups().cancel(job);
    let cancelled = changing.await.unwrap();
    assert!(matches!(cancelled, Err(Error::Cancelled)), "{cancelled:?}");
    *world.offer.0.lock().unwrap() = Mode::Answers;

    // And while it is backed up for the change.
    let (reached, open) = held_at(&world, Step::Copying);
    let changes = world.backups().clone();
    let changing = tokio::spawn(async move { change_of(changes, "a", ServerKind::Purpur).await });
    until_reached(&reached).await;
    refused_at_once(copied(&world, begin_copy(&world, "a")).await);
    assert_eq!(listed(), 1);
    drop(open);
    changing.await.unwrap().unwrap();

    // Once it has its core it is copied as it is then.
    let ended = copied(&world, begin_copy(&world, "a")).await;
    assert!(matches!(ended, JobState::Done), "{ended:?}");
    assert_eq!(listed(), 2);
}

#[tokio::test]
async fn a_server_is_started_while_the_core_is_fetched_and_stopped_only_if_that_was_said() {
    let world = World::new();
    let dir = world.add_fake("a");
    let backups = world.backups().clone();
    let asked = backups
        .can_change_core("a", &wish(ServerKind::Purpur))
        .await;
    let CanChange::Yes { seen, .. } = asked else {
        panic!("{asked:?}");
    };
    let before = all_in(&dir);

    // It was off when the user agreed. While the core is got, which can take
    // long, nothing of the server is held: whoever starts it does not wait.
    *world.offer.0.lock().unwrap() = Mode::Hangs;
    let (changes, agreed) = (backups.clone(), seen.clone());
    let changing = tokio::spawn(async move {
        let purpur = wish(ServerKind::Purpur);
        changes.change_core("a", purpur, agreed, false).await
    });
    world.until_stage(Stage::Fetching).await;
    let free = tokio::time::timeout(Duration::from_secs(2), backups.until_free("a"));
    assert!(free.await.is_ok(), "a start waits for the fetch");
    world.run("a").await;

    // The button that was pressed did not say that it is stopped.
    *world.offer.0.lock().unwrap() = Mode::Answers;
    let refused = changing.await.unwrap();
    assert!(
        matches!(&refused, Err(Error::AlreadyRunning(id)) if id == "a"),
        "{refused:?}"
    );
    assert!(matches!(world.state("a"), RunState::Running { .. }));
    assert_eq!(world.config("a").kind, ServerKind::Paper);
    let now = all_in(&dir);
    let server_files = |all: &Snapshot| only(all, &["server.jar", "eula.txt"]);
    assert_eq!(server_files(&now), server_files(&before));
    assert!(backups.undo_of_core("a").is_none());

    // One that did stops it, and it is not started afterwards.
    let asked = backups
        .can_change_core("a", &wish(ServerKind::Purpur))
        .await;
    let CanChange::Yes { seen, .. } = asked else {
        panic!("{asked:?}");
    };
    let purpur = wish(ServerKind::Purpur);
    backups.change_core("a", purpur, seen, true).await.unwrap();
    assert_eq!(world.state("a"), RunState::Stopped);
    assert_eq!(world.config("a").kind, ServerKind::Purpur);

    // From the stop on it is held, as it was.
    let undo = backups.undo_of_core("a").unwrap();
    world.run("a").await;
    let refused = backups.undo_core("a", &undo, false).await;
    assert!(
        matches!(&refused, Err(Error::AlreadyRunning(_))),
        "{refused:?}"
    );
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    backups.undo_core("a", &undo, true).await.unwrap();
    assert_eq!(world.state("a"), RunState::Stopped);
    assert_eq!(world.config("a").kind, ServerKind::Paper);
}

#[tokio::test]
async fn only_the_run_that_was_shown_is_stopped_for_another_core() {
    let world = World::new();
    world.add_fake("a");
    let backups = world.backups().clone();
    let state = world.place.supervisor.state("a");
    let run_now = || state.borrow().run;
    let seen_now = async || {
        let purpur = wish(ServerKind::Purpur);
        match backups.can_change_core("a", &purpur).await {
            CanChange::Yes { seen, .. } => seen,
            no => panic!("{no:?}"),
        }
    };

    // The user was asked about this run. While the core is got it ends and
    // the server is started again, with whoever is on it then.
    world.run("a").await;
    let shown = MayStop::Run(run_now().unwrap());
    let seen = seen_now().await;
    *world.offer.0.lock().unwrap() = Mode::Hangs;
    let changes = backups.clone();
    let changing = tokio::spawn(async move {
        let purpur = wish(ServerKind::Purpur);
        changes.change_core("a", purpur, seen, shown).await
    });
    world.until_stage(Stage::Fetching).await;
    world.place.supervisor.stop("a").await.unwrap();
    world.run("a").await;
    let later = run_now();
    *world.offer.0.lock().unwrap() = Mode::Answers;
    let refused = changing.await.unwrap();
    assert!(
        matches!(&refused, Err(Error::RunSince(id)) if id == "a"),
        "{refused:?}"
    );
    assert!(matches!(world.state("a"), RunState::Running { .. }));
    assert_eq!(run_now(), later, "it goes on as it was");
    assert!(!backups.was_stopped_for_core("a"));
    assert_eq!(world.config("a").kind, ServerKind::Paper);

    // Asked about that one it is stopped.
    let seen = seen_now().await;
    let shown = MayStop::Run(later.unwrap());
    let purpur = wish(ServerKind::Purpur);
    backups.change_core("a", purpur, seen, shown).await.unwrap();
    assert!(backups.was_stopped_for_core("a"));
    assert_eq!(world.state("a"), RunState::Stopped);
    assert_eq!(world.config("a").kind, ServerKind::Purpur);

    // The way back asks the same.
    let undo = backups.undo_of_core("a").unwrap();
    world.run("a").await;
    let refused = backups.undo_core("a", &undo, shown).await;
    assert!(matches!(&refused, Err(Error::RunSince(_))), "{refused:?}");
    assert!(matches!(world.state("a"), RunState::Running { .. }));
    let shown = MayStop::Run(run_now().unwrap());
    backups.undo_core("a", &undo, shown).await.unwrap();
    assert_eq!(world.state("a"), RunState::Stopped);
    assert_eq!(world.config("a").kind, ServerKind::Paper);
}

#[tokio::test]
async fn arguments_for_java_that_the_user_wrote_stay() {
    let world = World::new();
    let comes: [(&str, &[u8]); 2] = [
        ("server.jar", b"the new jar"),
        ("user_jvm_args.txt", b"# as it comes\n"),
    ];
    let came: [(&str, &[u8]); 2] = [
        ("server.jar", b"the old jar"),
        ("user_jvm_args.txt", b"# as it came\n"),
    ];
    let args = |dir: &Path| fs::read(dir.join("user_jvm_args.txt")).unwrap();

    // Changed since the app put it there.
    let dir = world.add("a");
    world.place.ctx.cores.empty().unwrap();
    world.keep(ServerKind::Purpur, &comes);
    write(&dir, "user_jvm_args.txt", b"-Xmx6G\n");
    world.note("a", &came);
    let before = all_in(&dir);
    world.change("a", ServerKind::Purpur).await.unwrap();
    let now = all_in(&dir);
    assert_eq!(
        now.get("user_jvm_args.txt"),
        before.get("user_jvm_args.txt")
    );
    assert_eq!(
        bytes_of(&now, "server.jar").as_deref(),
        Some(&b"the new jar"[..])
    );
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    assert!(!dir.join(SCRATCH).exists());

    // As the app put it there: the one of the new core takes its place.
    let dir = world.add("b");
    write(&dir, "user_jvm_args.txt", b"# as it came\n");
    world.note("b", &came);
    world.change("b", ServerKind::Purpur).await.unwrap();
    assert_eq!(args(&dir), b"# as it comes\n");

    // Where the app noted nothing, nobody knows whose it is: it stays.
    let dir = world.add("c");
    write(&dir, "user_jvm_args.txt", b"-Xmx6G\n");
    world.change("c", ServerKind::Purpur).await.unwrap();
    assert_eq!(args(&dir), b"-Xmx6G\n");

    // The new core has none: what the user changed stays where it is, as
    // every changed file of an old core does.
    world.place.ctx.cores.empty().unwrap();
    world.keep(ServerKind::Purpur, &[("server.jar", b"the new jar")]);
    let dir = world.add("d");
    write(&dir, "user_jvm_args.txt", b"-Xmx6G\n");
    world.note("d", &came);
    world.change("d", ServerKind::Purpur).await.unwrap();
    assert_eq!(args(&dir), b"-Xmx6G\n");
    assert_eq!(world.config("d").kind, ServerKind::Purpur);
}

/// What Forge and NeoForge are started from.
fn arg_files(version: &str) -> LaunchSpec {
    LaunchSpec::ArgFiles {
        files: vec![
            "user_jvm_args.txt".to_string(),
            format!("libraries/{version}/win_args.txt"),
        ],
    }
}

/// A server that is started from argument files, with arguments of the
/// user's own, and the files the app is said to have put there.
fn with_arg_files(world: &World, id: &str, note: bool) -> PathBuf {
    let dir = world.add(id);
    fs::remove_file(dir.join("server.jar")).unwrap();
    write(&dir, "libraries/1/win_args.txt", b"the old arguments");
    write(&dir, "user_jvm_args.txt", b"-Xmx6G\n");
    let launch = |config: &mut ServerConfig| config.launch = arg_files("1");
    world.place.ctx.store.change(id, launch).unwrap();
    if note {
        world.note(
            id,
            &[
                ("libraries/1/win_args.txt", b"the old arguments"),
                ("user_jvm_args.txt", b"# as it came\n"),
            ],
        );
    }
    dir
}

/// Fails unless all that the server is started from is in its folder.
#[track_caller]
fn assert_starts(world: &World, id: &str) {
    let files = match world.config(id).launch {
        LaunchSpec::Jar { file } => vec![file],
        LaunchSpec::ArgFiles { files } => files,
    };
    for file in files {
        assert!(world.place.dir(id).join(&file).is_file(), "{file} is gone");
    }
}

#[tokio::test]
async fn the_users_arguments_stay_where_both_cores_are_started_from_them() {
    let world = World::new();
    let comes: [(&str, &[u8]); 2] = [
        ("libraries/2/win_args.txt", b"the new arguments"),
        ("user_jvm_args.txt", b"# as it comes\n"),
    ];
    world.place.ctx.cores.empty().unwrap();
    world.keep_started(ServerKind::Purpur, &comes, arg_files("2"));

    for (id, note) in [("noted", true), ("unnoted", false)] {
        let dir = with_arg_files(&world, id, note);
        let before = all_in(&dir);
        world.change(id, ServerKind::Purpur).await.unwrap();
        let now = all_in(&dir);
        // The user's own, with the time it had: neither replaced nor gone
        // with the old core that was started from it.
        assert_eq!(
            now.get("user_jvm_args.txt"),
            before.get("user_jvm_args.txt"),
            "{id}"
        );
        assert_eq!(world.config(id).launch, arg_files("2"), "{id}");
        assert_starts(&world, id);
        // The other file of the old launch has served.
        assert!(!dir.join("libraries/1/win_args.txt").exists(), "{id}");
        assert!(!dir.join(SCRATCH).exists(), "{id}");
    }

    // To a core without such a file it goes with the old core, as all that
    // one was started from: it is in the backup.
    world.place.ctx.cores.empty().unwrap();
    world.keep(ServerKind::Purpur, &[("server.jar", b"the new jar")]);
    for (id, note) in [("plain", true), ("bare", false)] {
        let dir = with_arg_files(&world, id, note);
        world.change(id, ServerKind::Purpur).await.unwrap();
        assert!(!dir.join("user_jvm_args.txt").exists(), "{id}");
        assert_starts(&world, id);
        let backup = world.listed(id).await[0].id.clone();
        let held = world.held(id, &backup, "user_jvm_args.txt");
        assert_eq!(held.as_deref(), Some(&b"-Xmx6G\n"[..]), "{id}");
    }
}

#[tokio::test]
async fn an_undo_that_cannot_be_struck_off_is_not_offered_again() {
    let world = World::new();
    world.add("a");
    world.change("a", ServerKind::Purpur).await.unwrap();
    let undo = world.backups().undo_of_core("a").expect("there is one");
    // Something keeps the note of it from being removed.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(world.undo_file("a"))
        .unwrap();

    // The core is back all the same.
    world.backups().undo_core("a", &undo, true).await.unwrap();
    assert_eq!(world.config("a").kind, ServerKind::Paper);

    // What is left says that it is not struck off yet: it is not offered,
    // not taken back once more, and no other change begins.
    assert!(world.undo_file("a").exists());
    assert!(world.pending_file("a").exists());
    assert_eq!(world.backups().undo_of_core("a"), None);
    let again = world.backups().undo_core("a", &undo, true).await;
    assert!(
        matches!(&again, Err(Error::CoreUnsettled(id)) if id == "a"),
        "{again:?}"
    );
    let asked = world
        .backups()
        .can_change_core("a", &wish(ServerKind::Purpur))
        .await;
    assert!(
        matches!(&asked, CanChange::No(Error::CoreUnsettled(id)) if id == "a"),
        "{asked:?}"
    );
    assert_eq!(
        world.listed("a").await.len(),
        2,
        "nothing was backed up for it"
    );
    // A backup that is put back waits for none of this. So that no way back
    // is offered afterwards that nobody can vouch for, it goes for good.
    let backup = world.listed("a").await[0].id.clone();
    let whole = mcsm_core::backup::What::Whole;
    world
        .backups()
        .restore("a", Tab::Manual, &backup, whole, true)
        .await
        .unwrap();
    assert_eq!(world.backups().undo_of_core("a"), None);

    // What could not be removed then goes with the next job, or at the
    // next start.
    drop(held);
    world.backups().manual("a", "").await.unwrap();
    assert!(!world.undo_file("a").exists());
    assert!(!world.pending_file("a").exists());
    assert_eq!(world.backups().undo_of_core("a"), None);
    let kind = match world.config("a").kind {
        ServerKind::Purpur => ServerKind::Paper,
        _ => ServerKind::Purpur,
    };
    world.keep(ServerKind::Paper, &NEW);
    world.change("a", kind).await.unwrap();
    assert!(world.backups().undo_of_core("a").is_some());
}

#[tokio::test]
async fn notes_that_nothing_can_read_any_more_go_and_hold_up_nothing() {
    let world = World::new();
    world.keep(ServerKind::Vanilla, &NEW);
    let outcome = |id: &str| {
        let records = world.place.record(id);
        records.with_extension("core")
    };

    // What is pending is no note of this app's any more.
    world.add("a");
    world.change("a", ServerKind::Purpur).await.unwrap();
    assert!(world.backups().undo_of_core("a").is_some());
    fs::write(world.pending_file("a"), b"{\"schema\": 1, \"half\"").unwrap();
    // Nobody knows what it was of: nothing is offered by what is there.
    assert_eq!(world.backups().undo_of_core("a"), None);
    // And the next change goes on, with both of them gone.
    world.change("a", ServerKind::Vanilla).await.unwrap();
    let undo = world.backups().undo_of_core("a").expect("of this change");
    assert_eq!(undo.kind, ServerKind::Purpur);
    assert!(!world.pending_file("a").exists());

    // What came of the last exchange says what nothing writes.
    world.add("b");
    world.change("b", ServerKind::Purpur).await.unwrap();
    fs::copy(world.undo_file("b"), world.pending_file("b")).unwrap();
    fs::write(outcome("b"), b"half").unwrap();
    world.backups().manual("b", "").await.unwrap();
    assert!(!world.undo_file("b").exists(), "both go together");
    assert!(!world.pending_file("b").exists());
    assert!(!outcome("b").exists());
    assert_eq!(world.backups().undo_of_core("b"), None);
    world.change("b", ServerKind::Vanilla).await.unwrap();
    assert!(world.backups().undo_of_core("b").is_some());
}

#[tokio::test]
async fn a_backup_is_put_back_past_notes_that_cannot_be_read_just_now() {
    let world = World::new();
    let dir = world.add_fake_with("a", "--world");
    world.change("a", ServerKind::Purpur).await.unwrap();
    let backup = world.listed("a").await[0].id.clone();
    // Something is pending, and cannot be read just now.
    fs::copy(world.undo_file("a"), world.pending_file("a")).unwrap();
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(world.pending_file("a"))
        .unwrap();
    world.run("a").await;

    let whole = mcsm_core::backup::What::Whole;
    world
        .backups()
        .restore("a", Tab::Manual, &backup, whole, true)
        .await
        .unwrap();

    assert_eq!(world.config("a").kind, ServerKind::Paper);
    assert_eq!(world.state("a"), RunState::Stopped);
    assert!(dir.join("server.jar").is_file());
    // The way back went before the exchange began: never only what is
    // pending, which would offer it again.
    assert!(!world.undo_file("a").exists());
    drop(held);
    world.backups().manual("a", "").await.unwrap();
    assert!(!world.pending_file("a").exists());
    assert_eq!(world.backups().undo_of_core("a"), None);
}

#[tokio::test]
async fn what_the_user_agreed_to_is_the_change_that_is_made() {
    let world = World::new();
    let dir = world.add("a");
    world.keep(ServerKind::Vanilla, &NEW);
    let backups = world.backups();
    let asked = |kind: ServerKind| async move {
        match backups.can_change_core("a", &wish(kind)).await {
            CanChange::Yes { seen, concerns, .. } => (seen, concerns),
            CanChange::No(error) => panic!("{error:?}"),
        }
    };
    let refused = |result: Result<()>| {
        assert!(
            matches!(&result, Err(Error::Changing(id)) if id == "a"),
            "{result:?}"
        );
    };

    // Asked of Paper. Before the user agrees it becomes Purpur.
    let (of_paper, _) = asked(ServerKind::Vanilla).await;
    world.change("a", ServerKind::Purpur).await.unwrap();
    let before = all_in(&dir);
    let backed_up = world.listed("a").await.len();
    refused(
        backups
            .change_core("a", wish(ServerKind::Vanilla), of_paper, true)
            .await,
    );

    // Asked for one core and agreed to: that is no yes to another.
    let (to_vanilla, _) = asked(ServerKind::Vanilla).await;
    refused(
        backups
            .change_core("a", wish(ServerKind::Fabric), to_vanilla, true)
            .await,
    );

    // Something else is to be said of it by now: a mod that will not work.
    world.keep(ServerKind::Fabric, &NEW);
    let (seen, concerns) = asked(ServerKind::Fabric).await;
    assert_eq!(concerns, [Concern::ContentStops], "of the plugin");
    write(&dir, "world/level.dat", &level(Some("1.20.1")));
    refused(
        backups
            .change_core("a", wish(ServerKind::Fabric), seen, true)
            .await,
    );
    // The world was saved by another version of the game since.
    let (seen, _) = asked(ServerKind::Vanilla).await;
    write(&dir, "world/level.dat", &level(Some(GAME)));
    refused(
        backups
            .change_core("a", wish(ServerKind::Vanilla), seen, true)
            .await,
    );
    let (seen, concerns) = asked(ServerKind::Vanilla).await;
    assert_eq!(concerns, [Concern::ContentStops]);
    fs::remove_file(dir.join("plugins/essentials.jar")).unwrap();
    refused(
        backups
            .change_core("a", wish(ServerKind::Vanilla), seen, true)
            .await,
    );

    // None of them stopped, backed up or changed anything.
    write(&dir, "plugins/essentials.jar", b"a plugin");
    let mut differing = differing(&all_in(&dir), &before);
    differing
        .retain(|name| !name.starts_with("plugins/essentials.jar") && name != "world/level.dat");
    assert_eq!(differing, Vec::<String>::new());
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    assert_eq!(world.listed("a").await.len(), backed_up);

    // What is asked and agreed to as it is, is done.
    let (seen, _) = asked(ServerKind::Vanilla).await;
    backups
        .change_core("a", wish(ServerKind::Vanilla), seen, true)
        .await
        .unwrap();
    assert_eq!(world.config("a").kind, ServerKind::Vanilla);
}

#[tokio::test]
async fn an_undo_stays_while_nobody_knows_where_its_backup_is() {
    let world = World::new();
    world.add("a");
    world.change("a", ServerKind::Purpur).await.unwrap();
    assert!(world.backups().undo_of_core("a").unwrap().reachable);
    let plans = &world.place.ctx.plans;
    let folder = plans.get("a").unwrap().backup.dir;

    // The plan names no folder, as one that is missing does.
    let set = |dir: Option<PathBuf>| {
        let named = plans.change("a", |plans| {
            plans.backup.dir = dir;
            Ok(())
        });
        named.unwrap();
    };
    set(None);
    let undo = world.backups().undo_of_core("a").expect("it stays");
    assert!(!undo.reachable);
    assert!(world.undo_file("a").exists());

    // With the folder named again the way back is there again.
    set(folder);
    assert!(world.backups().undo_of_core("a").unwrap().reachable);
}

// The program ends at a bad moment of a change. This very program, started
// again as a child, is the one that ends.

const WHERE: &str = "MCSM_TEST_CORE_CRASH_DIR";
/// What the child does, at which moment it ends and at which time that comes.
const WHEN: &str = "MCSM_TEST_CORE_CRASH_AT";
/// How the child ends, unlike a test that passes or fails.
const ENDED: u32 = 77;
/// Moments at the first of which the child ends, whichever comes.
const AMONG: &str = "MCSM_TEST_CORE_CRASH_AMONG";
/// The file in which a child that ends so says at which of them.
const ENDED_AT: &str = "ended-at";
/// The file that names the backup a child puts back.
const BACKUP: &str = "backup-id";

/// Ends this process where it stands. Unlike `abort` it leaves no report of a
/// crash with Windows, which would be in the profile of whoever runs the tests.
fn end() -> ! {
    // SAFETY: the handle is that of this process and needs no closing.
    unsafe { TerminateProcess(GetCurrentProcess(), ENDED) };
    unreachable!("the process has ended")
}

#[test]
#[ignore = "is started by the other test, to be ended"]
fn child() {
    let Some(root) = std::env::var_os(WHERE) else {
        return;
    };
    if let Ok(among) = std::env::var(AMONG) {
        static AMONG_THESE: std::sync::OnceLock<(String, PathBuf)> = std::sync::OnceLock::new();
        let told = Path::new(&root).join(ENDED_AT);
        AMONG_THESE.set((among, told)).unwrap();
        moment::watch(|reached| {
            let (among, told) = AMONG_THESE.get().unwrap();
            let reached = format!("{reached:?}");
            if among.split(' ').any(|moment| moment == reached) {
                fs::write(told, reached).unwrap();
                end();
            }
        });
        drop(
            World::open(PathBuf::from(&root))
                .backups()
                .recover_telling(),
        );
        std::process::exit(0);
    }
    let when = std::env::var(WHEN).unwrap();
    let mut when = when.split(' ');
    let (task, awaited) = (when.next().unwrap(), when.next().unwrap());
    let count: u32 = when.next().unwrap().parse().unwrap();
    static AWAITED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    static LEFT: AtomicU32 = AtomicU32::new(0);
    LEFT.store(count, Ordering::SeqCst);
    AWAITED.set(awaited.to_string()).unwrap();
    let world = World::open(PathBuf::from(&root));
    let runtime = Runtime::new().unwrap();
    // Not ended there, but stopped by the user.
    static STOPS: std::sync::OnceLock<Arc<Backups>> = std::sync::OnceLock::new();
    if when.next().is_some() {
        assert!(STOPS.set(world.backups().clone()).is_ok());
    }
    moment::watch(|reached| {
        let is_awaited = AWAITED.get() == Some(&format!("{reached:?}"));
        if is_awaited && LEFT.fetch_sub(1, Ordering::SeqCst) == 1 {
            let Some(backups) = STOPS.get() else { end() };
            let jobs = backups.jobs().borrow().clone();
            jobs.iter().for_each(|job| backups.cancel(job.id));
        }
    });
    let ends_if_stopped = |done: Result<()>| match done {
        Err(Error::Cancelled) => end(),
        done => done.unwrap(),
    };

    match task {
        "recover" => drop(world.backups().recover_telling()),
        // To the core it has, as to mend it.
        "same" => runtime
            .block_on(world.change("a", ServerKind::Paper))
            .unwrap(),
        "restore" => {
            let backup = fs::read_to_string(Path::new(&root).join(BACKUP)).unwrap();
            let restoring = world
                .backups()
                .restore("a", Tab::Auto, &backup, What::World, true);
            ends_if_stopped(runtime.block_on(restoring));
        }
        "undo" => {
            let undo = world.backups().undo_of_core("a").unwrap();
            let undoing = world.backups().undo_core("a", &undo, true);
            ends_if_stopped(runtime.block_on(undoing));
        }
        _ => ends_if_stopped(runtime.block_on(world.change("a", ServerKind::Vanilla))),
    }
    // The moment never came.
    std::process::exit(0);
}

/// A server of Paper with a world of 26.4.1, a file of the user's where one of
/// the new core comes, and the core of Vanilla in the store.
fn about_to_change(root: &Path) -> World {
    let world = World::open(root.to_path_buf());
    let dir = world.add("a");
    world.keep(ServerKind::Vanilla, &NEW);
    world.note(
        "a",
        &[
            ("server.jar", b"the old jar"),
            ("libraries/old.jar", b"old"),
        ],
    );
    write(&dir, "libraries/old.jar", b"old");
    write(&dir, "libraries/lib.jar", b"the user's own");
    let of_paper = "world/dimensions/minecraft/overworld/data/minecraft";
    write(&dir, &format!("{of_paper}/game_rules.dat"), b"rules");
    write(&dir, &format!("{of_paper}/weather.dat"), b"weather");
    // The clock is at both places: whenever it ends there is one whole
    // clock where the core of then looks, the old two or the new one.
    write(&dir, &format!("{of_paper}/world_clocks.dat"), b"day 12");
    write(&dir, "world/data/minecraft/world_clocks.dat", b"day 0");
    world
}

/// What a folder holds, without the times: the two that are compared were
/// written at different ones.
fn holds(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let all = all_in(dir).into_iter();
    all.filter(|(name, _)| name != "server.json")
        .map(|(name, what)| (name, what.map(|(bytes, _)| bytes)))
        .collect()
}

/// Has a child do its task in the app at `root`, and tells whether it ended at
/// its moment: otherwise that never came.
fn ended(root: &Path, task: &str, moment: Moment, count: u32) -> bool {
    ended_with(root, task, &format!("{moment:?} {count}"))
}

/// [`ended`] with all of what the child is told beside its task.
fn ended_with(root: &Path, task: &str, when: &str) -> bool {
    let ended = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--ignored"])
        .env(WHERE, root)
        .env(WHEN, format!("{task} {when}"))
        .output()
        .unwrap();
    let code = ended.status.code();
    assert!(
        code == Some(ENDED as i32) || code == Some(0),
        "{task} {when}: {ended:?}"
    );
    code == Some(ENDED as i32)
}

#[test]
fn what_exchanges_the_folder_can_be_stopped_until_its_first_file_is_moved() {
    for task in ["change", "undo", "restore"] {
        let root = tempfile::tempdir().unwrap();
        let world = match task {
            "restore" => about_to_restore(root.path()),
            "change" => about_to_change(root.path()),
            _ => about_to(task, root.path()),
        };
        let dir = world.place.dir("a");
        let before = (holds(&dir), world.config("a"));
        let undo = world.backups().undo_of_core("a");
        drop(world);
        assert!(ended_with(root.path(), task, "LastLook 1 stop"), "{task}");
        let world = World::open(root.path().to_path_buf());
        assert_eq!((holds(&dir), world.config("a")), before, "{task}");
        assert!(world.backups().recover_telling().is_empty(), "{task}");
        assert_eq!(world.backups().undo_of_core("a"), undo, "{task}");
    }
}

#[test]
fn whenever_the_app_ends_the_folder_is_the_old_or_the_new_one() {
    // How the folder is after a change that got to its end.
    let done = tempfile::tempdir().unwrap();
    let world = about_to_change(done.path());
    let old = (holds(&world.place.dir("a")), world.config("a"));
    Runtime::new()
        .unwrap()
        .block_on(world.change("a", ServerKind::Vanilla))
        .unwrap();
    let new = (holds(&world.place.dir("a")), world.config("a"));
    assert_ne!(old.0, new.0);
    assert_eq!(new.1.kind, ServerKind::Vanilla);
    drop(world);

    // Every moment at which it matters what is on the disk, each as often as
    // it comes, and once more while what that left is taken back.
    let moments = [
        Moment::Begun,
        Moment::Noting,
        Moment::Owned,
        Moment::Unrecorded,
        Moment::Recorded,
        Moment::Moving,
        Moment::Moved,
        Moment::Unmarked,
        Moment::Concluded,
        Moment::Marked,
        Moment::PartCleared,
        Moment::Cleared,
    ];
    let mut ends: Vec<(Moment, u32, Option<u32>)> = Vec::new();
    for moment in moments {
        // More often than any of them comes: those that never do are passed.
        for count in 1..=24 {
            ends.push((moment, count, None));
            if moment == Moment::Moved {
                ends.push((moment, count, Some(count.div_ceil(2))));
            }
        }
    }
    for back in 1..=12 {
        ends.push((Moment::Unmarked, 1, Some(back)));
    }

    let next = AtomicU32::new(0);
    let came = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, Ordering::SeqCst) as usize;
                    let Some((moment, count, back)) = ends.get(at) else {
                        break;
                    };
                    if ends_at(*moment, *count, *back, &old, &new) {
                        came.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        }
    });
    // The moves of the core and of the world all came.
    assert!(came.load(Ordering::SeqCst) > 40, "{came:?}");
}

/// Has a child take back in the app at `root`, which ends at the first of the
/// moments `among`. Tells at which, or `None` if it took back to the end.
fn taken_back_until(root: &Path, among: &[&str]) -> Option<String> {
    let ended = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--ignored"])
        .env(WHERE, root)
        .env(AMONG, among.join(" "))
        .output()
        .unwrap();
    let told = root.join(ENDED_AT);
    match ended.status.code() {
        Some(0) => None,
        Some(code) if code == ENDED as i32 => {
            let at = fs::read_to_string(&told).unwrap();
            fs::remove_file(told).unwrap();
            Some(at)
        }
        _ => panic!("{ended:?}"),
    }
}

/// A change ends when all is exchanged. Then the server folder is changed by
/// hand, without the app. Taking the change back ends after each thing that it
/// does, again and again, until a try gets to the end: nothing of what was
/// made since is gone, and the server has the core it had.
#[test]
fn taking_back_a_change_that_was_changed_since_goes_on_after_every_end() {
    changed_since_and_taken_back(true);
}

#[test]
fn what_was_kept_beside_a_change_that_is_taken_back_is_told_with_it() {
    changed_since_and_taken_back(false);
}

/// See the two tests: taken back by children that end again and again, or at
/// once by the app that tells of it.
fn changed_since_and_taken_back(ending: bool) {
    let root = tempfile::tempdir().unwrap();
    let world = about_to_change(root.path());
    let dir = world.place.dir("a");
    let before = (holds(&dir), world.config("a"));
    drop(world);
    assert!(ended(root.path(), "change", Moment::Unmarked, 1));

    // The jar that came is another one, and something is put into a folder
    // that came.
    write(&dir, "server.jar", b"another jar");
    write(&dir, "versions/26.4.1/mine.txt", b"mine");
    // Of what was moved within the world: other rules are where the rules
    // came from, the weather is written where it is now, and something is put
    // into the folder that was made for both.
    let of_paper = "world/dimensions/minecraft/overworld/data/minecraft";
    write(&dir, &format!("{of_paper}/game_rules.dat"), b"other rules");
    write(&dir, "world/data/minecraft/weather.dat", b"stormy");
    write(&dir, "world/data/minecraft/mine.dat", b"mine");
    // And the `server.json` that was written anew is written.
    let file = dir.join("server.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    json["name"] = "by hand".into();
    fs::write(&file, json.to_string()).unwrap();

    let mut expected = before.0.clone();
    let mut kept = |name: &str, bytes: Option<&[u8]>| {
        expected.insert(name.to_string(), bytes.map(<[u8]>::to_vec));
    };
    kept("server.jar.edited", Some(b"another jar"));
    kept("server.json.edited", Some(json.to_string().as_bytes()));
    kept("versions.edited", None);
    kept("versions.edited/26.4.1", None);
    kept("versions.edited/26.4.1/game.jar", Some(b"the game"));
    kept("versions.edited/26.4.1/mine.txt", Some(b"mine"));
    // The rules that were moved are beside where they went, as others are
    // where they came from. The weather is back as it was written since.
    kept(&format!("{of_paper}/game_rules.dat"), Some(b"other rules"));
    kept("world/data/minecraft/game_rules.dat.edited", Some(b"rules"));
    kept(&format!("{of_paper}/weather.dat"), Some(b"stormy"));
    // A folder that was made stays with what is in it.
    kept("world/data", None);
    kept("world/data/minecraft", None);
    kept("world/data/minecraft/mine.dat", Some(b"mine"));

    let mut ends = Vec::new();
    if ending {
        // After each thing that is on the disk for good, and once at each moment
        // that leaves nothing new: those come again at every try.
        let lasting = ["KeptBeside", "MovedBack", "Marked", "PartCleared"];
        let mut once = vec!["Noting", "Concluded", "Unmarked", "Cleared"];
        loop {
            let among = [&lasting[..], &once[..]].concat();
            let Some(at) = taken_back_until(root.path(), &among) else {
                break;
            };
            once.retain(|moment| *moment != at);
            ends.push(at);
            assert!(ends.len() < 100, "it does not get on: {ends:?}");
        }
        let times = |moment: &str| ends.iter().filter(|at| *at == moment).count();
        // The jar, the folder that came, the rules and a copy of the `server.json`
        // are kept beside. What came and was changed goes to where it was put for
        // it first, the weather goes back, and so do the three files of the core.
        // The clock goes back to where Paper keeps it, and the one that was
        // put aside for it comes back.
        assert_eq!(times("KeptBeside"), 4, "{ends:?}");
        assert_eq!(times("MovedBack"), 9, "{ends:?}");
        for moment in ["Noting", "Concluded", "Unmarked", "Marked", "Cleared"] {
            assert_eq!(times(moment), 1, "{moment}: {ends:?}");
        }
    }

    let name = format!("{ends:?}");
    let world = World::open(root.path().to_path_buf());
    if !ending {
        // All that was kept is told, by its place in the folder.
        let mut told = world.backups().recover_telling();
        let (id, what, kept) = told.pop().unwrap();
        assert!(told.is_empty());
        assert_eq!((id.as_str(), what), ("a", TakenBack::CoreChange));
        let mut kept = kept.unwrap();
        kept.sort();
        let all = [
            "server.jar.edited",
            "server.json.edited",
            "versions.edited",
            "world/data/minecraft/game_rules.dat.edited",
        ];
        assert_eq!(kept, all);
    }
    let now = (holds(&dir), world.config("a"));
    assert_eq!(now.0, expected, "{name}");
    assert_eq!(now.1, before.1, "{name}");
    assert!(!dir.join(SCRATCH).exists(), "{name}");
    assert!(!world.place.record("a").exists(), "{name}");
    assert!(world.backups().recover_telling().is_empty(), "{name}");
    // It has the core it had, and so say the notes.
    assert!(world.backups().undo_of_core("a").is_none(), "{name}");
    let noted = fs::read(world.note_file("a")).unwrap();
    let noted: CoreList = serde_json::from_slice(&noted).unwrap();
    assert_eq!(noted.key.kind, ServerKind::Paper, "{name}");

    // And from there the change goes through, past what was kept beside.
    Runtime::new()
        .unwrap()
        .block_on(world.change("a", ServerKind::Vanilla))
        .unwrap();
    assert_eq!(world.config("a").kind, ServerKind::Vanilla, "{name}");
    let now = holds(&dir);
    for (at, held) in [
        ("server.jar", &b"the new jar"[..]),
        ("server.jar.edited", b"another jar"),
        ("world/data/minecraft/game_rules.dat", b"other rules"),
        ("world/data/minecraft/game_rules.dat.edited", b"rules"),
        ("world/data/minecraft/weather.dat", b"stormy"),
        ("versions.edited/26.4.1/mine.txt", b"mine"),
    ] {
        assert_eq!(now.get(at), Some(&Some(held.to_vec())), "{at}: {name}");
    }
}

/// A server that was Paper with a world from before 26.1 when its worlds were
/// backed up, has the core of Vanilla since, and was played on with it.
fn about_to_restore(root: &Path) -> World {
    let world = World::open(root.to_path_buf());
    let dir = world.add("a");
    world.keep(ServerKind::Vanilla, &NEW);
    write(&dir, "world/level.dat", &level(Some("1.20.1")));
    write(&dir, "world_nether/DIM-1/region/r.0.0.mca", b"the nether");
    write(&dir, "world_the_end/DIM1/region/r.0.0.mca", b"the end");
    let runtime = Runtime::new().unwrap();
    let backup = runtime.block_on(worlds_backed_up(&world, "a"));
    fs::write(root.join(BACKUP), backup).unwrap();
    runtime
        .block_on(world.change("a", ServerKind::Vanilla))
        .unwrap();
    runtime.block_on(looked_at(world.backups()));
    write(&dir, "world/region/r.0.0.mca", b"since");
    write(&dir, "world/DIM-1/region/r.0.0.mca", b"since");
    write(&dir, "world/DIM1/region/r.1.1.mca", b"since");
    world
}

#[test]
fn whenever_a_restore_of_worlds_of_another_kind_ends_the_folder_is_whole() {
    // How the folder is once such a backup is put back.
    let done = tempfile::tempdir().unwrap();
    let world = about_to_restore(done.path());
    let dir = world.place.dir("a");
    let before = holds(&dir);
    let backup = fs::read_to_string(done.path().join(BACKUP)).unwrap();
    let restoring = world
        .backups()
        .restore("a", Tab::Auto, &backup, What::World, true);
    Runtime::new().unwrap().block_on(restoring).unwrap();
    let after = holds(&dir);
    assert_ne!(before, after);
    assert_eq!(
        after["world/DIM-1/region/r.0.0.mca"].as_deref(),
        Some(&b"the nether"[..])
    );
    drop(world);

    // Every moment at which it matters what is on the disk, each as often as
    // it comes: while it is unpacked, while what was unpacked is moved to
    // where Vanilla looks, and while the worlds are exchanged.
    let moments = [
        Moment::Begun,
        Moment::Noting,
        Moment::Owned,
        Moment::Unpacked,
        Moment::Unrecorded,
        Moment::Recorded,
        Moment::Moving,
        Moment::Moved,
        Moment::Unmarked,
        Moment::Marked,
        Moment::PartCleared,
        Moment::Cleared,
    ];
    let mut ends: Vec<(Moment, u32, Option<u32>)> = Vec::new();
    for moment in moments {
        // More often than any of them comes: those that never do are passed.
        for count in 1..=9 {
            ends.push((moment, count, None));
            if moment == Moment::Moved {
                ends.push((moment, count, Some(count.div_ceil(2))));
            }
        }
    }
    let next = AtomicU32::new(0);
    let came = AtomicU32::new(0);
    let unpacked = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, Ordering::SeqCst) as usize;
                    let Some((moment, count, back)) = ends.get(at) else {
                        break;
                    };
                    if restore_ends_at(*moment, *count, *back, &before, &after) {
                        came.fetch_add(1, Ordering::SeqCst);
                        let is_unpacked = *moment == Moment::Unpacked;
                        unpacked.fetch_add(u32::from(is_unpacked), Ordering::SeqCst);
                    }
                }
            });
        }
    });
    assert!(came.load(Ordering::SeqCst) > 30, "{came:?}");
    // The five files of the backup, and the Nether and the End that are moved.
    assert_eq!(unpacked.load(Ordering::SeqCst), 7);
}

/// Tells whether the moment came. If it did, the folder is as it was or as it
/// is once the backup is back, and nothing is left of the exchange.
fn restore_ends_at(
    moment: Moment,
    count: u32,
    back: Option<u32>,
    before: &BTreeMap<String, Option<Vec<u8>>>,
    after: &BTreeMap<String, Option<Vec<u8>>>,
) -> bool {
    let name = format!("{moment:?} {count}, taken back to {back:?}");
    let root = tempfile::tempdir().unwrap();
    drop(about_to_restore(root.path()));
    if !ended(root.path(), "restore", moment, count) {
        return false;
    }
    if let Some(back) = back {
        ended(root.path(), "recover", Moment::MovedBack, back);
    }
    let world = World::open(root.path().to_path_buf());
    let dir = world.place.dir("a");
    let recovered = world.backups().recover_telling();
    assert!(
        recovered.iter().all(|(_, _, done)| done.is_ok()),
        "{name}: {recovered:?}"
    );
    let now = holds(&dir);
    let is_back = now["world/region/r.0.0.mca"].as_deref() != Some(&b"since"[..]);
    assert_eq!(&now, if is_back { after } else { before }, "{name}");
    for (id, told, _) in &recovered {
        assert_eq!((id.as_str(), *told), ("a", TakenBack::Restore), "{name}");
        assert!(!is_back, "{name}");
    }
    assert_eq!(world.config("a").kind, ServerKind::Vanilla, "{name}");
    assert!(!dir.join(SCRATCH).exists(), "{name}");
    assert!(!world.place.record("a").exists(), "{name}");

    // And from there the backup goes back.
    let backup = fs::read_to_string(root.path().join(BACKUP)).unwrap();
    let restoring = world
        .backups()
        .restore("a", Tab::Auto, &backup, What::World, true);
    Runtime::new().unwrap().block_on(restoring).unwrap();
    assert_eq!(&holds(&dir), after, "{name}");
    true
}

type Left = (BTreeMap<String, Option<Vec<u8>>>, ServerConfig);

/// Tells whether the moment came. If it did, the folder is as it was or as it
/// is after the change, and so says the `server.json`.
fn ends_at(moment: Moment, count: u32, back: Option<u32>, old: &Left, new: &Left) -> bool {
    let name = format!("{moment:?} {count}, taken back to {back:?}");
    let root = tempfile::tempdir().unwrap();
    drop(about_to_change(root.path()));
    if !ended(root.path(), "change", moment, count) {
        return false;
    }
    if let Some(back) = back {
        ended(root.path(), "recover", Moment::MovedBack, back);
    }

    let world = World::open(root.path().to_path_buf());
    let dir = world.place.dir("a");
    let runtime = Runtime::new().unwrap();
    // Between the two the server is not started.
    let is_whole = holds(&dir)
        .iter()
        .filter(|(name, _)| !name.starts_with(SCRATCH))
        .eq(old.0.iter())
        || holds(&dir)
            .iter()
            .filter(|(name, _)| !name.starts_with(SCRATCH))
            .eq(new.0.iter());
    let refused = runtime.block_on(world.place.supervisor.start("a", false));
    let is_refused = matches!(refused, Err(StartError::Other(Error::RestoreUnfinished(_))));
    assert!(is_whole || is_refused, "{name}: started between two cores");

    let recovered = world.backups().recover_telling();
    assert!(
        recovered.iter().all(|(_, _, done)| done.is_ok()),
        "{name}: {recovered:?}"
    );
    let now = (holds(&dir), world.config("a"));
    let is_new = now.1.kind == ServerKind::Vanilla;
    let expected = if is_new { new } else { old };
    assert_eq!(now.0, expected.0, "{name}");
    assert_eq!(now.1, expected.1, "{name}");
    // One that was taken back is told as a change of the core, and one that
    // never began or got to its end is not told at all.
    for (id, told, _) in &recovered {
        assert_eq!(id, "a", "{name}");
        assert_eq!(*told, TakenBack::CoreChange, "{name}");
        assert!(!is_new, "{name}");
    }
    assert!(!dir.join(SCRATCH).exists(), "{name}");
    assert!(!world.place.record("a").exists(), "{name}");
    assert!(world.backups().recover_telling().is_empty(), "{name}");
    // Whenever it ended: a server that has the new core can be changed back,
    // and the app knows which files it put there.
    assert_eq!(
        world.backups().undo_of_core("a").is_some(),
        is_new,
        "{name}"
    );
    let noted = fs::read(world.note_file("a")).unwrap();
    let noted: CoreList = serde_json::from_slice(&noted).unwrap();
    assert_eq!(noted.key.kind, now.1.kind, "{name}");

    // And from there the change goes through.
    if !is_new {
        runtime
            .block_on(world.change("a", ServerKind::Vanilla))
            .unwrap();
        assert_eq!(holds(&dir), new.0, "{name}");
        assert_eq!(world.config("a"), new.1, "{name}");
    }
    true
}

/// A server that is about to get the core it has once more, or to have a
/// change of its core taken back.
fn about_to(task: &str, root: &Path) -> World {
    let world = World::open(root.to_path_buf());
    world.add("a");
    world.note("a", &[("server.jar", b"the old jar")]);
    if task == "same" {
        world.place.ctx.cores.empty().unwrap();
        world.keep(ServerKind::Paper, &NEW);
        let build = |config: &mut ServerConfig| config.build = "9".to_string();
        world.place.ctx.store.change("a", build).unwrap();
    } else {
        Runtime::new()
            .unwrap()
            .block_on(world.change("a", ServerKind::Purpur))
            .unwrap();
    }
    world
}

/// Tells whether the moment came. If it did, what the app has noted of the
/// core is what the folder holds by now, without anyone asking for it.
fn notes_after(task: &str, moment: Moment, count: u32) -> bool {
    let name = format!("{task} {moment:?} {count}");
    let root = tempfile::tempdir().unwrap();
    drop(about_to(task, root.path()));
    if !ended(root.path(), task, moment, count) {
        return false;
    }

    let world = World::open(root.path().to_path_buf());
    let recovered = world.backups().recover_telling();
    assert!(
        recovered.iter().all(|(_, _, done)| done.is_ok()),
        "{name}: {recovered:?}"
    );
    let jar = fs::read(world.place.dir("a").join("server.jar")).unwrap();
    let noted: CoreList = serde_json::from_slice(&fs::read(world.note_file("a")).unwrap()).unwrap();
    let kind = world.config("a").kind;
    assert!(!world.pending_file("a").exists(), "{name}");
    if task == "same" {
        // Nothing but the files tells the two apart.
        let came = jar == b"the new jar";
        assert_eq!(world.undo_file("a").exists(), came, "{name}");
        let files = if came { NEW.len() } else { 1 };
        assert_eq!(noted.files.len(), files, "{name}");
    } else {
        let is_back = jar == b"the old jar";
        assert_eq!(world.undo_file("a").exists(), !is_back, "{name}");
        let expected = if is_back {
            ServerKind::Paper
        } else {
            ServerKind::Purpur
        };
        assert_eq!((kind, noted.key.kind), (expected, expected), "{name}");
    }
    // As often as it is asked.
    let notes = || {
        (
            fs::read(world.undo_file("a")).ok(),
            fs::read(world.note_file("a")).ok(),
        )
    };
    let before = notes();
    assert!(world.backups().recover_telling().is_empty(), "{name}");
    assert_eq!(notes(), before, "{name}");
    let undo = world.backups().undo_of_core("a");
    assert_eq!(undo.is_some(), before.0.is_some(), "{name}");
    true
}

#[test]
fn whenever_the_app_ends_the_notes_say_what_the_folder_holds() {
    let moments = [
        Moment::Unrecorded,
        Moment::Recorded,
        Moment::Moving,
        Moment::Moved,
        Moment::Unmarked,
        Moment::Concluded,
        Moment::Marked,
        Moment::PartCleared,
        Moment::Cleared,
        // Between each two steps of the notes themselves.
        Moment::Settling,
    ];
    let mut ends = Vec::new();
    for task in ["same", "undo"] {
        for moment in moments {
            let often = if moment == Moment::Settling { 4 } else { 2 };
            for count in 1..=often {
                ends.push((task, moment, count));
            }
        }
    }
    let next = AtomicU32::new(0);
    let came = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, Ordering::SeqCst) as usize;
                    let Some((task, moment, count)) = ends.get(at) else {
                        break;
                    };
                    if notes_after(task, *moment, *count) {
                        came.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        }
    });
    assert!(came.load(Ordering::SeqCst) > 24, "{came:?}");
}

#[test]
fn what_came_of_a_change_that_cannot_be_read_is_not_guessed() {
    // Paper became Purpur, which can be taken back. Then it became Vanilla,
    // and the app ended before it had noted that.
    let root = tempfile::tempdir().unwrap();
    let world = about_to_change(root.path());
    let runtime = Runtime::new().unwrap();
    runtime
        .block_on(world.change("a", ServerKind::Purpur))
        .unwrap();
    let first = world.backups().undo_of_core("a").expect("there is one");
    assert_eq!(first.kind, ServerKind::Paper);
    drop(world);
    assert!(ended(root.path(), "change", Moment::Cleared, 1));

    // What the exchange wrote down of its end cannot be read just now.
    let said = root.path().join("local/state/restoring/a.core");
    let said = if said.exists() {
        said
    } else {
        find(root.path(), "a.core").expect("it is written down")
    };
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&said)
        .unwrap();
    let world = World::open(root.path().to_path_buf());
    let recovered = world.backups().recover_telling();
    assert!(recovered.is_empty(), "{recovered:?}");
    assert_eq!(world.config("a").kind, ServerKind::Vanilla);
    // Nothing is offered: the note there is of the change before. And
    // nothing begins.
    assert!(world.pending_file("a").exists());
    assert_eq!(world.backups().undo_of_core("a"), None);
    let undoing = runtime.block_on(world.backups().undo_core("a", &first, true));
    assert!(
        matches!(&undoing, Err(Error::CoreUnsettled(_))),
        "{undoing:?}"
    );
    let changing = runtime.block_on(world.change("a", ServerKind::Purpur));
    assert!(
        matches!(&changing, Err(Error::CoreUnsettled(_))),
        "{changing:?}"
    );
    assert_eq!(world.config("a").kind, ServerKind::Vanilla);
    drop(world);

    // At the next start it can be read: the change that came is the one that
    // can be taken back.
    drop(held);
    let world = World::open(root.path().to_path_buf());
    world.backups().recover_telling();
    assert!(!world.pending_file("a").exists());
    let undo = world.backups().undo_of_core("a").expect("there is one");
    assert_eq!(undo.kind, ServerKind::Purpur);
    assert_ne!(undo.backup, first.backup);
    let noted: CoreList = serde_json::from_slice(&fs::read(world.note_file("a")).unwrap()).unwrap();
    assert_eq!(noted.key.kind, ServerKind::Vanilla);
}

/// The file of this name somewhere below `folder`.
fn find(folder: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(folder).ok()?.flatten() {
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
fn a_change_whose_folder_was_given_up_offers_its_own_backup() {
    // Paper became Purpur, which can be taken back. The change to Vanilla
    // was broken off in the middle.
    let root = tempfile::tempdir().unwrap();
    let world = about_to_change(root.path());
    let runtime = Runtime::new().unwrap();
    runtime
        .block_on(world.change("a", ServerKind::Purpur))
        .unwrap();
    let first = world.backups().undo_of_core("a").expect("there is one");
    let dir = world.place.dir("a");
    drop(world);
    assert!(ended(root.path(), "change", Moment::Moved, 2));
    // The user moves away what was put aside, as the app says to do when a
    // folder cannot be made whole.
    let aside = root.path().join("moved-away");
    fs::rename(dir.join(SCRATCH), &aside).unwrap();

    let world = World::open(root.path().to_path_buf());
    let recovered = world.backups().recover_telling();
    assert_eq!(recovered.len(), 1, "{recovered:?}");
    assert!(recovered[0].2.is_err(), "it is told once that it is lost");
    assert!(world.backups().recover_telling().is_empty());

    // The folder may hold some of both cores. What mends it is the backup
    // that was made for this change, not the one of the change before.
    let undo = world.backups().undo_of_core("a").expect("there is one");
    assert_eq!(undo.kind, ServerKind::Purpur);
    assert_ne!(undo.backup, first.backup);
    assert!(!world.pending_file("a").exists());
    runtime
        .block_on(world.backups().undo_core("a", &undo, true))
        .unwrap();
    assert_eq!(world.config("a").kind, ServerKind::Purpur);
    assert_eq!(world.backups().undo_of_core("a"), None);
}
