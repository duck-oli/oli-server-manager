//! Bringing a backup back into the folder of a server. In place of Java runs
//! `examples/fake_server.rs`: no real server is ever started.

mod fake;
// Not all of it is for these tests.
#[allow(dead_code)]
mod restore;

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use mcsm_core::Error;
use mcsm_core::backup::place::Home;
use mcsm_core::backup::service::{Options, Step};
use mcsm_core::backup::{
    Auto, BackupInfo, Backups, Cause, EntryKind, MayStop, Progress, Stage, Tab, What, Work,
    is_newer, world,
};
use mcsm_core::content::ChangeId;
use mcsm_core::jobs::JobState;
use mcsm_core::model::{LaunchSpec, Server, ServerConfig, ServerKind};
use mcsm_core::packs::Leave;
use mcsm_core::run::{RunState, StartError};
use mcsm_core::store::Listed;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use fake::{config, fake_server, free_port, java_exe, stand_in};
use restore::{PATIENCE, Place, Snapshot, all_in, differences, noise, write};

/// How long it is watched that something does not happen.
const WHILE: Duration = Duration::from_millis(400);
/// What the app makes in the folder of a server while it puts a backup back.
const SCRATCH: &str = ".mcsm-restore";
/// `FILE_FLAG_BACKUP_SEMANTICS`: opens a folder.
const BACKUP_SEMANTICS: u32 = 0x0200_0000;

type Hook = Box<dyn FnMut(Step) + Send>;

struct World {
    place: Place,
    hook: Arc<Mutex<Option<Hook>>>,
    /// What the drive of the backups has left.
    free: Arc<Mutex<Option<u64>>>,
    /// Whether what gets its name in the backups cannot be put on the disk.
    unsettled: Arc<AtomicBool>,
    servers: Mutex<Vec<PathBuf>>,
    dir: TempDir,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let hook: Arc<Mutex<Option<Hook>>> = Arc::default();
        let free = Arc::new(Mutex::new(Some(1 << 40)));
        let (hooked, told) = (hook.clone(), free.clone());
        let unsettled = Arc::new(AtomicBool::new(false));
        let fails = unsettled.clone();
        let backups = dir.path().join("home/MinecraftServers/_backups");
        let place = Place::open(dir.path(), |options: &mut Options| {
            options.free_disk = Arc::new(move |dir| match dir.starts_with(&backups) {
                true => *told.lock().unwrap(),
                false => Some(1 << 40),
            });
            options.settle_auto = Arc::new(move |file| match fails.load(Ordering::SeqCst) {
                true => Err(std::io::Error::other("it is not on the disk")),
                false => file.sync_all(),
            });
            options.on_step = Arc::new(move |step| {
                // Not kept locked: it can wait, or panic.
                let hook = hooked.lock().unwrap().take();
                if let Some(mut hook) = hook {
                    hook(step);
                    hooked.lock().unwrap().get_or_insert(hook);
                }
            });
        });
        World {
            place,
            hook,
            free,
            unsettled,
            servers: Mutex::default(),
            dir,
        }
    }

    fn backups(&self) -> &Arc<Backups> {
        &self.place.backups
    }

    /// A server that is off, with what a server has beside its worlds.
    fn add(&self, id: &str) -> PathBuf {
        self.add_config(&config(id, ""))
    }

    fn add_config(&self, config: &ServerConfig) -> PathBuf {
        let dir = self.place.add(config);
        write(&dir, "server.jar", b"the jar");
        write(&dir, "eula.txt", b"eula=false\n");
        write(&dir, "server.properties", b"motd=oak\n");
        dir
    }

    /// A server that can be started: the fake one, which holds nothing of the
    /// game, so nobody agrees to anything here.
    fn add_fake(&self, id: &str, jvm_args: &str) -> PathBuf {
        let exe = java_exe(&self.place.paths);
        stand_in(&exe, fake_server());
        let dir = self.place.add(&config(id, jvm_args));
        self.servers.lock().unwrap().push(dir.clone());
        fs::write(dir.join("server.jar"), "").unwrap();
        fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
        let settings = format!("server-ip=127.0.0.1\nserver-port={}\n", free_port());
        fs::write(dir.join("server.properties"), settings).unwrap();
        dir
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

    fn last_run(&self, id: &str) -> u64 {
        let last = self.place.supervisor.state(id).borrow().last_run;
        last.unwrap()
    }

    async fn auto(&self, id: &str) -> BackupInfo {
        match self.backups().auto(id, Cause::Manual).await.unwrap() {
            Auto::Made(info) => {
                // It has the folder for itself until then.
                self.backups().all_looked_at().await;
                info
            }
            Auto::Nobody => panic!("nobody was there"),
        }
    }

    async fn listed(&self, id: &str, tab: Tab) -> Vec<BackupInfo> {
        let overview = self.backups().overview(id).await.unwrap();
        match tab {
            Tab::Auto => overview.auto.backups,
            Tab::Manual => overview.manual.backups,
        }
    }

    fn home(&self, id: &str) -> Home {
        let dir = self.place.ctx.plans.get(id).unwrap().backup.dir.unwrap();
        Home::open(&dir, id).unwrap()
    }

    /// What a backup holds of a file, `None` if it has none there.
    fn held(&self, id: &str, tab: Tab, backup: &str, path: &str) -> Option<Vec<u8>> {
        let home = self.home(id);
        let mut contents = match tab {
            Tab::Auto => home.auto_contents(backup).unwrap(),
            Tab::Manual => home.full_contents(backup).unwrap(),
        };
        let is_it = |entry: &mcsm_core::backup::Entry| {
            entry.path == path && matches!(entry.kind, EntryKind::File { .. })
        };
        let at = contents.entries().iter().position(is_it)?;
        let mut bytes = Vec::new();
        contents.copy(at, &mut bytes).unwrap();
        Some(bytes)
    }

    fn server(&self, id: &str) -> Server {
        let found = self.place.ctx.store.servers().into_iter();
        let mut servers = found.filter_map(|listed| match listed {
            Listed::Ok(server) if server.config.id == id => Some(server),
            _ => None,
        });
        servers.next().expect("it is not listed, or broken")
    }

    fn on_step(&self, hook: impl FnMut(Step) + Send + 'static) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }

    async fn until_stage(&self, stage: Stage) -> u64 {
        let mut jobs = self.backups().jobs();
        let is_there = |job: &mcsm_core::backup::BackupJob| {
            (job.work, job.stage) == (Work::Restore, stage) && matches!(job.state, JobState::Active)
        };
        let reached = jobs.wait_for(|jobs| jobs.iter().any(is_there));
        let reached = tokio::time::timeout(PATIENCE, reached).await;
        let jobs = reached.expect("no job comes to that stage").unwrap();
        jobs.iter().find(|job| is_there(job)).unwrap().id
    }
}

impl Drop for World {
    /// Ends the servers of this test, also when it failed.
    fn drop(&mut self) {
        for dir in self.servers.get_mut().unwrap() {
            let _ = fs::write(dir.join("end-of-test"), "");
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

/// Fails unless the two folders hold the same.
#[track_caller]
fn assert_same(now: &Snapshot, expected: &Snapshot) {
    assert_eq!(differences(now, expected), Vec::<String>::new());
}

/// Only what is at `folder` and below.
fn within(all: &Snapshot, folder: &str) -> Snapshot {
    let below = format!("{folder}/");
    let inside = all
        .iter()
        .filter(|(name, _)| *name == folder || name.starts_with(&below));
    inside
        .map(|(name, what)| (name.clone(), what.clone()))
        .collect()
}

/// All but what is at `folders` and below.
fn without(all: &Snapshot, folders: &[&str]) -> Snapshot {
    let mut rest = all.clone();
    for folder in folders {
        for name in within(all, folder).into_keys() {
            rest.remove(&name);
        }
    }
    rest
}

/// Keeps every other program from opening the file.
fn held(path: &Path) -> File {
    let mut options = OpenOptions::new();
    options.read(true).share_mode(0).open(path).unwrap()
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
async fn a_world_goes_back_and_plugins_stay() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", &noise(1, 3000));
    write(&dir, "world/region/r.0.0.mca", &noise(2, 600_000));
    write(&dir, "world/playerdata/steve.dat", b"steve");
    write(&dir, "plugins/Essentials/config.yml", b"then");
    let backup = world.auto("a").await;
    let then = within(&all_in(&dir), "world");

    write(&dir, "world/region/r.0.0.mca", &noise(3, 500_000));
    write(&dir, "world/region/r.0.1.mca", &noise(4, 1000));
    fs::remove_file(dir.join("world/playerdata/steve.dat")).unwrap();
    write(&dir, "plugins/Essentials/config.yml", b"now");
    let changed = all_in(&dir);

    let backups = world.backups();
    backups
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await
        .unwrap();

    let now = all_in(&dir);
    assert_same(&within(&now, "world"), &then);
    // All else is as it was, and nothing of the app's is left.
    assert_same(&without(&now, &["world"]), &without(&changed, &["world"]));
    assert!(!world.place.record("a").exists());

    // What was there is in a backup of its own, and the one put back is not gone.
    let listed = world.listed("a", Tab::Auto).await;
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].cause, Cause::BeforeRestore);
    assert_eq!(listed[1].id, backup.id);
    let before = world.held("a", Tab::Auto, &listed[0].id, "world/region/r.0.1.mca");
    assert_eq!(before, Some(noise(4, 1000)));
    let jobs = backups.jobs().borrow().clone();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].work, Work::Restore);
    assert!(matches!(jobs[0].state, JobState::Done));
    assert!(!backups.busy("a"));
}

