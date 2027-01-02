//! Copying a server into a new one, with what was chosen of it. In place of Java
//! runs `examples/fake_server.rs`: no real server is ever started.

mod fake;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use mcsm_core::backup::Backups;
use mcsm_core::backup::service::{Options, Step};
use mcsm_core::catalog::Catalog;
use mcsm_core::config::{Properties, load};
use mcsm_core::copy::{CopyPick, CopyRequest, copy_sizes};
use mcsm_core::cores::{CoreFile, CoreKey, CoreList};
use mcsm_core::http::Http;
use mcsm_core::install::{self, InstallWarning};
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::{JobState, JobView, Jobs};
use mcsm_core::model::{LaunchSpec, Server, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::plans::{AUTO_BACKUP, PlanStore, Plans, Schedule, Step as PlanStep, When};
use mcsm_core::reach::Kept;
use mcsm_core::run::{self, RunState, Supervisor};
use mcsm_core::store::{Listed, Store};
use mcsm_core::{CoreCtx, Error};
use tempfile::TempDir;

use fake::{config, fake_server, free_port, java_exe, stand_in};

/// How long a test waits for what has to happen. A copy lets every other program go first, so
/// beside test programs that take all processors it takes more than half a minute. Less than
/// the two minutes after which the server of the tests ends by itself.
const PATIENCE: Duration = Duration::from_secs(90);

const NONE: CopyPick = CopyPick {
    world: false,
    content: false,
    settings: false,
    ops: false,
    whitelist: false,
    bans: false,
    plans: false,
};
const ALL: CopyPick = CopyPick {
    world: true,
    content: true,
    settings: true,
    ops: true,
    whitelist: true,
    bans: true,
    plans: true,
};

/// What goes along whatever is chosen, and what a copy always writes.
const ALWAYS: [&str; 5] = [
    "server.jar",
    "libraries/a/a.jar",
    "server.json",
    "eula.txt",
    "server.properties",
];
const WORLD: [&str; 3] = [
    "world/level.dat",
    "world/region/r.0.0.mca",
    "world_nether/DIM-1/region/r.0.0.mca",
];
const CONTENT: [&str; 7] = [
    "mods/m.jar",
    "plugins/p.jar",
    "plugins/p/config.yml",
    "config/c.toml",
    "world/datapacks/pack.zip",
    "usercache.json",
    "notes/read me.txt",
];
const SETTINGS: [&str; 3] = ["bukkit.yml", "config/paper-global.yml", "server-icon.png"];
const OPS: [&str; 1] = ["ops.json"];
const WHITELIST: [&str; 1] = ["whitelist.json"];
const BANS: [&str; 2] = ["banned-players.json", "banned-ips.json"];
const NEVER: [&str; 4] = [
    "logs/latest.log",
    "crash-reports/crash.txt",
    "world/session.lock",
    ".tmpAb12Cd",
];

type Hook = Box<dyn FnMut(Step) + Send>;

struct World {
    ctx: CoreCtx,
    paths: Paths,
    supervisor: Arc<Supervisor>,
    backups: Arc<Backups>,
    hook: Arc<Mutex<Option<Hook>>>,
    free: Arc<Mutex<Option<u64>>>,
    servers: Mutex<Vec<PathBuf>>,
    _dir: TempDir,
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

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let ctx = core(&paths);
        let options = run::Options {
            stop_limit: PATIENCE,
            free_memory_mb: Arc::new(|| Some(64_000)),
            look_interval: Duration::from_millis(20),
            count_interval: 20 * PATIENCE,
            program_data: None,
            ..run::Options::default()
        };
        let supervisor = Supervisor::with_options(ctx.clone(), options);
        let hook: Arc<Mutex<Option<Hook>>> = Arc::default();
        let free = Arc::new(Mutex::new(Some(1 << 40)));
        let (hooked, told) = (hook.clone(), free.clone());
        let options = Options {
            saved_limit: PATIENCE,
            resume_limit: PATIENCE,
            turn_limit: Duration::from_millis(300),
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
        World {
            backups: Backups::with_options(ctx.clone(), supervisor.clone(), options),
            ctx,
            paths,
            supervisor,
            hook,
            free,
            servers: Mutex::default(),
            _dir: dir,
        }
    }

    /// A server that is off, with a file of every kind.
    fn add(&self, id: &str) -> PathBuf {
        self.add_with(id, "--world", "")
    }

    fn add_with(&self, id: &str, jvm_args: &str, settings: &str) -> PathBuf {
        let dir = self.paths.servers.join(id);
        self.ctx.store.add(&dir, &config(id, jvm_args)).unwrap();
        self.servers.lock().unwrap().push(dir.clone());
        // For the fake server, which holds nothing of the game: nobody agrees to
        // anything here.
        write(&dir, "eula.txt", "eula=true\n#the original's\n");
        let port = free_port();
        let settings = format!("server-ip=127.0.0.1\nserver-port={port}\nmotd=mine\n{settings}");
        write(&dir, "server.properties", &settings);
        let all = [
            &ALWAYS[..2],
            &WORLD,
            &CONTENT,
            &SETTINGS,
            &OPS,
            &WHITELIST,
            &BANS,
            &NEVER,
        ];
        for path in all.into_iter().flatten() {
            write(&dir, path, &format!("what is in {path}"));
        }
        dir
    }

    /// Starts a server and waits until it runs.
    async fn run(&self, id: &str) {
        let exe = java_exe(&self.paths);
        stand_in(&exe, fake_server());
        self.supervisor.start(id, false).await.unwrap();
        let mut state = self.supervisor.state(id);
        let reached = state.wait_for(|now| matches!(now.state, RunState::Running { .. }));
        tokio::time::timeout(PATIENCE, reached)
            .await
            .expect("it does not come to run")
            .unwrap();
    }

    fn request(&self, from: &str, pick: CopyPick) -> CopyRequest {
        CopyRequest {
            from: from.to_string(),
            name: format!("서버 {from} (2)"),
            pick,
            eula_accepted: true,
            parent_dir: None,
        }
    }

    fn begin(&self, req: CopyRequest) -> u64 {
        let ctx = self.ctx.clone();
        self.ctx.jobs.start_copy(ctx, self.backups.clone(), req)
    }

    /// Waits until the job has ended, however it did.
    async fn ended(&self, job: u64) -> JobView {
        let mut jobs = self.ctx.jobs.watch();
        let of = |jobs: &[JobView]| jobs.iter().find(|one| one.id == job).cloned().unwrap();
        let over = jobs.wait_for(|jobs| !matches!(of(jobs).state, JobState::Active));
        let jobs = tokio::time::timeout(PATIENCE, over).await;
        of(&jobs.expect("the copy does not end").unwrap())
    }

    /// Copies, and gives the server that was made.
    async fn copy(&self, from: &str, pick: CopyPick) -> (Server, JobView) {
        let job = self.ended(self.begin(self.request(from, pick))).await;
        assert!(matches!(job.state, JobState::Done), "{:?}", job.state);
        let made = job.server_id.clone().unwrap();
        (self.server(&made), job)
    }

    /// Copies, and gives why that failed.
    async fn fail(&self, req: CopyRequest) -> Arc<Error> {
        self.failed(self.begin(req)).await
    }

    /// Why a job failed.
    async fn failed(&self, job: u64) -> Arc<Error> {
        let job = self.ended(job).await;
        match job.state {
            JobState::Failed(error) => error,
            state => panic!("it ended as {state:?}"),
        }
    }

    fn server(&self, id: &str) -> Server {
        let listed = self.ctx.store.servers();
        let found = listed.into_iter().find_map(|one| match one {
            Listed::Ok(server) if server.config.id == id => Some(server),
            _ => None,
        });
        found.expect("it is not listed")
    }

    /// Holds the first copy that comes to `step`.
    fn hold(&self, step: Step) -> Gate {
        let (tell, reached) = mpsc::channel();
        let (open, opened) = mpsc::channel::<()>();
        let mut once = Some((tell, opened));
        *self.hook.lock().unwrap() = Some(Box::new(move |at| {
            if at == step
                && let Some((tell, opened)) = once.take()
            {
                tell.send(()).unwrap();
                // Also opened when the test fails and lets go of the gate.
                let _ = opened.recv();
            }
        }));
        Gate { reached, open }
    }

    /// Only these servers are listed: nothing half made is there, and nothing to
    /// clean up later.
    fn assert_nothing_left(&self, servers: &[&str]) {
        let listed: BTreeSet<String> = self.ctx.store.ids().into_iter().collect();
        assert_eq!(listed, servers.iter().map(|id| id.to_string()).collect());
        assert!(!self.paths.servers.join(".installing").exists());
        let record = fs::read_to_string(self.paths.state.join("installing.json"));
        assert!(matches!(record.as_deref(), Err(_) | Ok("[]")), "{record:?}");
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

fn write(dir: &Path, path: &str, text: &str) {
    let file = dir.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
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

/// Every file below `dir`, with what is in it and when it was last written. Links
/// are named and not followed.
fn tree(dir: &Path) -> BTreeMap<String, (Vec<u8>, Option<SystemTime>)> {
    let mut files = BTreeMap::new();
    let mut left = vec![(dir.to_path_buf(), String::new())];
    while let Some((folder, at)) = left.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let place = match at.as_str() {
                "" => name,
                at => format!("{at}/{name}"),
            };
            let kind = entry.file_type().unwrap();
            if kind.is_symlink() {
                files.insert(place, (b"a link".to_vec(), None));
            } else if kind.is_dir() {
                left.push((entry.path(), place));
            } else {
                let written = entry.metadata().unwrap().modified().unwrap();
                files.insert(place, (fs::read(entry.path()).unwrap(), Some(written)));
            }
        }
    }
    files
}

fn names(dir: &Path) -> BTreeSet<String> {
    tree(dir).into_keys().collect()
}

fn set(lists: &[&[&str]]) -> BTreeSet<String> {
    let all = lists.iter().flat_map(|list| list.iter());
    all.map(|path| path.to_string()).collect()
}

/// What a fake server was told about saving.
fn saves(dir: &Path) -> Vec<String> {
    let text = fs::read_to_string(dir.join("saves.txt")).unwrap_or_default();
    text.lines().map(String::from).collect()
}

/// The same once it holds `lines` lines: a fake server writes down what it
/// was told a moment after the copy that told it has ended.
async fn saves_of(dir: &Path, lines: usize) -> Vec<String> {
    let start = Instant::now();
    loop {
        let told = saves(dir);
        if told.len() >= lines || start.elapsed() > PATIENCE {
            return told;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A file that no other program can open until this is dropped.
fn lock(file: &Path) -> fs::File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(file)
        .unwrap()
}

fn warnings(job: &JobView) -> Vec<InstallWarning> {
    job.warnings.clone()
}

/// What the app notes of the core it put into a server.
fn note_core(paths: &Paths, id: &str) -> CoreList {
    let list = CoreList {
        key: CoreKey {
            kind: ServerKind::Paper,
            loader: None,
            game: "26.4.1".to_string(),
            build: "7".to_string(),
        },
        files: vec![CoreFile {
            path: "server.jar".to_string(),
            size: 0,
            sha256: [0; 32],
        }],
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        java_major: 25,
        published: None,
    };
    let note = serde_json::to_vec(&list).unwrap();
    let folder = paths.state.join("cores");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(format!("{id}.json")), note).unwrap();
    list
}

fn settings(dir: &Path) -> Properties {
    load(dir).unwrap()
}

fn port(settings: &Properties, key: &str) -> u16 {
    settings.get(key).unwrap().parse().unwrap()
}

#[tokio::test]
async fn a_copy_of_all_has_all_but_what_never_goes() {
    let world = World::new();
    let dir = world.add("a");
    let elsewhere = world.paths.servers.parent().unwrap().join("elsewhere");
    write(&elsewhere, "secret.txt", "not the server's");
    junction(&dir.join("plugins/linked"), &elsewhere);
    let note = note_core(&world.paths, "a");
    let before = tree(&dir);

    let (made, job) = world.copy("a", ALL).await;

    let copied = tree(&made.dir);
    let expected = set(&[
        &ALWAYS, &WORLD, &CONTENT, &SETTINGS, &OPS, &WHITELIST, &BANS,
    ]);
    assert_eq!(copied.keys().cloned().collect::<BTreeSet<_>>(), expected);
    let written_anew = ["server.json", "eula.txt", "server.properties"];
    for (path, (bytes, at)) in &copied {
        if !written_anew.contains(&path.as_str()) {
            assert_eq!((bytes, at), (&before[path].0, &before[path].1), "{path}");
        }
    }
    assert_eq!(copied["eula.txt"].0, b"eula=true\n");
    assert_eq!(warnings(&job), [InstallWarning::LinksLeftOut(1)]);
    assert_eq!(job.step, install::Step::Finish);
    assert_eq!(job.total, None, "the bytes are over");

    let source = world.server("a").config;
    assert_ne!(made.config.id, source.id);
    assert_eq!(made.config.name, "서버 a (2)");
    assert_eq!(made.dir.file_name().unwrap(), "서버 a (2)");
    assert_eq!(made.dir.parent(), world.server("a").dir.parent());
    assert_eq!(made.config.color, 1);
    let same = mcsm_core::model::ServerConfig {
        id: source.id.clone(),
        name: source.name.clone(),
        color: source.color,
        ..made.config.clone()
    };
    assert_eq!(same, source, "the rest is as it was");
    // All else of the settings is as it was.
    assert_eq!(settings(&made.dir).get("motd"), Some("mine"));

    let noted = world.paths.state.join("cores");
    let noted = fs::read(noted.join(format!("{}.json", made.config.id))).unwrap();
    let noted: CoreList = serde_json::from_slice(&noted).unwrap();
    assert_eq!(noted, note, "the core is noted for the new one too");
    world.assert_nothing_left(&["a", &made.config.id]);
}

#[tokio::test]
async fn what_was_chosen_for_friends_stays_with_the_server_that_is_copied() {
    let world = World::new();
    world.add("a");
    let friends = mcsm_core::friends::Friends::open(&world.paths);
    let mine = world.paths.servers.with_file_name("fresh.zip");
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("pack.mcmeta", options).unwrap();
    fs::write(&mine, zip.finish().unwrap().into_inner()).unwrap();
    let own = mcsm_core::friends::Own::File(mine);
    friends
        .put("a", mcsm_link::Place::ResourcePack, own)
        .unwrap();
    friends.show("a", false).unwrap();
    // The pack it was made of, from a file of which a copy is kept.
    let pack = b"the file of a pack";
    let digest = <sha2::Sha512 as sha2::Digest>::digest(pack);
    let hash: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let state = &world.paths.state;
    write(
        state,
        &format!("friends/a/pack/{hash}"),
        "the file of a pack",
    );
    let content = state.join("content");
    let of = world.server("a").config;
    let record = serde_json::json!({ "schema": 1, "pack": {
        "project": null, "slug": null, "name": "Cobble", "version": null,
        "number": null, "files": {}, "curseforge": [hash],
        "players": {
            "game": of.game, "kind": of.kind, "size": pack.len(),
            "sha512": hash, "url": null,
        },
    }});
    write(&content, "a.json", &record.to_string());

    let (made, _) = world.copy("a", ALL).await;

    let id = &made.config.id;
    assert_eq!(friends.own(id).unwrap(), []);
    assert!(friends.shown(id));
    // What came with its pack is the copy's too.
    let told = world.ctx.contents.for_friends(id).await.unwrap();
    assert_eq!(told.modpack.unwrap().size, pack.len() as u64);
    // It is the same file by another name, and stays when that of the other goes.
    let theirs = state.join(format!("friends/a/pack/{hash}"));
    let ours = state.join(format!("friends/{id}/pack/{hash}"));
    let seen = fs::OpenOptions::new().append(true).open(&theirs);
    std::io::Write::write_all(&mut seen.unwrap(), b"!").unwrap();
    assert_eq!(fs::read(&ours).unwrap(), b"the file of a pack!");
    fs::remove_file(theirs).unwrap();
    assert!(ours.exists());
    // And what is noted of where its files came from.
    let copied = fs::read(content.join(format!("{id}.json"))).unwrap();
    let copied: serde_json::Value = serde_json::from_slice(&copied).unwrap();
    assert_eq!(copied["pack"]["curseforge"], serde_json::json!([hash]));
    assert_eq!(told.files, []);
}

/// Removes files with names that only a path which Windows takes as it is
/// written reaches, also when the test fails: the folder of the test would
/// stay otherwise.
struct Named(Vec<PathBuf>);

impl Drop for Named {
    fn drop(&mut self) {
        for file in &self.0 {
            let _ = fs::remove_file(file);
        }
    }
}

/// As a whole backup takes them: a player called Aux has an `aux.dat`.
#[tokio::test]
async fn files_named_like_devices_go_along_with_a_copy() {
    let world = World::new();
    let dir = world.add("a");
    let long = fs::canonicalize(&dir).unwrap();
    assert!(long.to_str().unwrap().starts_with(r"\\?\"));
    let named = [
        "world/players/aux.dat",
        "world/nul",
        "plugins/p/LPT1.yml",
        "plugins/con",
        "conin$.txt",
        "aux",
    ];
    let mut made_so = Named(named.iter().map(|name| long.join(name)).collect());
    for name in named {
        write(&long, name, &format!("what is in {name}"));
    }
    let before = tree(&long);

    let (made, _) = world.copy("a", ALL).await;

    let copy = fs::canonicalize(&made.dir).unwrap();
    made_so.0.extend(named.iter().map(|name| copy.join(name)));
    let copied = tree(&copy);
    for name in named {
        assert_eq!(copied.get(name), Some(&before[name]), "{name}");
    }
}

/// A copy that went without such a file would look whole: it fails, as a
/// backup does, and names the file.
#[tokio::test]
async fn a_name_that_would_not_be_made_again_fails_the_copy() {
    let world = World::new();
    let dir = world.add("a");
    let long = fs::canonicalize(&dir).unwrap();
    let dotted = "plugins/p/ends with a dot.";
    let _named = Named(vec![long.join(dotted)]);
    write(&long, dotted, "x");
    let failed = world.fail(world.request("a", ALL)).await;
    assert!(
        matches!(&*failed, Error::NameUnkept(name) if name == dotted),
        "{failed:?}"
    );
    world.assert_nothing_left(&["a"]);
    fs::remove_file(long.join(dotted)).unwrap();

    // Two that the disk keeps apart, which a backup takes for one in its
    // list: a copy goes file by file, and has both.
    write(&long, "plugins/p/ı.dat", "1");
    write(&long, "plugins/p/i.dat", "2");
    let (made, _) = world.copy("a", ALL).await;
    let copied = tree(&made.dir);
    assert_eq!(copied["plugins/p/ı.dat"].0, b"1");
    assert_eq!(copied["plugins/p/i.dat"].0, b"2");
}

/// As for a backup, where what is put back as a world would run with the next
/// start: such a folder is what it is for, whatever the settings call it.
#[tokio::test]
async fn a_folder_the_server_loads_programs_from_is_no_world_of_a_copy() {
    let world = World::new();
    let dir = world.add_with("a", "", "level-name=plugins\n");
    write(&dir, "plugins/level.dat", "a level");
    let only = |world, content| CopyPick {
        world,
        content,
        ..NONE
    };

    let (made, _) = world.copy("a", only(true, false)).await;
    let copied = tree(&made.dir);
    let of_plugins = |tree: &BTreeMap<String, (Vec<u8>, Option<SystemTime>)>| {
        let names = tree.keys().filter(|name| name.starts_with("plugins/"));
        names.cloned().collect::<Vec<String>>()
    };
    assert_eq!(of_plugins(&copied), Vec::<String>::new());
    // The world there is goes, as it does with a backup of such a server.
    assert!(copied.contains_key("world/level.dat"));

    let mut request = world.request("a", only(false, true));
    request.name = "서버 a (3)".to_string();
    let job = world.ended(world.begin(request)).await;
    assert!(matches!(job.state, JobState::Done), "{:?}", job.state);
    let copied = tree(&world.server(&job.server_id.unwrap()).dir);
    let plugins = ["plugins/level.dat", "plugins/p.jar", "plugins/p/config.yml"];
    assert_eq!(of_plugins(&copied), plugins);
    assert!(!copied.contains_key("world/level.dat"));
}

/// Only the lock of the game is left out, which is beside a file of that
/// name: a folder called so makes no world of the one it is in.
#[tokio::test]
async fn a_lock_goes_along_unless_it_is_beside_a_level_file() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "plugins/p/level.dat/notes.txt", "no level");
    write(&dir, "plugins/p/session.lock", "the plugin's own");
    write(&dir, "world/data/level.dat_old/notes.txt", "no level");
    write(&dir, "world/data/session.lock", "a mod's own");

    let (made, _) = world.copy("a", ALL).await;

    let copied = tree(&made.dir);
    for kept in ["plugins/p/session.lock", "world/data/session.lock"] {
        assert!(copied.contains_key(kept), "{kept}");
    }
    assert!(!copied.contains_key("world/session.lock"));
}

#[tokio::test]
async fn each_part_alone_brings_only_its_files() {
    let world = World::new();
    world.add("a");
    let parts: [(&str, CopyPick, &[&str]); 7] = [
        (
            "world",
            CopyPick {
                world: true,
                ..NONE
            },
            &WORLD,
        ),
        (
            "content",
            CopyPick {
                content: true,
                ..NONE
            },
            &CONTENT,
        ),
        (
            "settings",
            CopyPick {
                settings: true,
                ..NONE
            },
            &SETTINGS,
        ),
        ("ops", CopyPick { ops: true, ..NONE }, &OPS),
        (
            "whitelist",
            CopyPick {
                whitelist: true,
                ..NONE
            },
            &WHITELIST,
        ),
        ("bans", CopyPick { bans: true, ..NONE }, &BANS),
        (
            "plans",
            CopyPick {
                plans: true,
                ..NONE
            },
            &[],
        ),
    ];
    let mut made_ids = vec!["a".to_string()];
    for (name, pick, files) in parts {
        let mut req = world.request("a", pick);
        req.name = name.to_string();
        let job = world.ended(world.begin(req)).await;
        assert!(
            matches!(job.state, JobState::Done),
            "{name}: {:?}",
            job.state
        );
        let made = world.server(job.server_id.as_ref().unwrap());

        assert_eq!(names(&made.dir), set(&[&ALWAYS, files]), "{name}");
        assert_eq!(warnings(&job), [], "{name}");
        let had_settings = settings(&made.dir).get("motd").is_some();
        assert_eq!(had_settings, pick.settings, "{name}");
        // A list of two entries is not one the server has written.
        assert!(!made.config.settings_ready, "{name}");
        made_ids.push(made.config.id);
    }
    let ids: Vec<&str> = made_ids.iter().map(String::as_str).collect();
    world.assert_nothing_left(&ids);
}

#[tokio::test]
async fn the_server_that_is_copied_is_only_read() {
    let world = World::new();
    let dir = world.add("a");
    let elsewhere = world.paths.servers.parent().unwrap().join("elsewhere");
    write(&elsewhere, "secret.txt", "not the server's");
    junction(&dir.join("linked"), &elsewhere);
    let plans = world.ctx.plans.get("a").unwrap();
    let before = (tree(&dir), tree(&elsewhere));

    for pick in [ALL, NONE] {
        world.copy("a", pick).await;
        assert!(before == (tree(&dir), tree(&elsewhere)));
    }

    assert_eq!(world.ctx.plans.get("a").unwrap(), plans);
    // And is as free as it was.
    world.ctx.store.forget("a").unwrap();
}

#[tokio::test]
async fn without_the_world_the_datapacks_wait_for_the_new_one() {
    let world = World::new();
    let dir = world.add_with("a", "", "level-name=realm\n");
    fs::rename(dir.join("world"), dir.join("realm")).unwrap();
    fs::rename(dir.join("world_nether"), dir.join("realm_nether")).unwrap();
    // Of a world the server does not start with, there is no new one.
    write(&dir, "old/level.dat", "");
    write(&dir, "old/datapacks/old.zip", "");
    let pick = CopyPick {
        world: false,
        ..ALL
    };

    let (made, _) = world.copy("a", pick).await;

    let copied = names(&made.dir);
    assert!(copied.contains("realm/datapacks/pack.zip"), "{copied:?}");
    let of_worlds = |path: &&String| path.starts_with("realm/") || path.starts_with("old/");
    assert_eq!(copied.iter().filter(of_worlds).count(), 1, "{copied:?}");
    assert!(!copied.iter().any(|path| path.starts_with("realm_nether")));
    assert_eq!(settings(&made.dir).get("level-name"), Some("realm"));

    // With the world and without the content they stay behind.
    let pick = CopyPick {
        content: false,
        ..ALL
    };
    let (made, _) = world.copy("a", pick).await;
    let copied = names(&made.dir);
    assert!(copied.contains("realm/level.dat") && copied.contains("old/level.dat"));
    assert!(!copied.iter().any(|path| path.contains("datapacks")));
}

#[tokio::test]
async fn the_world_without_the_settings_keeps_its_name() {
    let world = World::new();
    let dir = world.add_with("a", "", "level-name=maps/Realm\n");
    fs::create_dir(dir.join("maps")).unwrap();
    fs::rename(dir.join("world"), dir.join("maps/Realm")).unwrap();
    let pick = CopyPick {
        settings: false,
        ..ALL
    };

    let (made, _) = world.copy("a", pick).await;

    assert!(made.dir.join("maps/Realm/level.dat").is_file());
    let written = settings(&made.dir);
    assert_eq!(written.get("level-name"), Some("maps/Realm"));
    let keys: Vec<&str> = written.keys().collect();
    assert_eq!(keys, ["level-name", "server-port"]);
    assert!(!made.config.settings_ready);
}

#[tokio::test]
async fn the_copy_gets_ports_no_other_server_has() {
    let world = World::new();
    let on = "enable-rcon=true\nrcon.port=25575\nenable-query=true\nquery.port=25570\n\
              management-server-enabled=true\nmanagement-server-port=25580\n";
    let a = world.add_with("a", "", on);
    // The next ones up are another server's.
    let other = "enable-rcon=true\nrcon.port=25576\nenable-query=true\nquery.port=25571\n";
    let b = world.add_with("b", "", other);
    // What is off is not in the way, and stays as it is.
    let off = "enable-rcon=false\nrcon.port=25575\nquery.port=25570\n";
    world.add_with("c", "", off);
    // Nor does the game of the copy listen where another server does.
    world.add_with("d", "", "enable-rcon=true\nrcon.port=25565\n");

    let (first, _) = world.copy("a", ALL).await;
    let (second, _) = world.copy("a", ALL).await;
    let (of_off, _) = world.copy("c", ALL).await;

    let (first, second) = (settings(&first.dir), settings(&second.dir));
    let listed = [settings(&a), settings(&b)];
    for key in [
        "server-port",
        "rcon.port",
        "query.port",
        "management-server-port",
    ] {
        let mut taken: Vec<u16> = listed
            .iter()
            .filter_map(|of| of.get(key)?.parse().ok())
            .collect();
        taken.push(port(&first, key));
        taken.push(port(&second, key));
        let different: BTreeSet<u16> = taken.iter().copied().collect();
        assert_eq!(different.len(), taken.len(), "{key}: {taken:?}");
    }
    assert_eq!(port(&first, "server-port"), 25566);
    assert_eq!(port(&second, "server-port"), 25567);
    assert_eq!(port(&first, "rcon.port"), 25577);
    assert_eq!(port(&first, "query.port"), 25572);
    assert_eq!(port(&first, "management-server-port"), 25581);
    assert_eq!(first.get("server-ip"), Some("127.0.0.1"));
    let of_off = settings(&of_off.dir);
    assert_eq!(port(&of_off, "rcon.port"), 25575);
    assert_eq!(port(&of_off, "query.port"), 25570);
    assert_ne!(of_off.get("server-port"), settings(&a).get("server-port"));
}

#[tokio::test]
async fn a_running_server_pauses_and_saves_again_however_it_ends() {
    let world = World::new();
    let dir = world.add("a");
    world.run("a").await;

    // To its end.
    let (made, job) = world.copy("a", ALL).await;
    let told = saves_of(&dir, 3).await;
    assert_eq!(told, ["save-off", "save-all flush", "save-on"]);
    let half = |name: &str| fs::read_to_string(made.dir.join("world").join(name)).unwrap();
    assert_eq!(half("level.dat"), half("region.mca"), "it saved meanwhile");
    assert_eq!(warnings(&job), []);
    world.assert_no_mark();

    // Failing.
    write(&dir, "world/held.dat", "");
    let held = lock(&dir.join("world/held.dat"));
    let error = world.fail(world.request("a", ALL)).await;
    assert!(matches!(*error, Error::InUse { .. }), "{error:?}");
    drop(held);
    let told = saves_of(&dir, 6).await;
    assert_eq!(told.len(), 6, "{told:?}");
    assert_eq!(told[3..], ["save-off", "save-all flush", "save-on"]);
    world.assert_no_mark();

    // Cancelled.
    let gate = world.hold(Step::Copying);
    let job = world.begin(world.request("a", ALL));
    gate.wait().await;
    assert_eq!(saves(&dir)[6..], ["save-off", "save-all flush"]);
    world.ctx.jobs.cancel(job);
    gate.open();
    let job = world.ended(job).await;
    assert!(matches!(job.state, JobState::Cancelled), "{:?}", job.state);
    let told = saves_of(&dir, 9).await;
    assert_eq!(told[6..], ["save-off", "save-all flush", "save-on"]);
    world.assert_no_mark();

    world.assert_nothing_left(&["a", &made.config.id]);
    let state = world.supervisor.state("a").borrow().state.clone();
    assert!(matches!(state, RunState::Running { .. }), "it runs on");
}

#[tokio::test]
async fn a_locked_plugin_file_is_counted_and_a_locked_region_fails() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "plugins/p/data.db", "held");
    world.run("a").await;

    let held = lock(&dir.join("plugins/p/data.db"));
    let (made, job) = world.copy("a", ALL).await;
    drop(held);
    assert_eq!(warnings(&job), [InstallWarning::FilesLeftOut(1)]);
    assert!(!made.dir.join("plugins/p/data.db").exists());
    assert!(made.dir.join("plugins/p/config.yml").is_file());

    let held = lock(&dir.join("world/region/r.0.0.mca"));
    let error = world.fail(world.request("a", ALL)).await;
    drop(held);
    assert!(matches!(*error, Error::InUse { .. }), "{error:?}");
    let told = saves_of(&dir, 6).await;
    assert_eq!(told.last().map(String::as_str), Some("save-on"));
    world.assert_nothing_left(&["a", &made.config.id]);

    // What is not asked for is not in the way.
    let held = lock(&dir.join("world/region/r.0.0.mca"));
    let pick = CopyPick {
        world: false,
        ..ALL
    };
    world.copy("a", pick).await;
    drop(held);
}

#[tokio::test]
async fn a_copy_that_fails_or_is_cancelled_leaves_nothing() {
    let world = World::new();
    let dir = world.add("a");
    let before = tree(&dir);

    // Of a server that is off no file is gone without.
    let held = lock(&dir.join("plugins/p.jar"));
    let failed = world.begin(world.request("a", ALL));
    let error = world.failed(failed).await;
    drop(held);
    assert!(matches!(*error, Error::InUse { .. }), "{error:?}");
    world.assert_nothing_left(&["a"]);

    let gate = world.hold(Step::Copying);
    let job = world.begin(world.request("a", ALL));
    gate.wait().await;
    // While it is read it is neither removed nor started.
    let kept = world.ctx.store.forget("a");
    assert!(matches!(kept, Err(Error::Changing(_))), "{kept:?}");
    assert!(world.supervisor.start("a", false).await.is_err());
    world.ctx.jobs.cancel(job);
    gate.open();
    let job = world.ended(job).await;
    assert!(matches!(job.state, JobState::Cancelled), "{:?}", job.state);
    world.assert_nothing_left(&["a"]);
    assert!(before == tree(&dir));

    // Trying again is a copy like any other.
    let again = world.ctx.jobs.retry(failed).unwrap();
    let again = world.ended(again).await;
    assert!(matches!(again.state, JobState::Done), "{:?}", again.state);
    let made = again.server_id.unwrap();
    assert_eq!(
        names(&world.server(&made).dir).len(),
        before.len() - NEVER.len()
    );
    // But not of a server that is gone by then.
    world.ctx.store.forget("a").unwrap();
    let again = world.ctx.jobs.retry(failed).unwrap();
    let error = world.failed(again).await;
    assert!(matches!(*error, Error::UnknownServer(_)), "{error:?}");
    world.assert_nothing_left(&[&made]);
}

#[tokio::test]
async fn a_server_that_is_being_backed_up_is_not_copied() {
    let world = World::new();
    world.add("a");
    let gate = world.hold(Step::Copying);
    let backups = world.backups.clone();
    let backup = tokio::spawn(async move { backups.manual("a", "").await });
    gate.wait().await;

    let error = world.fail(world.request("a", ALL)).await;
    assert!(matches!(*error, Error::Changing(_)), "{error:?}");

    gate.open();
    backup.await.unwrap().unwrap();
    world.assert_nothing_left(&["a"]);
    // Once that is over it is.
    world.copy("a", ALL).await;
}

#[tokio::test]
async fn schedules_get_new_ids_and_backups_a_folder_of_their_own() {
    let world = World::new();
    world.add("a");
    let folder = world.paths.servers.parent().unwrap().join("backups of a");
    let nightly = Schedule {
        id: "nightly".to_string(),
        name: "밤마다".to_string(),
        on: true,
        when: When::Every { minutes: 60 },
        steps: vec![PlanStep::Backup],
        only_running: false,
        last: None,
    };
    let planned = world.ctx.plans.change("a", |plans| {
        *plans = Plans::for_new_server();
        plans.backup.dir = Some(folder.clone());
        plans.backup.keep_days = Some(3);
        plans.schedules.push(nightly.clone());
        Ok(())
    });
    let planned = planned.unwrap();

    let pick = CopyPick {
        plans: true,
        ..NONE
    };
    let (made, _) = world.copy("a", pick).await;

    let copied = world.ctx.plans.get(&made.config.id).unwrap();
    assert_eq!(copied.backup.dir, None, "the folder is of one server");
    assert_eq!(copied.backup.keep_days, Some(3));
    assert_eq!(copied.backup.on_stop, planned.backup.on_stop);
    assert_eq!(copied.schedules.len(), 2);
    // The automatic backups are known by their id.
    assert_eq!(copied.auto_backup(), planned.auto_backup());
    let other = copied.schedules.iter().find(|one| one.id != AUTO_BACKUP);
    let other = other.unwrap();
    assert_ne!(other.id, "nightly");
    let renamed = Schedule {
        id: other.id.clone(),
        ..nightly
    };
    assert_eq!(*other, renamed);
    assert_eq!(world.ctx.plans.get("a").unwrap(), planned);

    // Without them it is backed up as a new server is.
    let (second, _) = world.copy("a", NONE).await;
    let plans = world.ctx.plans.get(&second.config.id).unwrap();
    assert_eq!(plans, Plans::for_new_server());

    // Plans that cannot be read are not taken for none.
    fs::write(world.paths.state.join("plans/a.json"), "{").unwrap();
    let error = world.fail(world.request("a", pick)).await;
    assert!(matches!(*error, Error::Json { .. }), "{error:?}");
    world.assert_nothing_left(&["a", &made.config.id, &second.config.id]);
    world.copy("a", NONE).await;
}

#[tokio::test]
async fn without_the_eula_or_the_room_nothing_begins() {
    let world = World::new();
    // One that writes to no world, so that its size stays what it is.
    let dir = world.add_with("a", "", "");
    world.run("a").await;

    let mut req = world.request("a", ALL);
    req.eula_accepted = false;
    let error = world.fail(req).await;
    assert!(matches!(*error, Error::EulaNotAccepted), "{error:?}");

    let sizes = copy_sizes(&world.ctx, "a").await.unwrap();
    let spare = 256 * 1024 * 1024;
    *world.free.lock().unwrap() = Some(sizes.all + spare - 1);
    let error = world.fail(world.request("a", ALL)).await;
    let need = sizes.all + spare;
    assert!(
        matches!(*error, Error::DiskFull { need: Some(asked) } if asked == need),
        "{error:?}"
    );
    assert_eq!(saves(&dir), [] as [&str; 0], "it was not even told to wait");
    world.assert_nothing_left(&["a"]);

    // Less is asked for, so there is room.
    let pick = CopyPick {
        world: false,
        ..ALL
    };
    let (made, _) = world.copy("a", pick).await;
    world.assert_nothing_left(&["a", &made.config.id]);
}

#[tokio::test]
async fn the_sizes_tell_the_world_and_all_that_can_go() {
    let world = World::new();
    let dir = world.add("a");
    let size = |paths: &[&str]| -> u64 {
        let sizes = paths
            .iter()
            .map(|path| dir.join(path).metadata().unwrap().len());
        sizes.sum()
    };

    let sizes = copy_sizes(&world.ctx, "a").await.unwrap();

    assert_eq!(sizes.world, size(&WORLD));
    let all = [
        &ALWAYS[..2],
        &["server.properties"],
        &WORLD,
        &CONTENT,
        &SETTINGS,
        &OPS,
        &WHITELIST,
        &BANS,
    ];
    assert_eq!(sizes.all, all.iter().map(|part| size(part)).sum::<u64>());
    let unknown = copy_sizes(&world.ctx, "b").await;
    assert!(
        matches!(unknown, Err(Error::UnknownServer(_))),
        "{unknown:?}"
    );
}

#[tokio::test]
async fn a_copy_that_ends_early_goes_also_with_a_server_json_below_it() {
    let world = World::new();
    let dir = world.add("a");
    write(&dir, "plugins/x/server.json", "{}");
    write(&dir, "old/server.json", "{}");

    // Cancelled when all of it is there.
    let gate = world.hold(Step::Copied);
    let job = world.begin(world.request("a", ALL));
    gate.wait().await;
    world.ctx.jobs.cancel(job);
    gate.open();
    let job = world.ended(job).await;
    assert!(matches!(job.state, JobState::Cancelled), "{:?}", job.state);
    world.assert_nothing_left(&["a"]);

    // Failing at a file that comes after those.
    let held = lock(&dir.join("config/c.toml"));
    let error = world.fail(world.request("a", ALL)).await;
    drop(held);
    assert!(matches!(*error, Error::InUse { .. }), "{error:?}");
    world.assert_nothing_left(&["a"]);

    // And they go along as any other file.
    let (made, _) = world.copy("a", ALL).await;
    assert!(made.dir.join("plugins/x/server.json").is_file());
    assert!(made.dir.join("old/server.json").is_file());
}

#[tokio::test]
async fn a_server_that_ends_while_it_is_copied_is_started_once_that_is_over() {
    let world = World::new();
    world.add("a");
    world.run("a").await;
    let gate = world.hold(Step::Copying);
    let job = world.begin(world.request("a", ALL));
    gate.wait().await;
    assert!(world.backups.busy("a"), "whoever starts it waits");
    assert_eq!(world.backups.jobs().borrow().len(), 0, "it is no backup");

    world.supervisor.stop("a").await.unwrap();
    let (backups, supervisor) = (world.backups.clone(), world.supervisor.clone());
    let started = tokio::spawn(async move {
        backups.until_free("a").await;
        supervisor.start("a", false).await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!started.is_finished(), "it is still copied");
    gate.open();

    // The copy is of the server as it was left, and then that is started.
    let job = world.ended(job).await;
    assert!(matches!(job.state, JobState::Done), "{:?}", job.state);
    let started = tokio::time::timeout(PATIENCE, started).await;
    started.expect("it is not started").unwrap().unwrap();
    assert!(!world.backups.busy("a"));
    let made = world.server(job.server_id.as_ref().unwrap());
    let half = |name: &str| fs::read_to_string(made.dir.join("world").join(name)).unwrap();
    assert_eq!(half("level.dat"), half("region.mca"));
    world.assert_no_mark();
}

#[tokio::test]
async fn a_copy_without_its_whole_core_fails() {
    let world = World::new();
    let elsewhere = world.paths.servers.parent().unwrap().join("elsewhere");

    // A link in place of a folder of the core, whatever else is asked for.
    let dir = world.add("a");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::rename(dir.join("libraries"), elsewhere.join("libraries of a")).unwrap();
    junction(&dir.join("libraries"), &elsewhere.join("libraries of a"));
    for pick in [NONE, ALL] {
        let error = world.fail(world.request("a", pick)).await;
        assert!(
            matches!(&*error, Error::Link { name } if name == "libraries"),
            "{error:?}"
        );
    }
    world.assert_nothing_left(&["a"]);

    // A link in place of what it is started from.
    let dir = world.add("b");
    fs::rename(dir.join("server.jar"), elsewhere.join("server.jar")).unwrap();
    junction(&dir.join("server.jar"), &elsewhere);
    let error = world.fail(world.request("b", NONE)).await;
    assert!(
        matches!(&*error, Error::Link { name } if name == "server.jar"),
        "{error:?}"
    );

    // A file of the core that a running server keeps to itself.
    let dir = world.add("c");
    world.run("c").await;
    let held = lock(&dir.join("libraries/a/a.jar"));
    let error = world.fail(world.request("c", ALL)).await;
    drop(held);
    assert!(
        matches!(&*error, Error::InUse { name } if name == "a.jar"),
        "{error:?}"
    );
    let told = saves_of(&dir, 3).await;
    assert_eq!(told.last().map(String::as_str), Some("save-on"));
    world.assert_nothing_left(&["a", "b", "c"]);
}

#[tokio::test]
async fn what_the_jvm_options_name_goes_along() {
    let world = World::new();
    let dir = world.add_with("a", "-Xss1m @flags/mine.txt @\"more flags.txt\"", "");
    write(&dir, "flags/mine.txt", "-Dmine=1");
    write(&dir, "more flags.txt", "-Dmore=1");
    // A link to what never goes along is not told of.
    let elsewhere = world.paths.servers.parent().unwrap().join("elsewhere");
    fs::remove_dir_all(dir.join("logs")).unwrap();
    write(&elsewhere, "latest.log", "");
    junction(&dir.join("logs"), &elsewhere);

    let (made, job) = world.copy("a", NONE).await;

    let expected = set(&[&ALWAYS, &["flags/mine.txt", "more flags.txt"]]);
    assert_eq!(names(&made.dir), expected);
    assert_eq!(warnings(&job), []);
}

#[tokio::test]
async fn a_server_that_lacks_what_it_is_started_from_is_not_copied() {
    let world = World::new();
    // The jar is gone, or a file of arguments that Java is told to read: the
    // copy would be listed and would not start.
    let gone = world.add("jar");
    fs::remove_file(gone.join("server.jar")).unwrap();
    world.add_with("arguments", "@gone.txt", "");
    for id in ["jar", "arguments"] {
        let error = world.fail(world.request(id, ALL)).await;
        let is_missing = matches!(&*error, Error::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound);
        assert!(is_missing, "{id}: {error:?}");
    }
    world.assert_nothing_left(&["jar", "arguments"]);
}

#[tokio::test]
async fn a_link_that_holds_settings_is_counted_for_a_copy_of_the_settings() {
    let world = World::new();
    let dir = world.add("a");
    let elsewhere = world.paths.servers.parent().unwrap().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::rename(dir.join("config"), elsewhere.join("config of a")).unwrap();
    junction(&dir.join("config"), &elsewhere.join("config of a"));
    let pick = CopyPick {
        settings: true,
        ..NONE
    };
    let (made, job) = world.copy("a", pick).await;
    // The settings of Paper behind it did not come along, and that is told.
    assert!(!made.dir.join("config").exists());
    assert_eq!(warnings(&job), [InstallWarning::LinksLeftOut(1)]);
    // Nothing of what was asked for is behind it.
    let (_, job) = world.copy("a", NONE).await;
    assert_eq!(warnings(&job), []);
}

#[tokio::test]
async fn a_copy_opens_the_world_it_holds() {
    let world = World::new();
    let dir = world.add("a");
    world.run("a").await;
    // Set for the next start, while it runs with the world it was started with.
    let port = settings(&dir).get("server-port").unwrap().to_string();
    let next = format!("server-ip=127.0.0.1\nserver-port={port}\nlevel-name=next\n");
    write(&dir, "server.properties", &next);

    let (made, _) = world.copy("a", ALL).await;
    assert!(made.dir.join("world/level.dat").is_file());
    assert_eq!(settings(&made.dir).get("level-name"), Some("world"));

    // Its data packs wait where the copy makes its world.
    let pick = CopyPick {
        world: false,
        ..ALL
    };
    let (made, _) = world.copy("a", pick).await;
    assert!(made.dir.join("world/datapacks/pack.zip").is_file());
    assert_eq!(settings(&made.dir).get("level-name"), Some("world"));

    // With neither, nothing of the copy is of that world: the name that is
    // set stays as it is in the settings.
    let pick = CopyPick {
        settings: true,
        ..NONE
    };
    let (made, _) = world.copy("a", pick).await;
    assert_eq!(settings(&made.dir).get("level-name"), Some("next"));
    world.supervisor.stop("a").await.unwrap();
}

#[tokio::test]
async fn a_copy_without_contents_does_not_ask_for_the_server_again_at_its_end() {
    let world = World::new();
    world.add("a");
    let gate = world.hold(Step::Copying);
    let job = world.begin(world.request("a", NONE));
    gate.wait().await;
    // Taken off the list as soon as it is read: until then it is held.
    let store = world.ctx.store.clone();
    let forgotten = std::thread::spawn(move || {
        let start = Instant::now();
        while store.forget("a").is_err() {
            assert!(start.elapsed() < PATIENCE, "it is never let go");
            std::thread::yield_now();
        }
    });
    gate.open();
    let ended = world.ended(job).await;
    forgotten.join().unwrap();
    assert!(matches!(ended.state, JobState::Done), "{:?}", ended.state);
}

#[tokio::test]
async fn the_plans_of_a_copy_are_written_down_before_it_is_listed() {
    let world = World::new();
    world.add("a");
    let record = world.paths.state.join("plans");
    let written = || match fs::read_dir(&record) {
        Ok(found) => found.count(),
        Err(_) => 0,
    };
    assert_eq!(written(), 0);

    // They cannot be written down: there is no copy without its plans.
    fs::write(&record, "").unwrap();
    let error = world.fail(world.request("a", NONE)).await;
    assert!(
        matches!(&*error, Error::Io { .. } | Error::DiskFull { .. }),
        "{error:?}"
    );
    world.assert_nothing_left(&["a"]);
    fs::remove_file(&record).unwrap();

    // The copy cannot be listed, as the list cannot be written: its plans,
    // which were written down by then, go again.
    let list = lock(&world.paths.state.join("servers.json"));
    let error = world.fail(world.request("a", NONE)).await;
    drop(list);
    assert!(!matches!(&*error, Error::Cancelled), "{error:?}");
    // What the locked list keeps from being tidied goes at the next start.
    assert_eq!(world.ctx.store.ids(), ["a"]);
    assert_eq!(written(), 0, "no plans of a server that is not there");

    // Listed, it has them: an end of the app right after the listing, or
    // right before it, leaves a copy with its plans or no copy.
    let (made, job) = world.copy("a", NONE).await;
    assert_eq!(warnings(&job), []);
    assert!(record.join(format!("{}.json", made.config.id)).is_file());
    let plans = world.ctx.plans.get(&made.config.id).unwrap();
    assert_eq!(plans, Plans::for_new_server());
    // Nothing of them is in its folder.
    assert!(!names(&made.dir).iter().any(|name| name.contains("plans")));
}

#[tokio::test]
async fn what_was_found_about_the_connection_does_not_go_along_with_a_copy() {
    let world = World::new();
    world.add("a");
    let reach = world.ctx.reach.clone();
    reach
        .change(&world.ctx.store, "a", |kept| {
            kept.domain = Some("play.example.com".to_string());
        })
        .unwrap();
    // The copy listens at another port: none of it holds for that.
    let (made, _) = world.copy("a", ALL).await;
    assert_eq!(reach.get(&made.config.id), Kept::default());
    assert!(reach.get("a").domain.is_some());
}

#[tokio::test]
async fn the_record_of_the_performance_stays_with_its_server() {
    let world = World::new();
    let dir = world.add("a");
    let sizes = copy_sizes(&world.ctx, "a").await.unwrap();
    let record = "\u{FEFF}시각,CPU 평균(%),CPU 최고(%),메모리 평균(MB),메모리 최고(MB),보내기(KB/s),받기(KB/s),접속자\r\n";
    write(&dir, "performance/2026-12-29.csv", record);
    let with = copy_sizes(&world.ctx, "a").await.unwrap();
    assert_eq!(with, sizes);

    let (made, _) = world.copy("a", ALL).await;
    assert!(!made.dir.join("performance").exists());

    write(&dir, "performance/a-plugin.yml", "of a plugin");
    write(&dir, "performance/2026-12-28.csv", "also of a plugin");
    let (made, _) = world.copy("a", ALL).await;
    assert_eq!(
        names(&made.dir.join("performance")),
        set(&[&["2026-12-28.csv", "a-plugin.yml"]])
    );
}