/// The names of devices, which a server can be made to write: a player called
/// Aux has an `aux.dat` in an old world. They are made and removed through a
/// path that Windows takes as it is written, as the app reaches every file.
#[tokio::test]
async fn files_named_like_devices_are_backed_up_and_put_back() {
    let world = World::new();
    let dir = world.add("a");
    let long = fs::canonicalize(&dir).unwrap();
    assert!(long.to_str().unwrap().starts_with(r"\\?\"));
    write(&long, "world/level.dat", b"level");
    let named = [
        "world/players/aux.dat",
        "world/players/Con.dat",
        "world/nul",
        "world/data/prn/com1.yml",
        "plugins/Homes/LPT1.yml",
        "plugins/con",
        "conin$.txt",
        // Without an ending these are devices to Windows 11 too.
        "aux",
    ];
    for (number, name) in named.iter().enumerate() {
        write(&long, name, &noise(number as u64 + 1, 1000));
    }
    let then = all_in(&long);
    let of_world: Vec<&str> = named
        .into_iter()
        .filter(|name| name.starts_with("world/"))
        .collect();

    let auto = world.auto("a").await;
    let whole = world.backups().manual("a", "").await.unwrap().info;
    for name in &of_world {
        let held = world.held("a", Tab::Auto, &auto.id, name);
        assert_eq!(held.as_ref(), then[*name].as_ref().map(|(bytes, _)| bytes));
    }
    let zip = world.dir.path().join("out.zip");
    world.backups().export("a", &auto.id, &zip).await.unwrap();
    let mut exported = ZipArchive::new(File::open(&zip).unwrap()).unwrap();
    for name in &of_world {
        assert!(exported.by_name(name).is_ok(), "{name}");
    }

    // The worlds alone.
    for name in &of_world {
        fs::remove_file(long.join(name)).unwrap();
    }
    write(&long, "world/players/aux.dat", b"another");
    let backups = world.backups();
    let restored = backups.restore("a", Tab::Auto, &auto.id, What::World, true);
    restored.await.unwrap();
    assert_same(&within(&all_in(&long), "world"), &within(&then, "world"));

    // And the whole server.
    for name in named {
        fs::remove_file(long.join(name)).unwrap();
    }
    let restored = backups.restore("a", Tab::Manual, &whole.id, What::Whole, true);
    restored.await.unwrap();
    let now = all_in(&long);
    for name in named {
        assert_eq!(now[name], then[name], "{name}");
    }
    assert!(!long.join(SCRATCH).exists());

    for name in named {
        fs::remove_file(long.join(name)).unwrap();
    }
    fs::remove_dir(long.join("world/data/prn")).unwrap();
}

#[tokio::test]
async fn a_name_that_cannot_be_backed_up_is_told_with_the_file() {
    let world = World::new();
    let dir = world.add("a");
    let long = fs::canonicalize(&dir).unwrap();
    write(&long, "world/level.dat", b"level");
    // Windows would not make it again as it is.
    write(&long, "world/data/ends with a dot.", b"x");
    let failed = world.backups().auto("a", Cause::Manual).await;
    let named = |failed: &Error| matches!(failed, Error::NameUnkept(name) if name == "world/data/ends with a dot.");
    assert!(failed.as_ref().is_err_and(named), "{failed:?}");
    let failed = world.backups().manual("a", "").await;
    assert!(failed.as_ref().is_err_and(named), "{failed:?}");
    fs::remove_file(long.join("world/data/ends with a dot.")).unwrap();

    // Two that the disk keeps apart, and the app takes for one.
    write(&long, "world/data/ı.dat", b"1");
    write(&long, "world/data/i.dat", b"2");
    assert_eq!(fs::read(long.join("world/data/ı.dat")).unwrap(), b"1");
    let alike = |failed: &Error| {
        matches!(failed, Error::NamesAlike(name)
        if ["world/data/ı.dat", "world/data/i.dat"].contains(&name.as_str()))
    };
    let failed = world.backups().auto("a", Cause::Manual).await;
    assert!(failed.as_ref().is_err_and(alike), "{failed:?}");
    let failed = world.backups().manual("a", "").await;
    assert!(failed.as_ref().is_err_and(alike), "{failed:?}");
}

#[tokio::test]
async fn a_world_that_came_later_goes_away_and_is_in_the_backup_before() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let backup = world.auto("a").await;
    let then = all_in(&dir);
    write(&dir, "world_nether/DIM-1/region/r.0.0.mca", &noise(5, 4000));
    write(&dir, "world_nether/level.dat", b"nether");

    world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await
        .unwrap();

    assert_same(&all_in(&dir), &then);
    let listed = world.listed("a", Tab::Auto).await;
    assert_eq!(listed[0].cause, Cause::BeforeRestore);
    let before = "world_nether/DIM-1/region/r.0.0.mca";
    let before = world.held("a", Tab::Auto, &listed[0].id, before);
    assert_eq!(before, Some(noise(5, 4000)));
}

#[tokio::test]
async fn the_whole_server_goes_back_but_for_its_name_memory_and_eula() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "plugins/a.jar", b"plugin");
    write(&dir, "server.properties", b"motd=then\n");
    let backup = world.backups().manual("a", "before the update").await;
    let backup = backup.unwrap().info;
    let then = all_in(&dir);

    let changed = world.place.ctx.store.change("a", |config| {
        config.name = "새 이름".to_string();
        config.memory_mb = 4096;
        config.color = 3;
        config.jvm_args = "-Dmine=1".to_string();
        config.kind = ServerKind::Vanilla;
        config.game = "26.5".to_string();
        config.build = "9".to_string();
        config.java_major = 26;
        config.launch = LaunchSpec::Jar {
            file: "new.jar".to_string(),
        };
    });
    changed.unwrap();
    write(&dir, "eula.txt", b"# read on a later day\neula=false\n");
    write(&dir, "new.jar", b"the new jar");
    write(&dir, "server.jar", b"another jar");
    write(&dir, "server.properties", b"motd=now\n");
    write(&dir, "logs/latest.log", b"log");
    write(&dir, "world/level.dat", b"played on");
    fs::remove_file(dir.join("plugins/a.jar")).unwrap();
    let eula = fs::read(dir.join("eula.txt")).unwrap();

    world
        .backups()
        .restore("a", Tab::Manual, &backup.id, What::Whole, true)
        .await
        .unwrap();

    let own = ["server.json", "eula.txt"];
    let now = all_in(&dir);
    assert_same(&without(&now, &own), &without(&then, &own));
    assert_eq!(fs::read(dir.join("eula.txt")).unwrap(), eula);
    let config = world.server("a").config;
    // What the user chose for it stays.
    assert_eq!((config.id.as_str(), config.name.as_str()), ("a", "새 이름"));
    assert_eq!((config.memory_mb, config.color), (4096, 3));
    assert_eq!(config.jvm_args, "-Dmine=1");
    // What it is comes from the backup.
    assert_eq!(
        (config.kind, config.game.as_str()),
        (ServerKind::Paper, "26.4.1")
    );
    assert_eq!((config.build.as_str(), config.java_major), ("7", 25));
    let jar = LaunchSpec::Jar {
        file: "server.jar".to_string(),
    };
    assert_eq!(config.launch, jar);
    assert!(!world.place.record("a").exists());

    let listed = world.listed("a", Tab::Manual).await;
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].cause, Cause::BeforeRestore);
    let before = world.held("a", Tab::Manual, &listed[0].id, "new.jar");
    assert_eq!(before.as_deref(), Some(&b"the new jar"[..]));
    // No automatic one was made for it.
    assert!(world.listed("a", Tab::Auto).await.is_empty());
}

#[tokio::test]
async fn only_the_worlds_of_a_whole_backup_can_be_put_back() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "plugins/a.jar", b"then");
    let backup = world.backups().manual("a", "").await.unwrap().info;
    write(&dir, "world/level.dat", b"played on");
    write(&dir, "plugins/a.jar", b"now");

    world
        .backups()
        .restore("a", Tab::Manual, &backup.id, What::World, true)
        .await
        .unwrap();

    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"level");
    assert_eq!(fs::read(dir.join("plugins/a.jar")).unwrap(), b"now");
    // What was there is with the automatic ones then.
    let listed = world.listed("a", Tab::Auto).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].cause, Cause::BeforeRestore);
    assert_eq!(world.listed("a", Tab::Manual).await.len(), 1);
}

#[tokio::test]
async fn the_level_name_follows_the_world() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "server.properties", b"level-name=first\nmotd=then\n");
    write(&dir, "first/level.dat", b"first");
    let backup = world.auto("a").await;
    let then = within(&all_in(&dir), "first");

    write(&dir, "server.properties", b"motd=now\nlevel-name=second\n");
    write(&dir, "second/level.dat", b"second");
    write(&dir, "first/level.dat", b"left behind");

    world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await
        .unwrap();

    let now = all_in(&dir);
    assert_same(&within(&now, "first"), &then);
    // The world there was is not one of the server any more, and is kept.
    assert!(!dir.join("second").exists());
    let listed = world.listed("a", Tab::Auto).await;
    let before = world.held("a", Tab::Auto, &listed[0].id, "second/level.dat");
    assert_eq!(before.as_deref(), Some(&b"second"[..]));
    // Nothing else of the settings is changed.
    let settings = fs::read_to_string(dir.join("server.properties")).unwrap();
    assert_eq!(settings, "motd=now\nlevel-name=first\n");
}

#[tokio::test]
async fn a_settings_file_made_for_the_level_name_leaves_the_whitelist_as_it_was() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "server.properties", b"level-name=first\n");
    write(&dir, "first/level.dat", b"first");
    let backup = world.auto("a").await;
    fs::remove_file(dir.join("server.properties")).unwrap();

    world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await
        .unwrap();

    let settings = fs::read_to_string(dir.join("server.properties")).unwrap();
    assert!(settings.contains("level-name=first"), "{settings}");
    // The server is of a version that has it on where nothing is said.
    assert!(settings.contains("white-list=true"), "{settings}");
}

#[tokio::test]
async fn a_damaged_backup_changes_nothing() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", &noise(1, 3000));
    write(&dir, "world/region/r.0.0.mca", &noise(2, 600_000));
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"played on");
    let before = all_in(&dir);

    // One piece is not what its name says.
    let pieces = world.home("a").dir().join("auto").join("pieces");
    let folder = fs::read_dir(pieces).unwrap().next().unwrap().unwrap();
    let piece = fs::read_dir(folder.path()).unwrap().next().unwrap();
    fs::write(piece.unwrap().path(), b"not what it was").unwrap();

    let backups = world.backups();
    let failed = backups
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(matches!(failed, Err(Error::BackupDamaged(_))), "{failed:?}");
    assert_same(&all_in(&dir), &before);
    assert!(!world.place.record("a").exists());
    // Nothing was backed up for it either.
    assert_eq!(world.listed("a", Tab::Auto).await.len(), 1);
    let jobs = backups.jobs().borrow().clone();
    assert!(matches!(jobs[0].state, JobState::Failed(_)));

    let unknown = backups
        .restore("a", Tab::Auto, "none", What::World, true)
        .await;
    assert!(
        matches!(unknown, Err(Error::UnknownBackup(_))),
        "{unknown:?}"
    );
    assert_same(&all_in(&dir), &before);
}

/// The files of the pieces that the automatic backups of a server are made of.
fn pieces_of(world: &World, id: &str) -> Vec<PathBuf> {
    let pieces = world.home(id).dir().join("auto").join("pieces");
    let folders = fs::read_dir(pieces).unwrap().map(|entry| entry.unwrap());
    let files = folders.flat_map(|folder| fs::read_dir(folder.path()).unwrap());
    files.map(|entry| entry.unwrap().path()).collect()
}

#[tokio::test]
async fn the_backup_before_holds_the_world_whole_whatever_is_stored_of_it() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", &noise(1, 3000));
    write(&dir, "world/region/r.0.0.mca", &noise(2, 600_000));
    let older = world.auto("a").await;
    let before = pieces_of(&world, "a");
    write(&dir, "world/region/r.0.0.mca", &noise(3, 500_000));
    world.auto("a").await;
    let newer = all_in(&dir);

    // A piece that only the newer world uses is not what its name says, as after
    // a fault of the disk. Its length does not tell.
    let spoiled = pieces_of(&world, "a");
    let spoiled = spoiled
        .iter()
        .find(|piece| !before.contains(piece))
        .unwrap();
    let length = fs::read(spoiled).unwrap().len();
    fs::write(spoiled, vec![0; length]).unwrap();

    let backups = world.backups();
    backups
        .restore("a", Tab::Auto, &older.id, What::World, true)
        .await
        .unwrap();
    let region = fs::read(dir.join("world/region/r.0.0.mca")).unwrap();
    assert_eq!(region, noise(2, 600_000));

    // The only whole copy of the newer world was the one that went.
    let listed = world.listed("a", Tab::Auto).await;
    assert_eq!(listed[0].cause, Cause::BeforeRestore);
    backups
        .restore("a", Tab::Auto, &listed[0].id, What::World, true)
        .await
        .unwrap();
    assert_same(&all_in(&dir), &newer);
}

#[tokio::test]
async fn a_backup_without_a_level_dat_is_not_put_back_as_a_world() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/region/r.0.0.mca", &noise(2, 5000));
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"level");
    let before = all_in(&dir);

    let failed = world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(matches!(failed, Err(Error::NoWorldInBackup)), "{failed:?}");
    assert_same(&all_in(&dir), &before);
    assert_eq!(world.listed("a", Tab::Auto).await.len(), 1);
}

#[tokio::test]
async fn an_automatic_backup_is_not_put_back_as_a_whole_server() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let backup = world.auto("a").await;
    let before = all_in(&dir);

    let failed = world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::Whole, true)
        .await;
    assert!(matches!(failed, Err(Error::BadValue { .. })), "{failed:?}");
    assert_same(&all_in(&dir), &before);
}

#[tokio::test]
async fn asking_for_a_backup_of_a_server_that_has_none_makes_no_backup_folder() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let before = all_in(&dir);

    for (tab, what) in [(Tab::Auto, What::World), (Tab::Manual, What::Whole)] {
        let failed = world.backups().restore("a", tab, "none", what, true).await;
        assert!(matches!(failed, Err(Error::UnknownBackup(_))), "{failed:?}");
    }
    assert_same(&all_in(&dir), &before);
    let backups = world.dir.path().join("home/MinecraftServers/_backups");
    assert!(!backups.exists());
}

#[tokio::test]
async fn without_the_backup_before_nothing_is_changed() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", &noise(1, 3000));
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", &noise(2, 4000));
    let before = all_in(&dir);

    // The drive of the backups is full.
    *world.free.lock().unwrap() = Some(1000);
    let failed = world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(matches!(failed, Err(Error::NoRoom { .. })), "{failed:?}");
    assert_same(&all_in(&dir), &before);
    assert!(!world.place.record("a").exists());
    assert_eq!(world.listed("a", Tab::Auto).await.len(), 1);
}

#[tokio::test]
async fn a_file_held_by_another_program_puts_all_back() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world_nether/level.dat", b"nether");
    write(&dir, "world_nether/DIM-1/region/r.0.0.mca", &noise(1, 9000));
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"played on");
    write(&dir, "world_nether/DIM-1/region/r.0.0.mca", &noise(2, 9000));
    let before = all_in(&dir);

    // Once the first world is about to be exchanged, a file of the second is taken.
    let holding: Arc<Mutex<Vec<File>>> = Arc::default();
    let (taken, file) = (
        holding.clone(),
        dir.join("world_nether/DIM-1/region/r.0.0.mca"),
    );
    world.on_step(move |step| {
        let mut taken = taken.lock().unwrap();
        if step == Step::Swapping && taken.is_empty() {
            taken.push(held(&file));
        }
    });
    let failed = world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(
        matches!(&failed, Err(Error::InUse { name }) if name == "world_nether"),
        "{failed:?}"
    );
    assert_eq!(holding.lock().unwrap().len(), 1);
    holding.lock().unwrap().clear();
    world.on_step(|_| {});

    // Also the world that was exchanged already is the one from before.
    assert_same(&all_in(&dir), &before);
    assert!(!world.place.record("a").exists());
    assert!(matches!(
        world.backups().jobs().borrow()[0].state,
        JobState::Failed(_)
    ));

    // Once it is let go, the same goes through.
    world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await
        .unwrap();
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"level");
    let region = fs::read(dir.join("world_nether/DIM-1/region/r.0.0.mca"));
    assert_eq!(region.unwrap(), noise(1, 9000));
}

#[tokio::test]
async fn a_region_written_late_survives() {
    // After what is there was backed up, when the first world is exchanged
    // already, and after the last look at it where it is.
    for (late, nth) in [(Step::Copied, 1), (Step::Swapping, 2), (Step::Moving, 2)] {
        let world = World::new();
        let dir = world.add("a");
        write(&dir, "world/level.dat", b"level");
        write(&dir, "world_nether/level.dat", b"nether");
        let backup = world.auto("a").await;
        write(&dir, "world/level.dat", b"played on");
        write(&dir, "world_nether/level.dat", b"played on there");
        let before = all_in(&dir);

        let (folder, mut seen) = (dir.clone(), 0);
        world.on_step(move |step| {
            seen += usize::from(step == late);
            if step == late && seen == nth {
                write(&folder, "world_nether/region/r.0.0.mca", b"late");
            }
        });
        let failed = world
            .backups()
            .restore("a", Tab::Auto, &backup.id, What::World, true)
            .await;
        assert!(
            matches!(failed, Err(Error::ChangedOnDisk(_))),
            "{late:?}: {failed:?}"
        );
        let region = fs::read(dir.join("world_nether/region/r.0.0.mca"));
        assert_eq!(region.unwrap(), b"late", "{late:?}");
        // All else is as before, also the world that was exchanged already.
        let now = without(&all_in(&dir), &["world_nether/region"]);
        assert_same(&now, &before);
        assert!(!world.place.record("a").exists());
    }
}

/// Some programs put the time of a file back, and the size is often the same.
#[tokio::test]
async fn what_was_written_late_survives_whatever_its_time_says() {
    let (nether, notes) = ("world_nether/level.dat", "notes.txt");
    for (what, late, nth, path) in [
        (What::World, Step::Copied, 1, nether),
        (What::World, Step::Swapping, 2, nether),
        (What::World, Step::Moving, 2, nether),
        (What::Whole, Step::Copied, 1, nether),
        (What::Whole, Step::Copied, 1, notes),
    ] {
        let world = World::new();
        let dir = world.add("a");
        write(&dir, "world/level.dat", b"level");
        write(&dir, nether, b"nether");
        write(&dir, notes, b"notes");
        let (tab, backup) = match what {
            What::World => (Tab::Auto, world.auto("a").await.id),
            What::Whole => {
                let made = world.backups().manual("a", "").await.unwrap();
                (Tab::Manual, made.info.id)
            }
        };
        for path in ["world/level.dat", nether, notes] {
            write(&dir, path, b"played on");
        }

        let (file, mut seen) = (dir.join(path), 0);
        world.on_step(move |step| {
            seen += usize::from(step == late);
            if step == late && seen == nth {
                let time = fs::metadata(&file).unwrap().modified().unwrap();
                fs::write(&file, b"late edit").unwrap();
                let file = fs::File::options().write(true).open(&file).unwrap();
                file.set_modified(time).unwrap();
            }
        });
        let backups = world.backups();
        let failed = backups.restore("a", tab, &backup, what, true).await;
        assert!(
            matches!(failed, Err(Error::ChangedOnDisk(_))),
            "{what:?} {late:?} {path}: {failed:?}"
        );
        assert_eq!(fs::read(dir.join(path)).unwrap(), b"late edit");
        assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"played on");
    }
}

/// What was given up for the restore was asked of files that stay then.
#[tokio::test]
async fn what_waits_waits_on_if_a_file_was_written_late_or_the_zip_is_not_on_the_disk() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "mods/x.jar", b"x");
    let backup = world.backups().manual("a", "").await.unwrap().info;
    let file = world.place.waits("a", "one", "mod", "mods/x.jar");
    let contents = &world.place.ctx.contents;
    let known = contents.waiting_as("a");
    let restore = || {
        let backups = world.backups();
        let leave = given_up(false, "one");
        backups.restore("a", Tab::Manual, &backup, What::Whole, leave)
    };

    world.unsettled.store(true, Ordering::SeqCst);
    let failed = restore().await;
    assert!(
        matches!(failed, Err(Error::BackupUnsettled(_))),
        "{failed:?}"
    );
    assert_eq!(contents.waiting_as("a"), known);
    world.unsettled.store(false, Ordering::SeqCst);

    // Before the first look, and after it, right before it is moved aside.
    for late in [Step::Copied, Step::Moving] {
        let (jar, mut is_done) = (dir.join("mods/x.jar"), false);
        world.on_step(move |step| {
            if step == late && !std::mem::replace(&mut is_done, true) {
                let time = fs::metadata(&jar).unwrap().modified().unwrap();
                fs::write(&jar, b"y").unwrap();
                let jar = File::options().write(true).open(&jar).unwrap();
                jar.set_modified(time).unwrap();
            }
        });
        let failed = restore().await;
        assert!(
            matches!(failed, Err(Error::ChangedOnDisk(_))),
            "{late:?}: {failed:?}"
        );
        assert_eq!(fs::read(dir.join("mods/x.jar")).unwrap(), b"y");
        assert_eq!(contents.waiting_as("a"), known, "{late:?}");
        assert!(file.is_file(), "{late:?}");
        write(&dir, "mods/x.jar", b"x");
    }

    world.on_step(|_| {});
    restore().await.unwrap();
    assert!(!file.exists());
}

#[tokio::test]
async fn nothing_goes_for_a_restore_if_the_zip_before_it_may_not_be_on_the_disk() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let backup = world.backups().manual("a", "").await.unwrap().info.id;
    write(&dir, "world/level.dat", b"played on");
    let before = all_in(&dir);
    world.unsettled.store(true, Ordering::SeqCst);
    let backups = world.backups();
    let done = backups.restore("a", Tab::Manual, &backup, What::Whole, true);
    let done = done.await;
    assert!(matches!(done, Err(Error::BackupUnsettled(_))), "{done:?}");
    assert_same(&all_in(&dir), &before);
}

/// The world that is there goes by a restore, so what is told of its backup is not
/// taken on trust.
#[tokio::test]
async fn nothing_goes_for_a_restore_until_the_backup_of_it_was_read_back() {
    for times in [1, 2] {
        let world = World::new();
        let dir = world.add("a");
        write(&dir, "world/level.dat", b"level");
        // By its stamp, as it is chosen in the list.
        let backup = world.auto("a").await;
        write(&dir, "world/level.dat", b"played on");
        let before = all_in(&dir);
        let pieces = world.place.ctx.plans.get("a").unwrap().backup.dir.unwrap();
        let pieces = pieces.join("auto/pieces");
        let there = all_in(&pieces);
        let mut done = 0;
        world.on_step(move |step| {
            if step == Step::Copied && done < times {
                done += 1;
                let now = all_in(&pieces);
                let new = now.iter().find(|(name, bytes)| {
                    bytes.is_some() && !there.get(*name).is_some_and(Option::is_some)
                });
                fs::write(pieces.join(new.unwrap().0), b"\0another").unwrap();
            }
        });
        let backups = world.backups();
        let done = backups.restore("a", Tab::Auto, &backup, What::World, true);
        let done = done.await;
        if times == 1 {
            // It is made once more.
            done.unwrap();
            assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"level");
            let made = world.listed("a", Tab::Auto).await;
            assert_eq!(made.len(), 3, "{made:?}");
            continue;
        }
        assert!(matches!(done, Err(Error::BackupDamaged(_))), "{done:?}");
        assert_same(&all_in(&dir), &before);
    }
}

#[tokio::test]
async fn a_world_that_vanished_before_its_turn_does_not_hold_up_the_others() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world_nether/level.dat", b"nether");
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"played on");
    write(&dir, "world_nether/level.dat", b"played on there");

    let (folder, mut seen) = (dir.clone(), 0);
    world.on_step(move |step| {
        seen += usize::from(step == Step::Swapping);
        if step == Step::Swapping && seen == 2 {
            fs::remove_dir_all(folder.join("world_nether")).unwrap();
        }
    });
    let failed = world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(matches!(failed, Err(Error::ChangedOnDisk(_))), "{failed:?}");
    // The world that was exchanged already is back, and nothing is left open.
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"played on");
    assert!(!dir.join(SCRATCH).exists());
    assert!(!world.place.record("a").exists());
    assert!(world.backups().recover().is_empty());
}

#[tokio::test]
async fn a_world_that_vanished_at_its_turn_does_not_hold_up_the_others() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world_nether/level.dat", b"nether");
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"played on");
    write(&dir, "world_nether/level.dat", b"played on there");

    // After the last look at it, before it is moved: nothing of it was moved.
    let (folder, mut seen) = (dir.clone(), 0);
    world.on_step(move |step| {
        seen += usize::from(step == Step::Moving);
        if step == Step::Moving && seen == 2 {
            fs::remove_dir_all(folder.join("world_nether")).unwrap();
        }
    });
    let backups = world.backups();
    let failed = backups.restore("a", Tab::Auto, &backup.id, What::World, true);
    let failed = failed.await;
    assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"played on");
    assert!(!dir.join(SCRATCH).exists());
    assert!(!world.place.record("a").exists());
    assert!(backups.recover().is_empty());
}

#[tokio::test]
async fn a_move_that_is_told_to_have_failed_is_not_taken_for_one_that_did_nothing() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world_nether/level.dat", b"nether");
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"played on");
    write(&dir, "world_nether/level.dat", b"played on there");
    let before = all_in(&dir);

    // As on a drive of the network that did it and whose answer was lost: the
    // second world is aside already when the app moves it there, which fails.
    let (folder, mut seen) = (dir.clone(), 0);
    world.on_step(move |step| {
        seen += usize::from(step == Step::Moving);
        if step == Step::Moving && seen == 2 {
            let aside = folder.join(SCRATCH).join("old/world_nether");
            fs::rename(folder.join("world_nether"), aside).unwrap();
        }
    });
    let backups = world.backups();
    let failed = backups.restore("a", Tab::Auto, &backup.id, What::World, true);
    let failed = failed.await;
    assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
    // It is taken back with the first, not deleted with what was put aside.
    assert_same(&all_in(&dir), &before);
    assert!(!world.place.record("a").exists());
    assert!(backups.recover().is_empty());
}

#[tokio::test]
async fn a_lock_that_is_not_the_games_is_a_file_like_any_other() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world/data/session.lock", b"theirs");
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"played on");
    fs::remove_file(dir.join("world/data/session.lock")).unwrap();

    // It is in the backup, and comes back with it.
    let backups = world.backups();
    let restored = backups.restore("a", Tab::Auto, &backup.id, What::World, true);
    restored.await.unwrap();
    let lock = dir.join("world/data/session.lock");
    assert_eq!(fs::read(&lock).unwrap(), b"theirs");

    // And one that was written late is not deleted with the world it is in.
    let late = lock.clone();
    world.on_step(move |step| {
        if step == Step::Copied {
            fs::write(&late, b"written late").unwrap();
        }
    });
    let failed = backups.restore("a", Tab::Auto, &backup.id, What::World, true);
    let failed = failed.await;
    assert!(matches!(failed, Err(Error::ChangedOnDisk(_))), "{failed:?}");
    assert_eq!(fs::read(&lock).unwrap(), b"written late");

    // Nor is one right in the folder of the server, when all of it goes back.
    let whole = backups.manual("a", "").await.unwrap().info;
    let late = dir.join("session.lock");
    let lock = late.clone();
    world.on_step(move |step| {
        if step == Step::Copied {
            fs::write(&late, b"written late").unwrap();
        }
    });
    let failed = backups.restore("a", Tab::Manual, &whole.id, What::Whole, true);
    let failed = failed.await;
    assert!(matches!(failed, Err(Error::ChangedOnDisk(_))), "{failed:?}");
    assert_eq!(fs::read(&lock).unwrap(), b"written late");
}

#[tokio::test]
async fn a_folder_of_the_user_in_a_world_is_world() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let backup = world.auto("a").await;
    write(&dir, "world/.mcsm-data/own.db", b"theirs");
    // The game's lock says nothing of the world, and may go with it.
    write(&dir, "world/session.lock", b"");

    world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await
        .unwrap();

    assert!(!dir.join("world/.mcsm-data").exists());
    let listed = world.listed("a", Tab::Auto).await;
    let own = world.held("a", Tab::Auto, &listed[0].id, "world/.mcsm-data/own.db");
    assert_eq!(own.as_deref(), Some(&b"theirs"[..]));
}

#[tokio::test]
async fn a_running_server_is_stopped_first_and_stays_off() {
    let world = World::new();
    let dir = world.add_fake("a", "--world --stop-when may-end");
    let asked = world.place.ctx.plans.change("a", |plans| {
        plans.backup.on_stop = true;
        Ok(())
    });
    asked.unwrap();
    world.run("a").await;
    let backup = world.auto("a").await;
    let then = world.held("a", Tab::Auto, &backup.id, "world/level.dat");
    let then = then.unwrap();
    // It goes on playing.
    let start = Instant::now();
    while fs::read(dir.join("world/level.dat")).is_ok_and(|now| now == then) {
        assert!(start.elapsed() < PATIENCE, "it does not save");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let (backups, id) = (world.backups().clone(), backup.id.clone());
    let restoring = tokio::spawn(async move {
        backups
            .restore("a", Tab::Auto, &id, What::World, true)
            .await
    });
    // Whoever backs up a server that was stopped can tell that this stop is none.
    world.until_stage(Stage::Stopping).await;
    world
        .until("a", |state| matches!(state, RunState::Stopping { .. }))
        .await;
    assert_eq!(world.listed("a", Tab::Auto).await.len(), 1);
    fs::write(dir.join("may-end"), "").unwrap();
    restoring.await.unwrap().unwrap();

    assert_eq!(world.state("a"), RunState::Stopped);
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), then);
    assert_eq!(fs::read(dir.join("world/region.mca")).unwrap(), then);
    // What it had saved when it stopped is kept, and only for this.
    let listed = world.listed("a", Tab::Auto).await;
    let causes: Vec<&Cause> = listed.iter().map(|one| &one.cause).collect();
    assert_eq!(causes, [&Cause::BeforeRestore, &Cause::Manual]);
    let last = world.held("a", Tab::Auto, &listed[0].id, "world/level.dat");
    assert_ne!(last.unwrap(), then);

    // It is not started again.
    tokio::time::sleep(WHILE).await;
    assert_eq!(world.state("a"), RunState::Stopped);
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), then);
    assert!(
        world
            .backups()
            .own_stop_over("a", world.last_run("a"))
            .await
    );
}

#[tokio::test]
async fn a_restore_owns_only_the_stop_it_asked_for() {
    let world = World::new();
    let dir = world.add_fake("a", "--world --stop-when may-end");
    world.run("a").await;
    let backup = world.auto("a").await;
    let restore = || {
        let (backups, id) = (world.backups().clone(), backup.id.clone());
        tokio::spawn(async move {
            backups
                .restore("a", Tab::Auto, &id, What::World, true)
                .await
        })
    };
    for by_user in [true, false] {
        if by_user {
            let supervisor = world.place.supervisor.clone();
            tokio::spawn(async move { supervisor.stop("a").await });
            world
                .until("a", |state| matches!(state, RunState::Stopping { .. }))
                .await;
        }
        let run = world.last_run("a");
        let restoring = restore();
        let job = world.until_stage(Stage::Stopping).await;
        world
            .until("a", |state| matches!(state, RunState::Stopping { .. }))
            .await;
        assert_eq!(world.backups().is_own_stop("a", run), !by_user);
        // It is given up before it has backed up anything.
        world.backups().cancel(job);
        restoring.await.unwrap().unwrap_err();
        assert!(!world.backups().own_stop_over("a", run).await);
        fs::write(dir.join("may-end"), "").unwrap();
        world.until("a", |state| state.is_off()).await;
        fs::remove_file(dir.join("may-end")).unwrap();
        if by_user {
            world.run("a").await;
        }
    }
}

#[tokio::test]
async fn a_server_that_is_on_is_stopped_only_if_that_was_said() {
    let world = World::new();
    let dir = world.add_fake("a", "--world");
    world.run("a").await;
    let backup = world.auto("a").await;

    // It was off when the user asked, and nobody said that it may be stopped.
    let backups = world.backups();
    let refused = backups
        .restore("a", Tab::Auto, &backup.id, What::World, false)
        .await;
    assert!(
        matches!(&refused, Err(Error::AlreadyRunning(id)) if id == "a"),
        "{refused:?}"
    );
    assert!(matches!(world.state("a"), RunState::Running { .. }));
    assert!(!dir.join(SCRATCH).exists());
    assert_eq!(world.listed("a", Tab::Auto).await.len(), 1);
    world.place.supervisor.stop("a").await.unwrap();
}

#[tokio::test]
async fn only_the_run_that_was_shown_is_stopped_for_a_restore() {
    let world = World::new();
    world.add_fake("a", "--world");
    world.run("a").await;
    let backup = world.auto("a").await;
    let shown = world.last_run("a");
    world.place.supervisor.stop("a").await.unwrap();
    world.run("a").await;
    let now = world.last_run("a");

    let restore = |run| {
        let leave = MayStop::Run(run);
        let backups = world.backups();
        backups.restore("a", Tab::Auto, &backup.id, What::World, leave)
    };
    let refused = restore(shown).await;
    assert!(
        matches!(&refused, Err(Error::RunSince(id)) if id == "a"),
        "{refused:?}"
    );
    assert!(matches!(world.state("a"), RunState::Running { .. }));
    assert_eq!(world.last_run("a"), now);
    assert_eq!(world.listed("a", Tab::Auto).await.len(), 1);
    restore(now).await.unwrap();
    assert!(world.state("a").is_off());
}

#[tokio::test]
async fn a_backup_that_is_not_there_stops_no_server() {
    let world = World::new();
    world.add_fake("a", "--world");
    world.run("a").await;
    world.auto("a").await;

    for tab in [Tab::Auto, Tab::Manual] {
        let unknown = world
            .backups()
            .restore("a", tab, "none", What::World, true)
            .await;
        assert!(
            matches!(unknown, Err(Error::UnknownBackup(_))),
            "{unknown:?}"
        );
        assert!(matches!(world.state("a"), RunState::Running { .. }));
    }
    world.place.supervisor.stop("a").await.unwrap();
}

#[tokio::test]
async fn a_server_with_an_unfinished_restore_does_not_start() {
    let world = World::new();
    let dir = world.add_fake("a", "");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world_nether/level.dat", b"nether");
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"played on");
    write(&dir, "world_nether/level.dat", b"played on there");
    let before = all_in(&dir);

    // The first world is exchanged. Then a file of it is taken, so that it cannot
    // be put back, and one of the second, so that it cannot go on either.
    let holding: Arc<Mutex<Vec<File>>> = Arc::default();
    let (taken, folder) = (holding.clone(), dir.clone());
    let mut exchanged = 0;
    world.on_step(move |step| {
        exchanged += usize::from(step == Step::Swapping);
        let mut taken = taken.lock().unwrap();
        if exchanged == 2 && taken.is_empty() {
            taken.push(held(&folder.join("world/level.dat")));
            taken.push(held(&folder.join("world_nether/level.dat")));
        }
    });
    let backups = world.backups();
    assert!(!backups.restore_unfinished("a"));
    let failed = backups
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(
        matches!(&failed, Err(Error::RestoreUnfinished(id)) if id == "a"),
        "{failed:?}"
    );
    assert!(backups.restore_unfinished("a"));
    assert_eq!(holding.lock().unwrap().len(), 2);
    assert!(world.place.record("a").exists());
    // The world that was there is kept.
    let aside = dir.join(SCRATCH).join("old/world/level.dat");
    assert_eq!(fs::read(aside).unwrap(), b"played on");

    let refused = world.place.supervisor.start("a", false).await;
    assert!(
        matches!(&refused, Err(StartError::Other(Error::RestoreUnfinished(id))) if id == "a"),
        "{refused:?}"
    );
    assert_eq!(world.state("a"), RunState::Stopped);
    // Nor is another backup put back over it.
    let again = backups
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(
        matches!(again, Err(Error::RestoreUnfinished(_))),
        "{again:?}"
    );

    holding.lock().unwrap().clear();
    world.on_step(|_| {});
    let recovered = backups.recover();
    assert!(
        matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
        "{recovered:?}"
    );
    assert_same(&all_in(&dir), &before);
    assert!(!world.place.record("a").exists());
    assert!(!backups.restore_unfinished("a"));
    // There is nothing more to put back.
    assert!(backups.recover().is_empty());

    world.run("a").await;
    world.place.supervisor.stop("a").await.unwrap();
}

#[tokio::test]
async fn a_folder_of_that_name_that_is_not_the_apps_is_left_alone() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let backup = world.auto("a").await;
    // The user keeps a world there.
    write(&dir, ".MCSM-RESTORE/world/level.dat", b"theirs");
    // And with another server it is a file.
    let other = world.add("b");
    write(&other, "world/level.dat", b"level");
    let other_backup = world.auto("b").await;
    write(&other, SCRATCH, b"theirs");
    let before = (all_in(&dir), all_in(&other));

    // At two starts of the app.
    let backups = world.backups();
    for _ in 0..2 {
        let recovered = backups.recover();
        assert!(recovered.is_empty(), "{recovered:?}");
    }
    // No backup is unpacked there, and that it cannot be removes nothing.
    for (id, backup) in [("a", &backup.id), ("b", &other_backup.id)] {
        let refused = backups
            .restore(id, Tab::Auto, backup, What::World, true)
            .await;
        assert!(
            matches!(&refused, Err(Error::Exists { name }) if name == SCRATCH),
            "{id}: {refused:?}"
        );
    }
    assert_same(&all_in(&dir), &before.0);
    assert_same(&all_in(&other), &before.1);

    // Nor does anything go that has a name the app uses there: without the
    // app's mark it is the user's, here the only copy of a world.
    write(&dir, ".MCSM-RESTORE/new/world/level.dat", b"theirs too");
    write(&dir, ".MCSM-RESTORE/settled", b"\n");
    let theirs = all_in(&dir);
    assert!(backups.recover().is_empty());
    assert_same(&all_in(&dir), &theirs);

    // With the mark, what the app unpacked there goes, by its name, and all
    // else stays.
    let mark = "8e5a4b0e-3f0b-4c57-9d0c-6a1f5a1f0c11";
    fs::write(dir.join(".MCSM-RESTORE/id"), mark).unwrap();
    let recovered = backups.recover();
    assert!(
        matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
        "{recovered:?}"
    );
    assert_same(&all_in(&dir), &before.0);
    assert!(backups.recover().is_empty());
}

/// The server `a`, whose world and nether a restore was exchanging when the
/// program ended: the first is the one of the backup, the second not yet. Returns
/// its folder, the backup and how the folder was before.
async fn broken_off(world: &World, level: &str) -> (PathBuf, BackupInfo, Snapshot) {
    let dir = world.add("a");
    let nether = format!("{level}_nether");
    let settings = format!("level-name={level}\n");
    write(&dir, "server.properties", settings.as_bytes());
    write(&dir, &format!("{level}/level.dat"), b"level");
    write(&dir, &format!("{nether}/level.dat"), b"nether");
    let backup = world.auto("a").await;
    write(&dir, &format!("{level}/level.dat"), b"played on");
    write(&dir, &format!("{nether}/level.dat"), b"played on there");
    let before = all_in(&dir);

    let mut exchanged = 0;
    world.on_step(move |step| {
        exchanged += usize::from(step == Step::Swapping);
        assert!(exchanged < 2, "the program ends here");
    });
    let backups = world.backups();
    let ended = backups
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(ended.is_err());
    world.on_step(|_| {});
    let aside = dir.join(SCRATCH).join("old").join(level);
    assert_eq!(fs::read(aside.join("level.dat")).unwrap(), b"played on");
    // The record and the folder name the same restore.
    let record = fs::read(world.place.record("a")).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
    let mark = fs::read_to_string(dir.join(SCRATCH).join("id")).unwrap();
    assert_eq!(record["id"], mark.as_str());
    (dir, backup, before)
}

#[tokio::test]
async fn a_folder_that_cannot_be_opened_keeps_its_record() {
    let world = World::new();
    let (dir, _, _) = broken_off(&world, "world").await;
    // The exchange is noted as done, and another program has the folder open.
    let file = world.place.record("a");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    record["done"] = true.into();
    fs::write(&file, record.to_string()).unwrap();
    let mut theirs = OpenOptions::new();
    let theirs = theirs
        .read(true)
        .share_mode(0)
        .custom_flags(BACKUP_SEMANTICS);
    let theirs = theirs.open(dir.join(SCRATCH)).unwrap();

    // What was put aside is still there, and so the record stays that it is of.
    let backups = world.backups();
    backups.recover();
    assert!(dir.join(SCRATCH).join("old/world/level.dat").exists());
    assert!(file.exists(), "the record is forgotten");

    // Once it is let go, the next try finds all as it was and clears it.
    drop(theirs);
    assert!(backups.recover().is_empty());
    assert!(!dir.join(SCRATCH).exists());
    assert!(!file.exists());
}

/// The server `a` with files and folders that a whole backup holds, all of them
/// changed since. Returns its folder, the backup and how the folder is now.
async fn changed_since_whole(world: &World) -> (PathBuf, BackupInfo, Snapshot) {
    let dir = world.add("a");
    write(&dir, "a.yml", b"then");
    write(&dir, "plugins/a.jar", b"plugin");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "zz.txt", b"then");
    let backup = world.backups().manual("a", "").await.unwrap().info;
    write(&dir, "a.yml", b"now");
    write(&dir, "plugins/b.jar", b"another");
    write(&dir, "server.jar", b"another jar");
    write(&dir, "server.properties", b"motd=now\n");
    write(&dir, "world/level.dat", b"played on");
    write(&dir, "zz.txt", b"now");
    let before = all_in(&dir);
    (dir, backup, before)
}

#[tokio::test]
async fn a_whole_restore_that_is_broken_off_is_taken_back() {
    // After the first file, in the middle, and after the last file: files that
    // were there take the place of those that go, under the same name.
    let mut ends = 0;
    for nth in 2.. {
        let world = World::new();
        let (dir, backup, before) = changed_since_whole(&world).await;
        let mut exchanged = 0;
        world.on_step(move |step| {
            exchanged += usize::from(step == Step::Swapping);
            assert!(exchanged < nth, "the program ends here");
        });
        let backups = world.backups();
        let ended = backups.restore("a", Tab::Manual, &backup.id, What::Whole, true);
        if ended.await.is_ok() {
            break;
        }
        world.on_step(|_| {});
        ends += 1;

        let recovered = backups.recover();
        assert!(
            matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
            "{nth}: {recovered:?}"
        );
        assert_same(&all_in(&dir), &before);
        assert!(!world.place.record("a").exists(), "{nth}");
    }
    // The two files and the folder before `world`, and the file after it.
    assert!(ends >= 5, "{ends}");
}

/// The server `a`, whose world has a link in it and was played on since its
/// backup. The link stays, so what else is in the world is exchanged name by
/// name: files among it, each in the place of one that goes. Returns its folder,
/// the backup and how the folder is now.
async fn with_a_link_in_the_world(world: &World) -> (PathBuf, BackupInfo, Snapshot) {
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world/region/r.0.0.mca", b"region");
    write(&dir, "world/uid.dat", b"uid");
    let elsewhere = world.dir.path().join("elsewhere");
    write(&elsewhere, "map.png", b"theirs");
    junction(&dir.join("world/maps"), &elsewhere);
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"played on");
    write(&dir, "world/region/r.0.0.mca", b"played on there");
    write(&dir, "world/uid.dat", b"another");
    // The lock of the game is in no backup, and goes like the others.
    write(&dir, "world/session.lock", b"");
    let before = all_in(&dir);
    (dir, backup, before)
}

#[tokio::test]
async fn a_file_written_late_in_a_world_with_a_link_survives() {
    let world = World::new();
    let (dir, backup, _) = with_a_link_in_the_world(&world).await;
    // The last of its files is written when the first is exchanged already.
    let (late, mut seen) = (dir.join("world/uid.dat"), 0);
    world.on_step(move |step| {
        seen += usize::from(step == Step::Swapping);
        if step == Step::Swapping && seen == 2 {
            fs::write(&late, b"written late").unwrap();
        }
    });
    let backups = world.backups();
    let failed = backups.restore("a", Tab::Auto, &backup.id, What::World, true);
    let failed = failed.await;
    assert!(matches!(failed, Err(Error::ChangedOnDisk(_))), "{failed:?}");
    let read = |name: &str| fs::read(dir.join(name)).unwrap();
    assert_eq!(read("world/uid.dat"), b"written late");
    assert_eq!(read("world/level.dat"), b"played on");
    assert!(!world.place.record("a").exists());
}

#[tokio::test]
async fn a_world_with_a_link_in_it_is_taken_back_file_by_file() {
    let mut ends = 0;
    for nth in 2.. {
        let world = World::new();
        let (dir, backup, before) = with_a_link_in_the_world(&world).await;

        let mut exchanged = 0;
        world.on_step(move |step| {
            exchanged += usize::from(step == Step::Swapping);
            assert!(exchanged < nth, "the program ends here");
        });
        let backups = world.backups();
        let ended = backups.restore("a", Tab::Auto, &backup.id, What::World, true);
        if ended.await.is_ok() {
            break;
        }
        world.on_step(|_| {});
        ends += 1;

        // A file put by hand where one came is not taken for it, and holds up
        // nothing: it is kept beside the one from before.
        let came = dir.join("world/level.dat");
        let aside = dir.join("level.dat-aside");
        fs::rename(&came, &aside).unwrap();
        fs::write(&came, b"theirs").unwrap();

        let recovered = backups.recover();
        assert!(
            matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
            "{nth}: {recovered:?}"
        );
        let kept = dir.join("world/level.dat.edited");
        assert_eq!(fs::read(&kept).unwrap(), b"theirs", "{nth}");
        fs::remove_file(kept).unwrap();
        fs::remove_file(aside).unwrap();
        assert_same(&all_in(&dir), &before);
        assert!(!world.place.record("a").exists(), "{nth}");
    }
    assert_eq!(ends, 3);
}

#[tokio::test]
async fn a_whole_restore_that_fails_late_is_taken_back_at_once() {
    let world = World::new();
    let (dir, backup, before) = changed_since_whole(&world).await;
    // Once all is backed up, a file of the world is taken: the files before it
    // are exchanged by then.
    let holding: Arc<Mutex<Vec<File>>> = Arc::default();
    let (taken, file) = (holding.clone(), dir.join("world/level.dat"));
    world.on_step(move |step| {
        let mut taken = taken.lock().unwrap();
        if step == Step::Swapping && taken.is_empty() {
            taken.push(held(&file));
        }
    });
    let backups = world.backups();
    let failed = backups.restore("a", Tab::Manual, &backup.id, What::Whole, true);
    let failed = failed.await;
    assert!(
        matches!(&failed, Err(Error::InUse { name }) if name == "world"),
        "{failed:?}"
    );
    holding.lock().unwrap().clear();
    world.on_step(|_| {});
    assert_same(&all_in(&dir), &before);
    assert!(!world.place.record("a").exists());
    assert!(backups.recover().is_empty());
}

/// Fails unless `recover` tells that the server `a` cannot be made whole.
#[track_caller]
fn assert_unfinished(recovered: &[(String, mcsm_core::Result<()>)]) {
    assert!(
        matches!(recovered, [(id, Err(Error::RestoreUnfinished(_)))] if id == "a"),
        "{recovered:?}"
    );
}

#[tokio::test]
async fn a_world_that_was_played_on_after_it_came_is_kept_beside_the_one_from_before() {
    let world = World::new();
    let (dir, _, before) = broken_off(&world, "world").await;
    // The server ran without the app before the app was started again.
    write(&dir, "world/region/r.0.0.mca", b"built since");

    let recovered = world.backups().recover();
    assert!(matches!(&recovered[..], [(id, Ok(()))] if id == "a"));
    let kept = dir.join("world.edited");
    assert_eq!(
        fs::read(kept.join("region/r.0.0.mca")).unwrap(),
        b"built since"
    );
    assert_eq!(fs::read(kept.join("level.dat")).unwrap(), b"level");
    fs::remove_dir_all(kept).unwrap();
    assert_same(&all_in(&dir), &before);
    assert!(!world.place.record("a").exists());
}

#[tokio::test]
async fn a_world_whose_old_one_is_gone_from_aside_is_as_it_is_and_holds_up_nothing() {
    let world = World::new();
    let (dir, backup, _) = broken_off(&world, "world").await;
    // The world that was put aside is gone, and what came is in its place.
    fs::remove_dir_all(dir.join(SCRATCH).join("old/world")).unwrap();

    // Nothing is left to put back for it, so nothing is done with it. The rest
    // is as before, and the server is one like any other.
    let backups = world.backups();
    let recovered = backups.recover();
    assert!(
        matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
        "{recovered:?}"
    );
    let read = |name: &str| fs::read(dir.join(name)).unwrap();
    assert_eq!(read("world/level.dat"), b"level");
    assert_eq!(read("world_nether/level.dat"), b"played on there");
    assert!(!dir.join(SCRATCH).exists());
    assert!(!world.place.record("a").exists());
    assert!(backups.recover().is_empty());
    backups
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await
        .unwrap();
    assert_eq!(read("world_nether/level.dat"), b"nether");
}

#[tokio::test]
async fn without_the_folder_of_the_app_nothing_is_put_back_and_that_is_told_once() {
    let world = World::new();
    let (dir, backup, _) = broken_off(&world, "world").await;
    let backups = world.backups();
    // The one way out by hand: without the folder nothing can be put back any
    // more. That is told once, and then the server is one like any other.
    fs::remove_dir_all(dir.join(SCRATCH)).unwrap();
    let left = all_in(&dir);
    assert!(backups.restore_unfinished("a"));
    assert_unfinished(&backups.recover());
    assert!(!world.place.record("a").exists());
    // Told of, and then so no more.
    assert!(!backups.restore_unfinished("a"));
    assert!(backups.recover().is_empty());
    assert_same(&all_in(&dir), &left);
    backups
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await
        .unwrap();
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"level");
}

#[tokio::test]
async fn what_another_restore_left_is_not_taken_for_this_one() {
    for done in [false, true] {
        let world = World::new();
        let (dir, _, _) = broken_off(&world, "world").await;
        // Another folder is in the place of the server's by now, in which another
        // restore put something aside.
        fs::write(dir.join(SCRATCH).join("id"), "of another").unwrap();
        if done {
            let record = world.place.record("a");
            let text = fs::read_to_string(&record).unwrap();
            assert!(text.contains(r#""done":false"#));
            fs::write(record, text.replace(r#""done":false"#, r#""done":true"#)).unwrap();
        }
        let left = all_in(&dir);

        for _ in 0..2 {
            assert_unfinished(&world.backups().recover());
            assert_same(&all_in(&dir), &left);
            assert!(world.place.record("a").exists());
            let started = world.place.supervisor.start("a", false).await;
            assert!(
                matches!(started, Err(StartError::Other(Error::RestoreUnfinished(_)))),
                "{done}: {started:?}"
            );
        }
    }
}

#[tokio::test]
async fn what_is_put_aside_without_a_record_keeps_the_server_off() {
    let world = World::new();
    let (dir, backup, _) = broken_off(&world, "world").await;
    fs::remove_file(world.place.record("a")).unwrap();
    let left = all_in(&dir);

    // Whoever is asked says the same, also after it could not be made whole twice.
    let backups = world.backups();
    for _ in 0..3 {
        let started = world.place.supervisor.start("a", false).await;
        assert!(
            matches!(started, Err(StartError::Other(Error::RestoreUnfinished(_)))),
            "{started:?}"
        );
        assert_unfinished(&backups.recover());
    }
    let again = backups
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(
        matches!(again, Err(Error::RestoreUnfinished(_))),
        "{again:?}"
    );
    assert_same(&all_in(&dir), &left);
}

#[tokio::test]
async fn a_world_put_there_by_hand_is_kept_beside_the_one_from_before() {
    let world = World::new();
    let (dir, _, before) = broken_off(&world, "world").await;
    // Where the world of the backup was moved to, the user has put another since.
    let elsewhere = world.dir.path().join("elsewhere");
    fs::rename(dir.join("world"), &elsewhere).unwrap();
    write(&dir, "world/level.dat", b"theirs");

    // It is not deleted with what was unpacked, and it holds up nothing.
    let backups = world.backups();
    let recovered = backups.recover();
    assert!(
        matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
        "{recovered:?}"
    );
    let kept = dir.join("world.edited");
    assert_eq!(fs::read(kept.join("level.dat")).unwrap(), b"theirs");
    fs::remove_dir_all(kept).unwrap();
    assert_same(&all_in(&dir), &before);
    assert!(!world.place.record("a").exists());
    assert!(backups.recover().is_empty());
    assert_eq!(fs::read(elsewhere.join("level.dat")).unwrap(), b"level");
}

#[tokio::test]
async fn settings_that_someone_wrote_meanwhile_are_kept_beside_the_old_ones() {
    let world = World::new();
    let (dir, _, before) = broken_off(&world, "world").await;
    // The restore had written the settings anew when it ended, and someone has
    // written them since: they are neither as they were nor as it wrote them.
    let file = world.place.record("a");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    record["files"] = serde_json::json!([{
        "name": "server.properties",
        "before": b"level-name=world\n",
        "after": b"level-name=other\n",
    }]);
    fs::write(&file, record.to_string()).unwrap();
    write(&dir, "server.properties", b"level-name=other\nmotd=mine\n");
    // A name that is taken is not written over.
    write(&dir, "server.properties.edited", b"theirs");

    let recovered = world.backups().recover();
    assert!(
        matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
        "{recovered:?}"
    );
    // The folder is whole: the worlds and the settings are those from before.
    let written = [
        "server.properties",
        "server.properties.edited",
        "server.properties.edited-2",
    ];
    let rest = |all: &Snapshot| without(all, &written);
    assert_same(&rest(&all_in(&dir)), &rest(&before));
    let read = |name: &str| fs::read(dir.join(name)).unwrap();
    assert_eq!(read(written[0]), b"level-name=world\n");
    assert_eq!(read(written[1]), b"theirs");
    assert_eq!(read(written[2]), b"level-name=other\nmotd=mine\n");
}

#[tokio::test]
async fn the_folders_on_the_way_stay_what_they_are_while_a_world_is_moved() {
    let world = World::new();
    let (dir, backup, before) = broken_off(&world, "worlds/main").await;
    // Whenever something is about to be moved, the folder that the worlds are in
    // is to make room for a link.
    let (worlds, away) = (dir.join("worlds"), dir.join("worlds-then"));
    let tried = Arc::new(Mutex::new(Vec::new()));
    let seen = tried.clone();
    world.on_step(move |step| {
        if step == Step::Moving {
            let gave_way = fs::rename(&worlds, &away).is_ok();
            if gave_way {
                fs::rename(&away, &worlds).unwrap();
            }
            seen.lock().unwrap().push(gave_way);
        }
    });
    let tried = move || std::mem::take(&mut *tried.lock().unwrap());

    // Back: what came, and what was put aside.
    let backups = world.backups();
    let recovered = backups.recover();
    assert!(
        matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
        "{recovered:?}"
    );
    assert_same(&all_in(&dir), &before);
    assert_eq!(tried(), [false, false]);

    // And there: the world and its nether.
    let restored = backups.restore("a", Tab::Auto, &backup.id, What::World, true);
    restored.await.unwrap();
    assert_eq!(
        fs::read(dir.join("worlds/main/level.dat")).unwrap(),
        b"level"
    );
    assert_eq!(tried(), [false, false]);
}

#[tokio::test]
async fn a_restore_is_not_taken_back_through_a_link() {
    let world = World::new();
    let (dir, _, _) = broken_off(&world, "worlds/main").await;
    let backups = world.backups();
    let elsewhere = world.dir.path().join("elsewhere");
    write(&elsewhere, "main/level.dat", b"theirs");
    let theirs = all_in(&elsewhere);

    // The folder that the worlds are in leads somewhere else by now. Nothing
    // goes through it, and it holds up nothing: the link is kept beside, and
    // the world from before is back in a folder of that name.
    let (worlds, kept) = (dir.join("worlds"), dir.join("worlds-then"));
    fs::rename(&worlds, &kept).unwrap();
    junction(&worlds, &elsewhere);
    let recovered = backups.recover();
    assert!(
        matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
        "{recovered:?}"
    );
    assert_same(&all_in(&elsewhere), &theirs);
    let now = all_in(&dir);
    assert!(now.contains_key("worlds.edited (link)"), "{:?}", now.keys());
    assert!(!fs::symlink_metadata(&worlds).unwrap().is_symlink());
    let back = fs::read(worlds.join("main/level.dat")).unwrap();
    assert_eq!(back, b"played on");
    // What the user moved away with the folder is where it was moved to.
    let read = |name: &str| fs::read(kept.join(name)).unwrap();
    assert_eq!(read("main/level.dat"), b"level");
    assert_eq!(read("main_nether/level.dat"), b"played on there");
    assert!(!dir.join(SCRATCH).exists());
    assert!(!world.place.record("a").exists());
}

#[tokio::test]
async fn a_restore_is_not_taken_back_through_a_link_in_the_folder_of_the_app() {
    let world = World::new();
    let (dir, _, before) = broken_off(&world, "worlds/main").await;
    let backups = world.backups();
    let elsewhere = world.dir.path().join("elsewhere");
    write(&elsewhere, "main/level.dat", b"theirs");
    let theirs = all_in(&elsewhere);
    let refused = |what: &str| {
        let left = all_in(&dir);
        let recovered = backups.recover();
        assert!(
            matches!(recovered.as_slice(), [(id, Err(_))] if id == "a"),
            "{what}: {recovered:?}"
        );
        assert_eq!(differences(&all_in(&dir), &left), Vec::<String>::new());
        assert_eq!(
            differences(&all_in(&elsewhere), &theirs),
            Vec::<String>::new()
        );
    };

    // The folder of what was put aside leads somewhere else by now.
    let (old, kept) = (dir.join(SCRATCH).join("old"), dir.join("old-then"));
    fs::rename(&old, &kept).unwrap();
    junction(&old, &elsewhere);
    refused("what was put aside");
    fs::remove_dir(&old).unwrap();
    fs::rename(&kept, &old).unwrap();

    // The file that has the moves on the disk is made anew, not written through
    // one that is there.
    let own = world.dir.path().join("own.txt");
    fs::write(&own, "theirs").unwrap();
    fs::hard_link(&own, dir.join(SCRATCH).join("settled")).unwrap();
    let recovered = backups.recover();
    assert!(
        matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
        "{recovered:?}"
    );
    assert_same(&all_in(&dir), &before);
    assert_eq!(fs::read(&own).unwrap(), b"theirs");
}

#[tokio::test]
async fn nothing_else_is_done_with_a_server_whose_restore_is_unfinished() {
    let world = World::new();
    let (dir, _, before) = broken_off(&world, "world").await;
    let left = all_in(&dir);
    let listed = world.listed("a", Tab::Auto).await;

    let backups = world.backups();
    let refused = |result: mcsm_core::Result<()>| {
        assert!(
            matches!(&result, Err(Error::RestoreUnfinished(id)) if id == "a"),
            "{result:?}"
        );
    };
    // Its worlds may not be of one time, and what is put aside may be only in
    // the backups there are.
    refused(backups.auto("a", Cause::Manual).await.map(drop));
    refused(backups.manual("a", "").await.map(drop));
    let supervisor = &world.place.supervisor;
    refused(supervisor.change_files("a", None, |_, _| Ok(())));
    assert_same(&all_in(&dir), &left);
    assert_eq!(world.listed("a", Tab::Auto).await, listed);
    assert!(world.listed("a", Tab::Manual).await.is_empty());

    // It can be made whole without starting the app anew, and then all of it
    // is possible again.
    let recovered = backups.recover();
    assert!(
        matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
        "{recovered:?}"
    );
    assert_same(&all_in(&dir), &before);
    world.auto("a").await;
    supervisor.change_files("a", None, |_, _| Ok(())).unwrap();
}

#[tokio::test]
async fn nothing_is_written_for_the_user_from_before_it_is_told_what_is_exchanged() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"played on");

    // While what is there is backed up, which is before anything is written
    // down: what is written now would be in neither.
    let ctx = world.place.ctx.clone();
    let supervisor = world.place.supervisor.clone();
    let refused = Arc::new(Mutex::new(Vec::new()));
    let told = refused.clone();
    world.on_step(move |step| {
        if step == Step::Copying {
            let to_write = ctx.store.with_server_to_write("a", |_| Ok(()));
            let changed = ctx.store.change("a", |config| config.memory_mb += 1);
            let files = supervisor.change_files("a", None, |_, _| Ok(()));
            let all = [to_write, changed, files]
                .map(|one| matches!(one, Err(Error::RestoreUnfinished(id)) if id == "a"));
            told.lock().unwrap().push(all);
        }
    });
    let backups = world.backups();
    let restored = backups.restore("a", Tab::Auto, &backup.id, What::World, true);
    restored.await.unwrap();
    assert_eq!(*refused.lock().unwrap(), [[true; 3]]);
    // And once it is over all of them write again.
    let store = &world.place.ctx.store;
    store.with_server_to_write("a", |_| Ok(())).unwrap();
    store.change("a", |config| config.memory_mb += 1).unwrap();
}

#[tokio::test]
async fn a_world_with_a_name_of_the_apps_own_is_not_exchanged() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "server.properties", b"level-name=.mcsm-world\n");
    write(&dir, ".mcsm-world/level.dat", b"level");
    let backup = world.auto("a").await;
    write(&dir, ".mcsm-world/level.dat", b"played on");
    let before = all_in(&dir);

    // Its record could not be read again, so nothing is written down or moved.
    let refused = world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(
        matches!(&refused, Err(Error::BadName(name)) if name == ".mcsm-world"),
        "{refused:?}"
    );
    assert_same(&all_in(&dir), &before);
    assert!(!world.place.record("a").exists());
}

#[tokio::test]
async fn a_world_that_is_a_link_is_refused() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let backup = world.auto("a").await;
    write(&dir, "world/level.dat", b"played on");

    // A world that came later, and is somewhere else.
    let elsewhere = world.dir.path().join("elsewhere");
    write(&elsewhere, "level.dat", b"theirs");
    junction(&dir.join("world_nether"), &elsewhere);
    let before = all_in(&dir);
    let backups = world.backups();
    let refused = backups
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(
        matches!(&refused, Err(Error::WorldIsLink(name)) if name == "world_nether"),
        "{refused:?}"
    );
    assert_same(&all_in(&dir), &before);
    assert_eq!(fs::read(elsewhere.join("level.dat")).unwrap(), b"theirs");
    fs::remove_dir(dir.join("world_nether")).unwrap();

    // The world of the backup itself is somewhere else by now.
    let moved = world.dir.path().join("moved");
    fs::rename(dir.join("world"), &moved).unwrap();
    junction(&dir.join("world"), &moved);
    let before = all_in(&dir);
    let refused = backups
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(
        matches!(&refused, Err(Error::WorldIsLink(name)) if name == "world"),
        "{refused:?}"
    );
    assert_same(&all_in(&dir), &before);
    assert_eq!(fs::read(moved.join("level.dat")).unwrap(), b"played on");
    assert_eq!(world.listed("a", Tab::Auto).await.len(), 1);
}

#[tokio::test]
async fn what_a_whole_backup_went_without_stays_as_it_is() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "plugins/Perms/data.db", b"then");
    write(&dir, "plugins/Perms/config.yml", b"then");
    // The first one makes the folder of the backups.
    world.backups().manual("a", "").await.unwrap();

    // A plugin of the running server keeps its file to itself.
    let made = {
        let home = world.home("a");
        let _held = held(&dir.join("plugins/Perms/data.db"));
        let cancel = CancellationToken::new();
        let progress = Progress {
            on: &|_, _| {},
            cancel: &cancel,
        };
        let worlds = world::find(&dir, "world").unwrap();
        let (server, at) = (world.server("a"), SystemTime::now());
        let cause = Cause::Manual;
        home.back_up_whole(&server, &worlds, true, cause, "", at, None, &progress)
            .unwrap()
    };
    assert_eq!(made.left_out, ["plugins/Perms/data.db"]);

    write(&dir, "plugins/Perms/data.db", b"now");
    write(&dir, "plugins/Perms/config.yml", b"now");
    write(&dir, "plugins/Other/x.yml", b"now");
    // And links, which no backup follows.
    let elsewhere = world.dir.path().join("elsewhere");
    write(&elsewhere, "tile.png", b"theirs");
    junction(&dir.join("plugins/web"), &elsewhere);
    junction(&dir.join("maps"), &elsewhere);

    world
        .backups()
        .restore("a", Tab::Manual, &made.info.id, What::Whole, true)
        .await
        .unwrap();

    let read = |at: &str| fs::read(dir.join(at)).unwrap();
    assert_eq!(read("plugins/Perms/data.db"), b"now");
    assert_eq!(read("plugins/Perms/config.yml"), b"then");
    assert!(!dir.join("plugins/Other").exists());
    for link in ["plugins/web", "maps"] {
        let kind = fs::symlink_metadata(dir.join(link)).unwrap().file_type();
        assert!(kind.is_symlink(), "{link}");
    }
    assert_eq!(fs::read(elsewhere.join("tile.png")).unwrap(), b"theirs");
    assert!(!dir.join(SCRATCH).exists());
    assert!(!world.place.record("a").exists());
}

/// A zip in the folder of the whole backups that says of itself what `like` does.
fn forge(world: &World, like: &str, files: &[(&str, &[u8])]) -> String {
    let manual = world.home("a").dir().join("manual");
    let ours = File::open(manual.join(like)).unwrap();
    let comment = ZipArchive::new(ours).unwrap().comment().to_vec();
    let name = "forged.zip";
    let mut zip = ZipWriter::new(File::create(manual.join(name)).unwrap());
    for (path, bytes) in files {
        if let Some(folder) = path.strip_suffix('/') {
            zip.add_directory(folder, SimpleFileOptions::default())
                .unwrap();
        } else {
            zip.start_file(*path, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
    }
    zip.set_raw_comment(comment.into()).unwrap();
    zip.finish().unwrap();
    name.to_string()
}

#[tokio::test]
async fn the_names_the_app_keeps_are_its_own_in_any_case() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let ours = world.backups().manual("a", "").await.unwrap().info;
    let before = fs::read(dir.join("eula.txt")).unwrap();

    let mut theirs = config("b", "-Dtheirs=1");
    theirs.name = "theirs".to_string();
    theirs.game = "1.21".to_string();
    let theirs = serde_json::to_vec(&theirs).unwrap();
    let forged = forge(
        &world,
        &ours.id,
        &[
            ("world/", b""),
            ("world/level.dat", b"theirs"),
            ("server.jar", b"their jar"),
            ("SERVER.JSON", &theirs),
            ("Eula.TXT", b"theirs"),
            (".MCSM-Restore/", b""),
            (".MCSM-Restore/old/", b""),
            (".MCSM-Restore/old/x", b"theirs"),
        ],
    );
    world
        .backups()
        .restore("a", Tab::Manual, &forged, What::Whole, true)
        .await
        .unwrap();

    assert_eq!(fs::read(dir.join("server.jar")).unwrap(), b"their jar");
    assert_eq!(fs::read(dir.join("eula.txt")).unwrap(), before);
    assert!(!dir.join(SCRATCH).exists());
    let names: Vec<String> = all_in(&dir).into_keys().collect();
    let expected = [
        "eula.txt",
        "server.jar",
        "server.json",
        "world",
        "world/level.dat",
    ];
    assert_eq!(names, expected);
    let config = world.server("a").config;
    assert_eq!((config.id.as_str(), config.name.as_str()), ("a", "서버 a"));
    assert_eq!(
        (config.game.as_str(), config.jvm_args.as_str()),
        ("1.21", "")
    );

    // One whose `server.json` says nothing that can be started is not put back.
    let before = all_in(&dir);
    let starting = |file: &str| {
        let mut config = fake::config("a", "");
        config.launch = LaunchSpec::Jar {
            file: file.to_string(),
        };
        serde_json::to_vec(&config).unwrap()
    };
    let broken = [
        b"{}".to_vec(),
        // Out of the folder, an option of Java, and what the backup does not hold.
        starting("../server.jar"),
        starting("-server.jar"),
        starting("other.jar"),
    ];
    for broken in &broken {
        let forged = forge(
            &world,
            &ours.id,
            &[
                ("world/", b""),
                ("world/level.dat", b"again"),
                ("server.jar", b"again"),
                ("-server.jar", b"again"),
                ("server.json", broken),
            ],
        );
        let refused = world
            .backups()
            .restore("a", Tab::Manual, &forged, What::Whole, true)
            .await;
        assert!(
            matches!(&refused, Err(Error::BackupDamaged(name)) if name == "server.json"),
            "{refused:?}"
        );
        assert_same(&all_in(&dir), &before);
    }
}

#[tokio::test]
async fn a_backup_made_for_a_cause_this_version_does_not_know_is_put_back() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let auto = world.auto("a").await;
    let whole = world.backups().manual("a", "").await.unwrap().info;

    // A later version of the app made them, for causes it has names for.
    let home = world.place.ctx.plans.get("a").unwrap().backup.dir.unwrap();
    let list = home.join("auto/lists").join(format!("{}.json", auto.id));
    let text = fs::read_to_string(&list).unwrap();
    let (_, body) = text.split_once(r#"","list":"#).unwrap();
    let body = body.strip_suffix('}').unwrap();
    let later = r#""cause":{"before_update":{"to":"27.1"}}"#;
    assert!(body.contains(r#""cause":"manual""#));
    let body = body.replace(r#""cause":"manual""#, later);
    let hash: String = Sha256::digest(body.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    fs::write(&list, format!(r#"{{"sha256":"{hash}","list":{body}}}"#)).unwrap();
    // Of the same length, so that the zip stays one.
    let zip = home.join("manual").join(&whole.id);
    let mut bytes = fs::read(&zip).unwrap();
    let (old, new) = (br#""cause":"manual""#, br#""cause":"update""#);
    let at = bytes.windows(old.len()).position(|part| part == old);
    let at = at.unwrap();
    bytes[at..at + new.len()].copy_from_slice(new);
    fs::write(&zip, bytes).unwrap();

    let overview = world.backups().overview("a").await.unwrap();
    for (listing, id) in [(&overview.auto, &auto.id), (&overview.manual, &whole.id)] {
        assert_eq!(listing.unreadable, 0);
        assert_eq!(listing.backups.len(), 1);
        assert_eq!(&listing.backups[0].id, id);
        assert_ne!(listing.backups[0].cause, Cause::Manual);
    }
    assert_ne!(
        overview.auto.backups[0].cause,
        overview.manual.backups[0].cause
    );

    write(&dir, "world/level.dat", b"played on");
    let backups = world.backups();
    backups
        .restore("a", Tab::Auto, &auto.id, What::World, true)
        .await
        .unwrap();
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"level");
    write(&dir, "world/level.dat", b"played on");
    backups
        .restore("a", Tab::Manual, &whole.id, What::Whole, true)
        .await
        .unwrap();
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"level");
    // Neither is taken for one that is made before a backup is put back.
    let causes = |listed: Vec<BackupInfo>| {
        let before = listed
            .iter()
            .filter(|one| one.cause == Cause::BeforeRestore);
        (before.count(), listed.len())
    };
    assert_eq!(causes(world.listed("a", Tab::Auto).await), (1, 2));
    assert_eq!(causes(world.listed("a", Tab::Manual).await), (1, 2));
}

#[tokio::test]
async fn only_a_backup_of_a_later_version_is_newer() {
    let world = World::new();
    let catalog = &world.place.ctx.catalog;
    let versions = catalog.versions(ServerKind::Vanilla, None).items;
    let (newer, older) = (&versions[0].id, &versions[1].id);
    assert!(is_newer(newer, older, catalog));
    assert!(!is_newer(older, newer, catalog));
    assert!(!is_newer(newer, newer, catalog));
    // What is not known is not warned of.
    assert!(!is_newer("99.0", older, catalog));
    assert!(!is_newer(newer, "a version of a mod", catalog));
}

/// Gives the list of an automatic backup other contents, with their hash.
fn forge_list(world: &World, backup: &str, from: &str, to: &str) {
    let list = world.home("a").dir().join("auto/lists");
    let list = list.join(format!("{backup}.json"));
    let text = fs::read_to_string(&list).unwrap();
    let (_, body) = text.split_once(r#"","list":"#).unwrap();
    let body = body.strip_suffix('}').unwrap();
    assert!(body.contains(from), "{body}");
    let body = body.replace(from, to);
    let hash: String = Sha256::digest(body.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    fs::write(&list, format!(r#"{{"sha256":"{hash}","list":{body}}}"#)).unwrap();
}

/// A `level.dat` makes no world of a folder the server loads programs from:
/// putting back worlds would bring the programs with them.
#[tokio::test]
async fn a_folder_the_server_loads_programs_from_is_no_world() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "maps/level.dat", b"another");
    for folder in ["Plugins", "mods", "config", "libraries", "versions"] {
        write(&dir, &format!("{folder}/level.dat"), b"by accident");
        write(&dir, &format!("{folder}/a.jar"), b"a program");
    }

    let auto = world.auto("a").await;
    let held = |path: &str| world.held("a", Tab::Auto, &auto.id, path);
    assert_eq!(held("world/level.dat").as_deref(), Some(&b"level"[..]));
    assert_eq!(held("maps/level.dat").as_deref(), Some(&b"another"[..]));
    for folder in ["Plugins", "mods", "config", "libraries", "versions"] {
        assert_eq!(held(&format!("{folder}/a.jar")), None, "{folder}");
        assert_eq!(held(&format!("{folder}/level.dat")), None, "{folder}");
    }

    // A whole backup holds them, and gives none of them out as a world.
    let whole = world.backups().manual("a", "").await.unwrap().info;
    for folder in ["Plugins", "mods"] {
        fs::remove_dir_all(dir.join(folder)).unwrap();
    }
    world
        .backups()
        .restore("a", Tab::Manual, &whole.id, What::World, true)
        .await
        .unwrap();
    assert!(!dir.join("Plugins").exists());
    assert!(!dir.join("mods").exists());
    assert!(dir.join("maps/level.dat").exists());
}

#[tokio::test]
async fn a_level_name_that_is_a_folder_of_programs_is_told() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "server.properties", b"level-name=Plugins\n");
    write(&dir, "plugins/level.dat", b"level");
    write(&dir, "plugins/a.jar", b"a program");

    let failed = world.backups().auto("a", Cause::Manual).await;
    assert!(
        matches!(&failed, Err(Error::WorldLoadsPrograms(name)) if name == "Plugins"),
        "{failed:?}"
    );
    // The whole server is still backed up.
    world.backups().manual("a", "").await.unwrap();
}

/// A backup that someone else made, or changed, names what it likes as a world.
#[tokio::test]
async fn a_backup_puts_no_world_where_the_server_loads_programs_from() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "plugind/level.dat", b"a level");
    write(&dir, "plugind/a.jar", b"a program");
    let backup = world.auto("a").await;
    forge_list(&world, &backup.id, "plugind", "Plugins");
    fs::remove_dir_all(dir.join("plugind")).unwrap();
    write(&dir, "world/level.dat", b"played on");

    // It is left out, and the world goes back without it.
    world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await
        .unwrap();
    assert!(!dir.join("Plugins").exists());
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"level");

    // The world the server is to open cannot be left out.
    forge_list(
        &world,
        &backup.id,
        r#""level_name":"world""#,
        r#""level_name":"mods""#,
    );
    forge_list(&world, &backup.id, r#""world""#, r#""mods""#);
    forge_list(&world, &backup.id, r#""world/"#, r#""mods/"#);
    let before = all_in(&dir);
    let failed = world
        .backups()
        .restore("a", Tab::Auto, &backup.id, What::World, true)
        .await;
    assert!(
        matches!(&failed, Err(Error::WorldLoadsPrograms(name)) if name == "mods"),
        "{failed:?}"
    );
    assert_same(&all_in(&dir), &before);
}

/// The first line of the record of the performance.
const RECORD: &str = "\u{FEFF}시각,CPU 평균(%),CPU 최고(%),메모리 평균(MB),메모리 최고(MB),보내기(KB/s),받기(KB/s),접속자\r\n";

fn record(line: &str) -> Vec<u8> {
    format!("{RECORD}{line}\r\n").into_bytes()
}

#[tokio::test]
async fn the_record_of_the_performance_is_in_no_backup_and_stays() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "performance/2026-12-28.csv", &record("yesterday"));
    write(&dir, "performance/2026-12-27.csv", b"of a plugin, then");
    write(&dir, "performance/a-plugin.yml", b"then");
    let backup = world.backups().manual("a", "").await.unwrap().info;
    let held = |path: &str| world.held("a", Tab::Manual, &backup.id, path);
    assert_eq!(held("performance/2026-12-28.csv"), None);
    assert_eq!(
        held("performance/2026-12-27.csv").as_deref(),
        Some(&b"of a plugin, then"[..])
    );
    assert_eq!(
        held("performance/a-plugin.yml").as_deref(),
        Some(&b"then"[..])
    );

    write(&dir, "performance/2026-12-28.csv", &record("and more"));
    write(&dir, "performance/2026-12-29.csv", &record("today"));
    write(&dir, "performance/2026-12-27.csv", b"of a plugin, now");
    write(&dir, "performance/a-plugin.yml", b"now");
    write(&dir, "performance/new-of-the-plugin.yml", b"new");
    world
        .backups()
        .restore("a", Tab::Manual, &backup.id, What::Whole, true)
        .await
        .unwrap();

    let read = |path: &str| fs::read(dir.join(path)).ok();
    assert_eq!(read("performance/2026-12-28.csv"), Some(record("and more")));
    assert_eq!(read("performance/2026-12-29.csv"), Some(record("today")));
    assert_eq!(
        read("performance/2026-12-27.csv").as_deref(),
        Some(&b"of a plugin, then"[..])
    );
    assert_eq!(
        read("performance/a-plugin.yml").as_deref(),
        Some(&b"then"[..])
    );
    assert_eq!(read("performance/new-of-the-plugin.yml"), None);
}

#[tokio::test]
async fn a_dated_file_of_a_backup_comes_back_unless_a_record_stands_there() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "performance/2026-12-27.csv", b"theirs");
    write(&dir, "performance/2026-12-26.csv", b"theirs too");
    let backup = world.backups().manual("a", "").await.unwrap().info;
    // The plugin is gone, and the app has a record under one of its names.
    fs::remove_dir_all(dir.join("performance")).unwrap();
    write(&dir, "performance/2026-12-27.csv", &record("ours"));

    world
        .backups()
        .restore("a", Tab::Manual, &backup.id, What::Whole, true)
        .await
        .unwrap();

    let read = |path: &str| fs::read(dir.join(path)).ok();
    assert_eq!(read("performance/2026-12-27.csv"), Some(record("ours")));
    assert_eq!(
        read("performance/2026-12-26.csv").as_deref(),
        Some(&b"theirs too"[..])
    );
    assert!(!dir.join(".mcsm-restore").exists());
}

#[tokio::test]
async fn a_folder_that_holds_only_the_record_is_in_no_backup_and_stays() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "performance/2026-12-28.csv", &record("yesterday"));
    let backup = world.backups().manual("a", "").await.unwrap().info;
    let contents = world.home("a").full_contents(&backup.id).unwrap();
    let of_it: Vec<&str> = contents
        .entries()
        .iter()
        .map(|entry| entry.path.as_str())
        .filter(|path| path.starts_with("performance"))
        .collect();
    assert_eq!(of_it, Vec::<&str>::new());
    drop(contents);

    world
        .backups()
        .restore("a", Tab::Manual, &backup.id, What::Whole, true)
        .await
        .unwrap();

    let read = fs::read(dir.join("performance/2026-12-28.csv")).unwrap();
    assert_eq!(read, record("yesterday"));
}

#[tokio::test]
async fn lines_that_waited_from_before_a_restore_of_the_whole_server_are_given_up() {
    let world = World::new();
    let dir = world.add_fake("a", "");
    write(&dir, "world/level.dat", b"level");
    let backup = world.backups().manual("a", "").await.unwrap().info;
    // No record can be written: a file is where its folder would be.
    write(&dir, "performance", b"in the way");
    let supervisor = &world.place.supervisor;
    let read = async || {
        let mut overview = supervisor.overview("a");
        let has_more = overview.wait_for(|now| !now.history.is_empty());
        tokio::time::timeout(PATIENCE, has_more)
            .await
            .expect("it is not read")
            .unwrap();
    };
    world.run("a").await;
    supervisor
        .send(
            "a",
            "echo [12:00:00] [Server thread/INFO]: x joined the game",
        )
        .unwrap();
    let mut overview = supervisor.overview("a");
    let joined = overview.wait_for(|now| now.players.online == 1);
    tokio::time::timeout(PATIENCE, joined)
        .await
        .unwrap()
        .unwrap();
    let before = overview.borrow().history.len();
    let later = overview.wait_for(|now| now.history.len() > before);
    tokio::time::timeout(PATIENCE, later)
        .await
        .unwrap()
        .unwrap();
    supervisor.stop("a").await.unwrap();

    // What is in the way goes with the restore, and not before: the server may
    // still try to write its last line, which would be a line like any other then.
    world
        .backups()
        .restore("a", Tab::Manual, &backup.id, What::Whole, true)
        .await
        .unwrap();
    assert!(!dir.join("performance").is_file());

    // Nobody comes in this run.
    world.run("a").await;
    read().await;
    supervisor.stop("a").await.unwrap();
    let lines = || -> Vec<String> {
        let Ok(files) = fs::read_dir(dir.join("performance")) else {
            return Vec::new();
        };
        files
            .filter_map(|file| fs::read_to_string(file.unwrap().path()).ok())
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

fn given_up(may_stop: impl Into<MayStop>, change: &str) -> Leave {
    Leave {
        may_stop: may_stop.into(),
        gives_up: Some(ChangeId::stand_in(change)),
    }
}

/// What waits was asked of the files that a whole backup takes the place of.
#[tokio::test]
async fn what_waits_goes_with_a_whole_restore_only_if_that_was_said() {
    let world = World::new();
    let dir = world.add_fake("a", "");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "mods/x.jar", b"x");
    let backup = world.backups().manual("a", "").await.unwrap().info;
    world.run("a").await;
    let file = world.place.waits("a", "one", "mod", "mods/x.jar");
    let contents = &world.place.ctx.contents;
    let restore = |leave: Leave| {
        let backups = world.backups();
        backups.restore("a", Tab::Manual, &backup.id, What::Whole, leave)
    };

    // Not said, or said of another: the server is not even stopped for it.
    for leave in [true.into(), given_up(true, "before")] {
        let refused = restore(leave).await;
        assert!(
            matches!(&refused, Err(Error::ContentWaits(id)) if id == "a"),
            "{refused:?}"
        );
        assert!(matches!(world.state("a"), RunState::Running { .. }));
        assert_eq!(contents.waiting("a"), 1);
    }

    // It waits on if the files cannot be exchanged.
    let open = held(&dir.join("world/level.dat"));
    assert!(restore(given_up(true, "one")).await.is_err());
    assert_eq!(contents.waiting("a"), 1);
    assert!(file.is_file());
    drop(open);

    restore(given_up(true, "one")).await.unwrap();
    assert_eq!(contents.waiting_as("a"), (0, None));
    assert!(!file.exists());
    assert!(dir.join("mods/x.jar").is_file());
    // Nothing waits: nothing is asked.
    restore(false.into()).await.unwrap();
}

/// What is done and not noted yet waits for nobody.
#[tokio::test]
async fn what_is_only_to_be_noted_is_not_asked_about_before_a_restore() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    let backup = world.backups().manual("a", "").await.unwrap().info;
    let file = world.place.waits("a", "one", "mod", "mods/x.jar");
    let next = fs::read_to_string(&file).unwrap();
    let next = next.replace(r#""steps""#, r#""noting":{},"steps""#);
    fs::write(&file, next).unwrap();
    world
        .backups()
        .restore("a", Tab::Manual, &backup.id, What::Whole, false)
        .await
        .unwrap();
    assert!(!file.exists());
}

#[tokio::test]
async fn a_world_that_goes_back_takes_only_what_waits_for_data_packs() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world/datapacks/x.zip", b"x");
    let backup = world.auto("a").await;
    let contents = &world.place.ctx.contents;
    let restore = |leave: Leave| {
        let backups = world.backups();
        backups.restore("a", Tab::Auto, &backup.id, What::World, leave)
    };

    let file = world.place.waits("a", "one", "mod", "mods/x.jar");
    restore(false.into()).await.unwrap();
    assert_eq!(contents.waiting("a"), 1);
    assert!(file.is_file());

    world
        .place
        .waits("a", "two", "datapack", "world/datapacks/x.zip");
    let refused = restore(false.into()).await;
    assert!(
        matches!(refused, Err(Error::ContentWaits(_))),
        "{refused:?}"
    );
    restore(given_up(false, "two")).await.unwrap();
    assert!(!file.exists());
    assert_eq!(contents.waiting("a"), 0);
}

/// Has whoever opens the file to write to it wait until this is let go of, as a
/// drive does that does not answer. That is only to be had once nobody else has the file
/// open: who wrote it may be just closing it.
fn hangs(file: &Path) -> File {
    let start = Instant::now();
    loop {
        if let Some(hanging) = hangs_now(file) {
            return hanging;
        }
        assert!(start.elapsed() < PATIENCE, "somebody keeps it open");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// [`hangs`], or `None` while somebody has the file open.
fn hangs_now(file: &Path) -> Option<File> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, ERROR_OPLOCK_NOT_GRANTED};
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
    use windows_sys::Win32::System::IO::{DeviceIoControl, OVERLAPPED};
    use windows_sys::Win32::System::Ioctl::FSCTL_REQUEST_OPLOCK_LEVEL_1;
    let mut options = OpenOptions::new();
    let options = options.read(true).custom_flags(FILE_FLAG_OVERLAPPED);
    let file = options.open(file).unwrap();
    // It is written to until the file is closed, which ends the request.
    let request: &'static mut OVERLAPPED = Box::leak(Box::default());
    // SAFETY: the handle is open, and `request` is never freed.
    let asked = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_REQUEST_OPLOCK_LEVEL_1,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            request,
        )
    };
    let error = std::io::Error::last_os_error().raw_os_error();
    if (asked, error) == (0, Some(ERROR_OPLOCK_NOT_GRANTED as i32)) {
        return None;
    }
    assert_eq!((asked, error), (0, Some(ERROR_IO_PENDING as i32)));
    Some(file)
}

/// The last line of a run that a drive holds would come into what is put back.
#[tokio::test]
async fn nothing_is_put_back_while_a_drive_holds_the_record_of_the_performance() {
    let world = World::new();
    let dir = world.add_fake("a", "");
    write(&dir, "world/level.dat", b"level");
    let backup = world.backups().manual("a", "").await.unwrap().info;
    let supervisor = &world.place.supervisor;
    let run = async || {
        world.run("a").await;
        let mut overview = supervisor.overview("a");
        let is_read = overview.wait_for(|now| !now.history.is_empty());
        tokio::time::timeout(PATIENCE, is_read)
            .await
            .expect("it is not read")
            .unwrap();
        supervisor.stop("a").await.unwrap();
    };
    let record = || {
        let files = fs::read_dir(dir.join("performance")).into_iter().flatten();
        files.flatten().map(|file| file.path()).next()
    };
    run().await;
    let start = Instant::now();
    while record().is_none_or(|file| fs::read(file).unwrap().is_empty()) {
        assert!(start.elapsed() < PATIENCE, "nothing is written");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let file = record().unwrap();
    let hanging = hangs(&file);
    run().await;
    write(&dir, "world/level.dat", b"played on");
    let restore = || {
        let backups = world.backups();
        backups.restore("a", Tab::Manual, &backup.id, What::Whole, false)
    };
    // Whoever tries to exchange it all the same waits for the file, too.
    let refused = tokio::time::timeout(PATIENCE, restore()).await;
    let Ok(refused) = refused else {
        drop(hanging);
        panic!("it was begun");
    };
    let name = format!("performance/{}", file.file_name().unwrap().display());
    assert!(
        matches!(&refused, Err(Error::InUse { name: held }) if *held == name),
        "{refused:?}"
    );
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"played on");
    assert!(!dir.join(SCRATCH).exists());
    assert_eq!(world.listed("a", Tab::Manual).await.len(), 1);

    drop(hanging);
    restore().await.unwrap();
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"level");
}

/// Another backup got the name of the one that was chosen: it is not put back.
#[tokio::test]
async fn only_the_backup_that_was_chosen_is_put_back() {
    let world = World::new();
    let dir = world.add("a");
    for tab in [Tab::Manual, Tab::Auto] {
        let mut made = Vec::new();
        for text in ["level", "of another day"] {
            write(&dir, "world/level.dat", text.as_bytes());
            made.push(match tab {
                Tab::Manual => world.backups().manual("a", "").await.unwrap().info,
                Tab::Auto => world.auto("a").await,
            });
        }
        write(&dir, "world/level.dat", b"now");
        let listed = world.listed("a", tab).await;
        let chosen = listed.iter().find(|one| one.id == made[0].id).unwrap();
        assert_eq!(chosen, &made[0]);
        // Chosen for it with the first backup.
        let folder = world.place.ctx.plans.get("a").unwrap().backup.dir;
        let file_of = |id: &str| {
            let name = match tab {
                Tab::Manual => id.to_string(),
                Tab::Auto => format!("{id}.json"),
            };
            let found = walk_for(folder.as_ref().unwrap(), &name);
            found.unwrap_or_else(|| panic!("no {name}"))
        };
        let (file, other) = (file_of(&made[0].id), file_of(&made[1].id));
        let kept = file.with_extension("kept");
        fs::rename(&file, &kept).unwrap();
        fs::copy(&other, &file).unwrap();

        let before = all_in(&dir);
        let restored = world.backups().restore("a", tab, chosen, What::World, true);
        let restored = restored.await;
        assert!(
            matches!(&restored, Err(Error::UnknownBackup(id)) if *id == chosen.id),
            "{tab:?}: {restored:?}"
        );
        assert_same(&all_in(&dir), &before);
        assert_eq!(world.listed("a", tab).await.len(), listed.len());

        // It is back, as it was.
        fs::remove_file(&file).unwrap();
        fs::rename(&kept, &file).unwrap();
        let restored = world.backups().restore("a", tab, chosen, What::World, true);
        restored.await.unwrap();
        assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"level");
    }
}

/// The file of this name below `folder`.
fn walk_for(folder: &Path, name: &str) -> Option<PathBuf> {
    fs::read_dir(folder).unwrap().find_map(|entry| {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => walk_for(&path, name),
            false => (path.file_name().unwrap() == name).then_some(path),
        }
    })
}
