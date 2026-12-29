//! Changing the mods, plugins and data packs of a server: all of a change or
//! nothing of it, also when the app ends in the middle, and never over what
//! the user did meanwhile. Files come from a server on this computer, and what
//! is taken out goes to a folder that stands in for the Recycle Bin.

mod fake;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mcsm_core::backup::moment::{self, Moment};
use mcsm_core::backup::service::{Options, Step};
use mcsm_core::backup::{Backups, Cause, Tab, What};
use mcsm_core::catalog::Catalog;
use mcsm_core::content::Own;
use mcsm_core::content::choose::Put;
use mcsm_core::content::modrinth::{Channel, How, Modrinth, Need, Version, VersionFile};
use mcsm_core::content::{
    Applied, ChangeId, Contents, Edit, From, Item, ItemId, Kind, Left, Seen, Sha512, Told, Waiting,
    Why,
};
use mcsm_core::copy::{CopyPick, CopyRequest};
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::{JobState, JobView, Jobs};
use mcsm_core::model::{ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::plans::{PlanStore, When};
use mcsm_core::run::{self, RunState, Supervisor};
use mcsm_core::store::Store;
use mcsm_core::{CoreCtx, Error};
use serde_json::{Value, json};
use sha2::Digest;
use tempfile::TempDir;
use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use fake::{Unwritable, config, fake_server, free_port, java_exe};

const PATIENCE: Duration = Duration::from_secs(30);
/// The one server of most tests.
const ID: &str = "a";
/// An address at which nobody answers.
const NOWHERE: &str = "http://127.0.0.1:1";

/// For a child: the folder of the app, where files come from, and the moment
/// at which it ends with how often that comes first.
const WHERE: &str = "MCSM_TEST_CONTENT_DIR";
const CDN: &str = "MCSM_TEST_CONTENT_CDN";
const WHEN: &str = "MCSM_TEST_CONTENT_AT";
const PACK: &str = "MCSM_TEST_CONTENT_PACK";
/// How a child ends, unlike a test that passes or fails.
const ENDED: u32 = 77;

type Hook = Box<dyn FnMut(Step) + Send>;

struct World {
    ctx: CoreCtx,
    paths: Paths,
    supervisor: Arc<Supervisor>,
    backups: Arc<Backups>,
    contents: Arc<Contents>,
    hook: Arc<Mutex<Option<Hook>>>,
    free: Arc<Mutex<Option<u64>>>,
    /// Whether the Recycle Bin takes anything.
    bin_works: Arc<AtomicBool>,
    servers: Mutex<Vec<PathBuf>>,
    root: PathBuf,
    cdn: String,
    _dir: Option<TempDir>,
}

impl World {
    /// The app in a folder of its own, which takes files from `cdn`.
    fn new(cdn: &str) -> World {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World::open(dir.path(), cdn);
        world._dir = Some(dir);
        world
    }

    /// The app in `root`, with what an earlier one left there.
    fn open(root: &Path, cdn: &str) -> World {
        World::open_with(root, cdn, true)
    }

    /// `open`, with a folder that stands in for the Recycle Bin or without.
    fn open_with(root: &Path, cdn: &str, stand_in: bool) -> World {
        let paths = Paths::with_roots(&root.join("home"), &root.join("local"));
        let http = Arc::new(Http::new(&paths).unwrap());
        let store = Arc::new(Store::open(&paths).unwrap());
        let modrinth = Modrinth::at(http.clone(), format!("{cdn}/v2"));
        let contents = Contents::new(&paths, store.clone(), http.clone(), modrinth);
        let ctx = CoreCtx {
            paths: paths.clone(),
            contents: contents.clone(),
            store,
            java: Arc::new(JavaStore::new(&paths).with_sources(NOWHERE, NOWHERE)),
            catalog: Catalog::open(&paths, http.clone()),
            jobs: Arc::new(Jobs::new()),
            layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: mcsm_core::cores::Cores::open(&paths),
            reach: mcsm_core::reach::Reach::open(&paths),
            http,
        };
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
            held_limit: Duration::from_millis(200),
            free_disk: Arc::new(move |_| *told.lock().unwrap()),
            on_step: Arc::new(move |step| {
                // Not kept locked: it can wait.
                let hook = hooked.lock().unwrap().take();
                if let Some(mut hook) = hook {
                    hook(step);
                    hooked.lock().unwrap().get_or_insert(hook);
                }
            }),
            ..Options::default()
        };
        let bin_works = Arc::new(AtomicBool::new(true));
        let (bin, works) = (root.join("bin"), bin_works.clone());
        let stands_in: mcsm_core::content::Bin = Arc::new(move |server, at| {
            let name = at.rsplit('/').next().unwrap().to_string();
            if !works.load(Ordering::SeqCst) {
                return Err(Error::NoRecycleBin { name });
            }
            fs::create_dir_all(&bin).unwrap();
            fs::rename(server.dir.join(at), bin.join(name)).unwrap();
            Ok(())
        });
        if stand_in {
            contents.trash_with(stands_in);
        }
        World {
            backups: Backups::with_options(ctx.clone(), supervisor.clone(), options),
            ctx,
            paths,
            supervisor,
            contents,
            hook,
            free,
            bin_works,
            servers: Mutex::default(),
            root: root.to_path_buf(),
            cdn: cdn.to_string(),
            _dir: None,
        }
    }

    /// The same as the app finds it when it is started again.
    fn again(&self) -> World {
        World::open(&self.root, &self.cdn)
    }

    /// Lists a Paper server that is off, which takes plugins and data packs.
    fn add(&self, id: &str) -> PathBuf {
        self.add_as(id, ServerKind::Paper)
    }

    /// Lists a server of this kind that is off.
    fn add_as(&self, id: &str, kind: ServerKind) -> PathBuf {
        let dir = self.paths.servers.join(id);
        let config = ServerConfig {
            kind,
            ..config(id, "")
        };
        self.ctx.store.add(&dir, &config).unwrap();
        self.servers.lock().unwrap().push(dir.clone());
        fs::write(dir.join("server.jar"), "").unwrap();
        // For the fake server, which holds nothing of the game: nobody agrees
        // to anything here.
        fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
        let settings = format!("server-ip=127.0.0.1\nserver-port={}\n", free_port());
        fs::write(dir.join("server.properties"), settings).unwrap();
        dir
    }

    /// Starts a server and waits until it runs.
    async fn run(&self, id: &str) {
        let exe = java_exe(&self.paths);
        if !exe.exists() {
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(exe, fake_server()).unwrap();
        }
        self.supervisor.start(id, false).await.unwrap();
        self.until(id, |state| matches!(state, RunState::Running { .. }))
            .await;
    }

    async fn stop(&self, id: &str) {
        self.supervisor.stop(id).await.unwrap();
        self.until(id, RunState::is_off).await;
    }

    async fn until(&self, id: &str, mut done: impl FnMut(&RunState) -> bool) {
        let mut state = self.supervisor.state(id);
        let reached = state.wait_for(|now| done(&now.state));
        tokio::time::timeout(PATIENCE, reached)
            .await
            .expect("it does not come to that state")
            .unwrap();
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.paths.servers.join(id)
    }

    async fn change(&self, edits: Vec<Edit>) -> mcsm_core::Result<mcsm_core::content::Done> {
        self.change_of(ID, edits).await
    }

    async fn change_of(
        &self,
        id: &str,
        edits: Vec<Edit>,
    ) -> mcsm_core::Result<mcsm_core::content::Done> {
        let on = Arc::new(|_, _| {});
        let cancel = CancellationToken::new();
        self.contents
            .change(&self.backups, id, edits, on, cancel)
            .await
    }

    async fn apply(&self) -> Applied {
        self.contents.apply(&self.backups, ID).await.unwrap()
    }

    async fn list(&self, kind: Kind) -> Vec<Item> {
        self.contents.list(ID, kind).await.unwrap()
    }

    /// The id of what has this name in the folder now.
    async fn item(&self, kind: Kind, file: &str) -> ItemId {
        let listed = self.list(kind).await;
        let found = listed.iter().find(|item| item.file == file);
        found
            .unwrap_or_else(|| panic!("{file} is not listed"))
            .at
            .clone()
    }

    fn waits_file(&self) -> PathBuf {
        let name = format!("{ID}.next.json");
        self.paths.state.join("content").join(name)
    }

    /// What the Recycle Bin of the test holds.
    fn bin(&self) -> BTreeMap<String, Vec<u8>> {
        files_below(&self.root.join("bin"))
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

/// The files below a folder with what is in them, by their place in it.
fn files_below(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut left = vec![(folder.to_path_buf(), String::new())];
    while let Some((folder, at)) = left.pop() {
        for entry in fs::read_dir(&folder).into_iter().flatten() {
            let entry = entry.unwrap();
            let name = format!("{at}{}", entry.file_name().to_str().unwrap());
            if entry.file_type().unwrap().is_dir() {
                left.push((entry.path(), format!("{name}/")));
            } else {
                found.insert(name, fs::read(entry.path()).unwrap());
            }
        }
    }
    found
}

fn names(files: &BTreeMap<String, Vec<u8>>) -> Vec<&str> {
    files.keys().map(String::as_str).collect()
}

fn write(dir: &Path, at: &str, bytes: &[u8]) {
    let file = dir.join(at);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, bytes).unwrap();
}

fn sha512(bytes: &[u8]) -> Sha512 {
    Sha512(sha2::Sha512::digest(bytes).into())
}

/// A server that gives each of these files at `/files/<name>`.
async fn cdn(files: &[(&str, &[u8])]) -> MockServer {
    let server = MockServer::start().await;
    for (name, bytes) in files {
        Mock::given(method("GET"))
            .and(path(format!("/files/{name}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.to_vec()))
            .mount(&server)
            .await;
    }
    server
}

/// A version of Modrinth's with one file, which is at `cdn`.
fn version(cdn: &str, project: &str, number: &str, name: &str, bytes: &[u8]) -> Version {
    Version {
        id: format!("{project}-{number}"),
        project: project.to_string(),
        number: number.to_string(),
        channel: Channel::Release,
        published: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        games: Vec::new(),
        loaders: Vec::new(),
        environment: None,
        needs: Vec::new(),
        files: vec![VersionFile {
            name: name.to_string(),
            url: format!("{cdn}/files/{name}"),
            sha512: sha512(bytes),
            size: bytes.len() as u64,
        }],
    }
}

fn put(kind: Kind, version: Version, over: Option<ItemId>) -> Edit {
    Edit::Put(Put {
        kind,
        title: format!("The {}", version.project),
        slug: version.project.clone(),
        version,
        icon: None,
        terrain: None,
        over,
    })
}

fn plugin(cdn: &str, project: &str, number: &str, name: &str, bytes: &[u8]) -> Edit {
    put(
        Kind::Plugin,
        version(cdn, project, number, name, bytes),
        None,
    )
}

fn plugin_over(cdn: &str, number: &str, name: &str, bytes: &[u8], over: ItemId) -> Edit {
    let version = version(cdn, "alpha", number, name, bytes);
    put(Kind::Plugin, version, Some(over))
}

/// Sets when a file was last written back by so many days.
fn age(file: &Path, days: u64) {
    let then = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
    let opened = fs::OpenOptions::new().write(true).open(file).unwrap();
    opened.set_modified(then).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn all_that_is_chosen_is_put_in_or_nothing() {
    let files = cdn(&[("one.jar", b"one"), ("two.jar", b"two")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);

    // The second file is not what Modrinth said it is.
    let mut wrong = version(&files.uri(), "two", "1", "two.jar", b"two");
    wrong.files[0].sha512 = sha512(b"something else");
    let edits = vec![
        plugin(&files.uri(), "one", "1", "one.jar", b"one"),
        put(Kind::Plugin, wrong, None),
    ];
    let refused = world.change(edits).await;
    assert!(
        matches!(refused, Err(Error::HashMismatch { .. })),
        "{refused:?}"
    );
    assert!(files_below(&dir.join("plugins")).is_empty());
    assert_eq!(world.contents.waiting(ID), 0);
    assert!(!world.waits_file().exists());

    let edits = vec![
        plugin(&files.uri(), "one", "1", "one.jar", b"one"),
        plugin(&files.uri(), "two", "1", "two.jar", b"two"),
    ];
    let done = world.change(edits).await.unwrap();
    assert_eq!((done.told, done.left), (Told::Now, Vec::new()));
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["one.jar", "two.jar"]);
    assert_eq!(now["two.jar"], b"two");
    assert!(!world.waits_file().exists());
    assert!(!dir.join(".mcsm-restore").exists());

    // What Modrinth said of them is noted with them.
    let listed = world.list(Kind::Plugin).await;
    let from: Vec<&From> = listed.iter().map(|item| &item.from).collect();
    assert!(
        matches!(from[0], From::Modrinth { project, .. } if project == "one"),
        "{from:?}"
    );
    assert_eq!(listed[1].name, "The two");
    assert_eq!(listed[1].version.as_deref(), Some("1"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_leaves_the_folder_or_an_address_of_another_host_is_refused() {
    let files = cdn(&[("one.jar", b"one")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    for name in [
        "../one.jar",
        "a/one.jar",
        "one.txt",
        "con.jar",
        "one.jar.disabled",
    ] {
        let edit = plugin(&files.uri(), "one", "1", name, b"one");
        let refused = world.change(vec![edit]).await;
        assert!(
            matches!(refused, Err(Error::BadName(_))),
            "{name}: {refused:?}"
        );
    }
    let mut elsewhere = version(&files.uri(), "one", "1", "one.jar", b"one");
    elsewhere.files[0].url = "http://127.0.0.1:9/files/one.jar".to_string();
    let refused = world.change(vec![put(Kind::Plugin, elsewhere, None)]).await;
    assert!(matches!(refused, Err(Error::Request(_))), "{refused:?}");
    // A server of this kind takes no mods.
    let version = version(&files.uri(), "one", "1", "one.jar", b"one");
    let refused = world.change(vec![put(Kind::Mod, version, None)]).await;
    assert!(matches!(refused, Err(Error::BadName(_))), "{refused:?}");
    assert!(files_below(&dir).keys().all(|name| !name.contains("one")));
    assert_eq!(world.contents.waiting(ID), 0);
}

/// What waits for the next start is not offered as an update a second time: the
/// number beside the menu counts what is left to do.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_that_waits_for_the_next_start_is_not_counted() {
    let files = cdn(&[("alpha-2.jar", b"alpha two")]).await;
    let hash: String = sha512(b"alpha one")
        .0
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let known = |id: &str, number: &str, day: u8| {
        serde_json::json!({
            "id": id,
            "project_id": "alpha",
            "version_number": number,
            "version_type": "release",
            "date_published": format!("2026-12-{day:02}T12:00:00Z"),
            "game_versions": ["26.4.1"],
            "loaders": ["paper"],
            "dependencies": [],
            "files": [{
                "filename": format!("alpha-{number}.jar"),
                "url": format!("{}/files/alpha-{number}.jar", files.uri()),
                "hashes": { "sha512": "0".repeat(128) },
                "size": 1,
                "primary": true
            }]
        })
    };
    let answers = [
        ("/v2/version_files", known("alpha-1", "1", 1)),
        ("/v2/version_files/update", known("alpha-2", "2", 5)),
    ];
    for (at, version) in answers {
        let by_hash = serde_json::json!({ hash.clone(): version });
        Mock::given(method("POST"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(by_hash))
            .mount(&files)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/v2/projects"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&files)
        .await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    world.run(ID).await;
    world.contents.look_for_updates(ID).await.unwrap();
    assert_eq!(world.contents.updates(ID), 1);

    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let edit = plugin_over(&files.uri(), "2", "alpha-2.jar", b"alpha two", alpha);
    world.change(vec![edit]).await.unwrap();
    let listed = world.list(Kind::Plugin).await;
    assert!(listed[0].waiting.is_some() && listed[0].newer.is_some());
    assert_eq!(world.contents.updates(ID), 0);
    // Nor does another look bring it back.
    world.contents.look_for_updates(ID).await.unwrap();
    assert_eq!(world.contents.updates(ID), 0);
    world.stop(ID).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_server_changes_right_before_its_next_start() {
    let files = cdn(&[("alpha-2.jar", b"alpha two"), ("new.jar", b"new")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    write(&dir, "plugins/beta.jar", b"beta");
    world.run(ID).await;
    let before = files_below(&dir.join("plugins"));

    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let beta = world.item(Kind::Plugin, "beta.jar").await;
    let edits = vec![
        plugin_over(&files.uri(), "2", "alpha-2.jar", b"alpha two", alpha),
        Edit::Off(beta),
        plugin(&files.uri(), "new", "1", "new.jar", b"new"),
    ];
    let done = world.change(edits).await.unwrap();
    assert_eq!(done.told, Told::AtNextStart);
    // While it is on its folder stays as it is, and the list says what waits.
    assert_eq!(files_below(&dir.join("plugins")), before);
    assert!(!dir.join(".mcsm-restore").exists());
    assert_eq!(world.contents.waiting(ID), 3);
    let listed = world.list(Kind::Plugin).await;
    let waiting: Vec<_> = listed.iter().map(|item| item.waiting.clone()).collect();
    assert_eq!(
        waiting,
        [
            Some(Waiting::Becomes {
                number: "2".to_string(),
                on: true
            }),
            Some(Waiting::Off)
        ]
    );
    // Nor is it changed while it is on, whoever asks.
    let refused = world.contents.apply(&world.backups, ID).await;
    assert!(
        matches!(refused, Err(Error::AlreadyRunning(_))),
        "{refused:?}"
    );
    assert_eq!(files_below(&dir.join("plugins")), before);

    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.left), (3, Vec::new()));
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha-2.jar", "beta.jar.disabled", "new.jar"]);
    assert_eq!(now["alpha-2.jar"], b"alpha two");
    assert_eq!(world.contents.waiting(ID), 0);
    // And a second look has nothing to do.
    assert_eq!(world.apply().await, Applied::default());
    world.run(ID).await;
    world.stop(ID).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_projects_that_are_there_include_those_that_wait_to_be_put_in() {
    let files = cdn(&[("new.jar", b"new")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/own.jar", b"own");
    world.run(ID).await;
    let projects = || world.contents.projects(ID, Kind::Plugin);
    assert_eq!(projects().await.unwrap(), Default::default());

    let edits = vec![plugin(&files.uri(), "new", "1", "new.jar", b"new")];
    let done = world.change(edits).await.unwrap();
    assert_eq!(done.told, Told::AtNextStart);
    assert_eq!(projects().await.unwrap(), ["new".to_string()].into());
    let other = world.contents.projects(ID, Kind::DataPack).await;
    assert_eq!(other.unwrap(), Default::default());

    world.stop(ID).await;
    world.apply().await;
    assert_eq!(projects().await.unwrap(), ["new".to_string()].into());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_asked_back_to_how_it_is_waits_no_more_and_the_last_wish_counts() {
    let files = cdn(&[("alpha-2.jar", b"two"), ("alpha-3.jar", b"three")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"one");
    write(&dir, "plugins/beta.jar", b"beta");
    world.run(ID).await;
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let beta = world.item(Kind::Plugin, "beta.jar").await;

    world.change(vec![Edit::Off(beta.clone())]).await.unwrap();
    assert_eq!(world.contents.waiting(ID), 1);
    world.change(vec![Edit::On(beta)]).await.unwrap();
    assert_eq!(world.contents.waiting(ID), 0);
    assert!(!world.waits_file().exists());

    let two = plugin_over(&files.uri(), "2", "alpha-2.jar", b"two", alpha.clone());
    world.change(vec![two]).await.unwrap();
    let three = plugin_over(&files.uri(), "3", "alpha-3.jar", b"three", alpha.clone());
    world.change(vec![three]).await.unwrap();
    world.change(vec![Edit::Off(alpha)]).await.unwrap();
    assert_eq!(world.contents.waiting(ID), 1);

    world.stop(ID).await;
    assert_eq!(world.apply().await.changed, 1);
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha-3.jar.disabled", "beta.jar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_files_of_one_project_never_wait_to_be_put_in_together() {
    let files = cdn(&[
        ("alpha-2.jar", b"alpha two"),
        ("alpha-3.jar", b"alpha three"),
        ("new-1.jar", b"new one"),
        ("new-2.jar", b"new two"),
        ("other-1.jar", b"other one"),
        ("other-2.jar", b"other two"),
    ])
    .await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    write(&dir, "plugins/own.jar", b"own");
    world.run(ID).await;
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let own = world.item(Kind::Plugin, "own.jar").await;
    let uri = files.uri();

    // One that waits to take the place of a file, and then another version
    // of it that names nothing to take the place of.
    let two = plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha);
    world.change(vec![two]).await.unwrap();
    let three = plugin(&uri, "alpha", "3", "alpha-3.jar", b"alpha three");
    world.change(vec![three]).await.unwrap();
    // One that waits as something new, and then another version of it.
    let one = plugin(&uri, "new", "1", "new-1.jar", b"new one");
    world.change(vec![one]).await.unwrap();
    let two = plugin(&uri, "new", "2", "new-2.jar", b"new two");
    world.change(vec![two]).await.unwrap();
    // And one that waits as something new, and then comes over a file.
    let one = plugin(&uri, "other", "1", "other-1.jar", b"other one");
    world.change(vec![one]).await.unwrap();
    let version = version(&uri, "other", "2", "other-2.jar", b"other two");
    world
        .change(vec![put(Kind::Plugin, version, Some(own))])
        .await
        .unwrap();
    assert_eq!(world.contents.waiting(ID), 3);

    // Two that would get the same name are not both taken.
    let same = plugin(&uri, "another", "1", "new-2.jar", b"new two");
    let refused = world.change(vec![same]).await;
    assert!(matches!(refused, Err(Error::Exists { .. })), "{refused:?}");
    assert_eq!(world.contents.waiting(ID), 3);

    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.left), (3, Vec::new()));
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha-3.jar", "new-2.jar", "other-2.jar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_needs_no_internet_for_it() {
    let files = cdn(&[("alpha-2.jar", b"alpha two")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    world.run(ID).await;
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let edit = plugin_over(&files.uri(), "2", "alpha-2.jar", b"alpha two", alpha);
    world.change(vec![edit]).await.unwrap();
    world.stop(ID).await;
    // Nobody answers any more, and the app was started anew.
    drop(files);
    let later = World::open(&world.root, NOWHERE);
    let started = Instant::now();
    let applied = later.contents.apply(&later.backups, ID).await.unwrap();
    assert_eq!(applied.changed, 1);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(names(&files_below(&dir.join("plugins"))), ["alpha-2.jar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_the_user_changed_meanwhile_is_left_alone_and_told() {
    let files = cdn(&[
        ("alpha-2.jar", b"alpha two"),
        ("lib.jar", b"lib"),
        ("needs-lib.jar", b"needs lib"),
        ("new.jar", b"new"),
    ])
    .await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    write(&dir, "plugins/beta.jar", b"beta");
    write(&dir, "plugins/gamma.jar", b"gamma");
    world.run(ID).await;
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let beta = world.item(Kind::Plugin, "beta.jar").await;
    let gamma = world.item(Kind::Plugin, "gamma.jar").await;
    let mut needing = version(&files.uri(), "needy", "1", "needs-lib.jar", b"needs lib");
    needing.needs = vec![Need {
        project: Some("lib".to_string()),
        version: None,
        how: How::Required,
    }];
    let edits = vec![
        plugin_over(&files.uri(), "2", "alpha-2.jar", b"alpha two", alpha),
        Edit::Off(beta),
        Edit::Out(gamma),
        plugin(&files.uri(), "lib", "1", "lib.jar", b"lib"),
        put(Kind::Plugin, needing, None),
        plugin(&files.uri(), "new", "1", "new.jar", b"new"),
    ];
    assert_eq!(world.change(edits).await.unwrap().told, Told::AtNextStart);

    // Meanwhile, in Explorer: one is written anew, one is removed, one is
    // changed, and a file of the user's own has the name of one that comes.
    write(&dir, "plugins/alpha-1.jar", b"my own build");
    fs::remove_file(dir.join("plugins/beta.jar")).unwrap();
    write(&dir, "plugins/gamma.jar", b"gamma, patched");
    write(&dir, "plugins/lib.jar", b"my own lib");

    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!(applied.changed, 1);
    let mut left: Vec<(&str, Why)> = applied
        .left
        .iter()
        .map(|left| (&*left.title, left.why))
        .collect();
    left.sort_by_key(|(title, _)| *title);
    // Each with its reason. What needs the one that was not put in is not
    // put in either.
    assert_eq!(
        left,
        [
            ("The alpha", Why::Changed),
            ("The lib", Why::Changed),
            ("The needy", Why::Needs),
            ("beta.jar", Why::Changed),
            ("gamma.jar", Why::Changed),
        ]
    );
    let now = files_below(&dir.join("plugins"));
    assert_eq!(
        names(&now),
        ["alpha-1.jar", "gamma.jar", "lib.jar", "new.jar"]
    );
    assert_eq!(now["alpha-1.jar"], b"my own build");
    assert_eq!(now["gamma.jar"], b"gamma, patched");
    assert_eq!(now["lib.jar"], b"my own lib");
    assert!(world.bin().is_empty());
    // It is given up, and the next start has nothing to do.
    assert_eq!(world.contents.waiting(ID), 0);
    assert_eq!(world.apply().await, Applied::default());
}

#[tokio::test(flavor = "multi_thread")]
async fn off_and_on_and_out_and_back_for_a_jar_a_zip_and_a_folder() {
    let files = cdn(&[("alpha-2.jar", b"alpha two")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world/datapacks/zipped.zip", b"a zip");
    write(&dir, "world/datapacks/folder/pack.mcmeta", b"{}");
    write(&dir, "world/datapacks/folder/data/a.json", b"{}");
    let all = |world: &World| {
        let mut all = files_below(&world.dir(ID).join("plugins"));
        all.extend(files_below(&world.dir(ID).join("world")));
        all.remove("level.dat");
        all.keys().cloned().collect::<Vec<String>>()
    };

    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let zipped = world.item(Kind::DataPack, "zipped.zip").await;
    let folder = world.item(Kind::DataPack, "folder").await;
    let off = vec![
        Edit::Off(alpha.clone()),
        Edit::Off(zipped.clone()),
        Edit::Off(folder.clone()),
    ];
    assert_eq!(world.change(off).await.unwrap().told, Told::Now);
    assert_eq!(
        all(&world),
        [
            "alpha-1.jar.disabled",
            "datapacks-disabled/folder/data/a.json",
            "datapacks-disabled/folder/pack.mcmeta",
            "datapacks/zipped.zip.disabled",
        ]
    );
    assert!(world.list(Kind::Plugin).await.iter().all(|item| !item.on));
    assert!(world.list(Kind::DataPack).await.iter().all(|item| !item.on));

    // A file that has the name it would get is in the way, and nothing is
    // turned on then.
    write(&dir, "plugins/alpha-1.jar", b"another one");
    let off_one = world.item(Kind::Plugin, "alpha-1.jar.disabled").await;
    let refused = world.change(vec![Edit::On(off_one.clone()), Edit::On(zipped.clone())]);
    let refused = refused.await;
    assert!(matches!(refused, Err(Error::Exists { .. })), "{refused:?}");
    assert!(dir.join("world/datapacks/zipped.zip.disabled").exists());
    fs::remove_file(dir.join("plugins/alpha-1.jar")).unwrap();

    let alpha = world.item(Kind::Plugin, "alpha-1.jar.disabled").await;
    let on = vec![Edit::On(alpha.clone()), Edit::On(zipped), Edit::On(folder)];
    world.change(on).await.unwrap();
    assert_eq!(
        all(&world),
        [
            "alpha-1.jar",
            "datapacks/folder/data/a.json",
            "datapacks/folder/pack.mcmeta",
            "datapacks/zipped.zip",
        ]
    );
    assert_eq!(
        fs::read(dir.join("plugins/alpha-1.jar")).unwrap(),
        b"alpha one"
    );

    // Another version, and back to the one before.
    let newer = plugin_over(&files.uri(), "2", "alpha-2.jar", b"alpha two", alpha);
    world.change(vec![newer]).await.unwrap();
    let listed = world.list(Kind::Plugin).await;
    assert_eq!(listed[0].file, "alpha-2.jar");
    assert_eq!(listed[0].before.as_deref(), Some("alpha-1.jar"));
    world
        .change(vec![Edit::Back(listed[0].at.clone())])
        .await
        .unwrap();
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha-1.jar"]);
    assert_eq!(now["alpha-1.jar"], b"alpha one");

    let out = vec![
        Edit::Out(world.item(Kind::Plugin, "alpha-1.jar").await),
        Edit::Out(world.item(Kind::DataPack, "zipped.zip").await),
        Edit::Out(world.item(Kind::DataPack, "folder").await),
    ];
    world.change(out).await.unwrap();
    assert_eq!(all(&world), Vec::<String>::new());
    assert_eq!(
        names(&world.bin()),
        [
            "alpha-1.jar",
            "folder/data/a.json",
            "folder/pack.mcmeta",
            "zipped.zip"
        ]
    );
    assert!(!dir.join(".mcsm-restore").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_taken_out_is_in_the_recycle_bin_and_can_be_put_back() {
    let files = cdn(&[("alpha.jar", b"alpha")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    let alpha = plugin(&files.uri(), "alpha", "1", "alpha.jar", b"alpha");
    world.change(vec![alpha]).await.unwrap();
    write(&dir, "plugins/own.jar", b"my own");
    write(&dir, "plugins/alpha/config.yml", b"a: 1");

    // A drive without a Recycle Bin: nothing goes, and it is told.
    world.bin_works.store(false, Ordering::SeqCst);
    let own = world.item(Kind::Plugin, "own.jar").await;
    let done = world.change(vec![Edit::Out(own.clone())]).await.unwrap();
    let left = |why| {
        vec![Left {
            title: "own.jar".to_string(),
            why,
        }]
    };
    assert_eq!(done.left, left(Why::NoRecycleBin));
    assert!(dir.join("plugins/own.jar").exists());
    // At a start it is told as well, and keeps the server from nothing: the
    // folder is whole.
    world.run(ID).await;
    let waits = world.change(vec![Edit::Out(own.clone())]).await.unwrap();
    assert_eq!(waits.told, Told::AtNextStart);
    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!(
        (applied.changed, applied.left),
        (0, left(Why::NoRecycleBin))
    );
    assert!(dir.join("plugins/own.jar").exists());
    assert_eq!(world.contents.waiting(ID), 0);
    // And so is any other way in which it cannot be taken out.
    let again = world.again();
    again
        .contents
        .trash_with(Arc::new(|_, _| Err(Error::Cancelled)));
    let done = again.change(vec![Edit::Out(own.clone())]).await.unwrap();
    assert_eq!(done.left, left(Why::NotTakenOut));
    assert!(dir.join("plugins/own.jar").exists());
    drop(again);
    world.bin_works.store(true, Ordering::SeqCst);

    let alpha = world.item(Kind::Plugin, "alpha.jar").await;
    let done = world
        .change(vec![Edit::Out(alpha), Edit::Out(own)])
        .await
        .unwrap();
    assert_eq!(done.left, Vec::new());
    let bin = world.bin();
    assert_eq!(names(&bin), ["alpha.jar", "own.jar"]);
    assert_eq!(bin["own.jar"], b"my own");
    // Its settings stay.
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha/config.yml"]);

    let told = world
        .contents
        .take_back(&world.backups, ID, done.change.clone());
    assert_eq!(told.await.unwrap(), Told::Now);
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha.jar", "alpha/config.yml", "own.jar"]);
    assert_eq!(now["own.jar"], b"my own");
    // With what was known of it.
    let listed = world.list(Kind::Plugin).await;
    let alpha = listed.iter().find(|item| item.file == "alpha.jar").unwrap();
    assert_eq!(alpha.name, "The alpha");
    assert!(matches!(alpha.from, From::Modrinth { .. }));

    // Only the last change can be taken back, and one of another kind of
    // name is none.
    let again = world.contents.take_back(&world.backups, ID, done.change);
    assert!(matches!(again.await, Err(Error::NoSuchChange)));
}

/// Removes from the Recycle Bin of Windows what a test sent there, whatever
/// became of the test.
struct Emptied(String);

impl Emptied {
    /// The items of the bin that were files of this name.
    fn items(&self) -> Vec<trash::TrashItem> {
        let listed = trash::os_limited::list().unwrap_or_default();
        let is_it = |item: &trash::TrashItem| item.name.to_string_lossy() == self.0.as_str();
        listed.into_iter().filter(is_it).collect()
    }
}

impl Drop for Emptied {
    fn drop(&mut self) {
        let _ = trash::os_limited::purge_all(self.items());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_stand_in_what_is_taken_out_is_in_the_recycle_bin_of_windows() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::open_with(dir.path(), NOWHERE, false);
    let server = world.add(ID);
    // A name that nothing else in the bin has.
    let name = format!("{}.jar", uuid::Uuid::new_v4());
    let emptied = Emptied(name.clone());
    write(&server, &format!("plugins/{name}"), b"my own");
    write(&server, "plugins/stays.jar", b"stays");
    let own = world.item(Kind::Plugin, &name).await;
    let done = world.change(vec![Edit::Out(own)]).await.unwrap();
    assert_eq!((done.told, done.left), (Told::Now, Vec::new()));
    assert_eq!(names(&files_below(&server.join("plugins"))), ["stays.jar"]);
    assert_eq!(emptied.items().len(), 1);
    drop(emptied);
}

#[tokio::test(flavor = "multi_thread")]
async fn taking_a_change_back_leaves_what_was_changed_since() {
    let files = cdn(&[("alpha-2.jar", b"alpha two"), ("new.jar", b"new")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let edits = vec![
        plugin_over(&files.uri(), "2", "alpha-2.jar", b"alpha two", alpha),
        plugin(&files.uri(), "new", "1", "new.jar", b"new"),
    ];
    let done = world.change(edits).await.unwrap();
    // The user builds one of them anew.
    write(&dir, "plugins/new.jar", b"new, patched");

    let told = world.contents.take_back(&world.backups, ID, done.change);
    assert_eq!(told.await.unwrap(), Told::Now);
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha-1.jar", "new.jar"]);
    assert_eq!(now["alpha-1.jar"], b"alpha one");
    assert_eq!(now["new.jar"], b"new, patched");
    assert!(world.bin().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_still_waits_is_given_up_when_it_is_taken_back() {
    let files = cdn(&[("new.jar", b"new")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    world.run(ID).await;
    let edit = plugin(&files.uri(), "new", "1", "new.jar", b"new");
    let done = world.change(vec![edit]).await.unwrap();
    assert_eq!(world.contents.waiting(ID), 1);
    let told = world.contents.take_back(&world.backups, ID, done.change);
    assert_eq!(told.await.unwrap(), Told::Now);
    assert_eq!(world.contents.waiting(ID), 0);
    world.stop(ID).await;
    assert_eq!(world.apply().await, Applied::default());
    assert!(files_below(&dir.join("plugins")).is_empty());
}

/// A restart stops the server and then does what waits: where the backup that
/// is made first takes rights, that is said before the server is stopped.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_next_start_takes_rights_for_is_said_before_the_server_is_stopped() {
    let files = cdn(&[("one.jar", b"one")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    world.run(ID).await;
    let one = plugin(&files.uri(), "one", "1", "one.jar", b"one");
    world.change(vec![one]).await.unwrap();
    assert_eq!(world.contents.waiting(ID), 1);
    let ask = async || world.contents.ask_before_start(&world.backups, ID).await;
    // Nothing is in the way while nothing is backed up.
    ask().await.unwrap();

    let every = |plans: &mut mcsm_core::plans::Plans| {
        plans.set_auto_backup(Some(When::Every { minutes: 180 }));
        Ok(())
    };
    world.ctx.plans.change(ID, every).unwrap();
    let locked = world.root.join("locked");
    let lock = Unwritable::new(&locked);
    let mut settings = world.ctx.store.settings();
    settings.servers_dir = locked;
    world.ctx.store.save_settings(&settings).unwrap();
    let told = ask().await;
    assert!(matches!(told, Err(Error::NoRights(_))), "{told:?}");
    // Told, and not done: no backup failed, and what waits, waits.
    assert!(world.backups.take_failed().is_empty());
    assert_eq!(world.contents.waiting(ID), 1);
    drop(lock);
    ask().await.unwrap();
    world.stop(ID).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_worlds_are_backed_up_first_if_the_server_has_automatic_backups() {
    let files = cdn(&[
        ("one.jar", b"one"),
        ("two.jar", b"two"),
        ("three.jar", b"three"),
    ])
    .await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    let causes = async |world: &World| {
        let listed = world.backups.overview(ID).await.unwrap().auto.backups;
        listed.into_iter().map(|one| one.cause).collect::<Vec<_>>()
    };

    // One that makes none is not backed up for it.
    let one = plugin(&files.uri(), "one", "1", "one.jar", b"one");
    world.change(vec![one]).await.unwrap();
    assert_eq!(causes(&world).await, []);

    let every = |plans: &mut mcsm_core::plans::Plans| {
        plans.set_auto_backup(Some(When::Every { minutes: 180 }));
        Ok(())
    };
    world.ctx.plans.change(ID, every).unwrap();
    let two = plugin(&files.uri(), "two", "1", "two.jar", b"two");
    world.change(vec![two]).await.unwrap();
    assert_eq!(causes(&world).await, [Cause::BeforeContent]);
    assert!(dir.join("plugins/two.jar").exists());

    // If it cannot be backed up nothing is changed, and nothing waits.
    *world.free.lock().unwrap() = Some(0);
    let three = plugin(&files.uri(), "three", "1", "three.jar", b"three");
    let refused = world.change(vec![three]).await;
    assert!(matches!(refused, Err(Error::NoRoom { .. })), "{refused:?}");
    assert!(!dir.join("plugins/three.jar").exists());
    assert_eq!(world.contents.waiting(ID), 0);
    assert_eq!(causes(&world).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_start_that_fails_names_the_change_and_one_that_runs_does_not() {
    let files = cdn(&[("one.jar", b"one"), ("two.jar", b"two")]).await;
    let world = World::new(&files.uri());
    world.add(ID);
    assert_eq!(world.contents.failed_after(ID), None);
    let one = plugin(&files.uri(), "one", "1", "one.jar", b"one");
    let done = world.change(vec![one]).await.unwrap();
    assert_eq!(world.contents.failed_after(ID), Some(done.change.clone()));
    // Also after the app was started again.
    let later = world.again();
    assert_eq!(later.contents.failed_after(ID), Some(done.change.clone()));

    // A run that began before this change says nothing of it.
    later.contents.ran(ID, &later.change_id_of_nothing());
    assert_eq!(later.contents.failed_after(ID), Some(done.change.clone()));
    later.contents.ran(ID, &done.change);
    assert_eq!(later.contents.failed_after(ID), None);
    assert_eq!(later.again().contents.failed_after(ID), None);

    // A change that takes one back is not offered to be taken back itself.
    let two = plugin(&files.uri(), "two", "1", "two.jar", b"two");
    let done = world.again().change(vec![two]).await.unwrap();
    let world = world.again();
    let change: ChangeId = done.change;
    assert_eq!(world.contents.failed_after(ID), Some(change.clone()));
    let back = world.contents.take_back(&world.backups, ID, change);
    back.await.unwrap();
    assert_eq!(world.contents.failed_after(ID), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_kept_goes_after_thirty_days() {
    let files = cdn(&[
        ("alpha-2.jar", b"alpha two"),
        ("beta-2.jar", b"beta two"),
        ("unused.jar", b"unused"),
    ])
    .await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    write(&dir, "plugins/beta-1.jar", b"beta one");
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let beta = world.item(Kind::Plugin, "beta-1.jar").await;
    let edits = vec![
        plugin_over(&files.uri(), "2", "alpha-2.jar", b"alpha two", alpha),
        put(
            Kind::Plugin,
            version(&files.uri(), "beta", "2", "beta-2.jar", b"beta two"),
            Some(beta),
        ),
    ];
    world.change(edits).await.unwrap();
    let old = world.paths.state.join("content").join(ID).join("old");
    let cache = world.paths.cache.join("content");
    let kept = |sha: Sha512| old.join(sha.hex());
    assert_eq!(fs::read(kept(sha512(b"alpha one"))).unwrap(), b"alpha one");
    assert!(cache.join(sha512(b"alpha two").hex()).exists());

    // Thirty-one days later for one of each, and the app is started.
    age(&kept(sha512(b"alpha one")), 31);
    age(&kept(sha512(b"beta one")), 29);
    age(&cache.join(sha512(b"alpha two").hex()), 31);
    age(&cache.join(sha512(b"beta two").hex()), 29);
    // And what was fetched from an address and never put in, by its time.
    for (name, days) in [
        ("own-0a1b2c3d-1111-4222-8333-444455556666", 31),
        ("own-0a1b2c3d-1111-4222-8333-777788889999", 29),
    ] {
        fs::write(cache.join(name), "fetched").unwrap();
        age(&cache.join(name), days);
    }
    let world = world.again();
    world.contents.expire();
    assert!(!kept(sha512(b"alpha one")).exists());
    assert!(kept(sha512(b"beta one")).exists());
    assert!(!cache.join(sha512(b"alpha two").hex()).exists());
    assert!(cache.join(sha512(b"beta two").hex()).exists());
    assert!(
        !cache
            .join("own-0a1b2c3d-1111-4222-8333-444455556666")
            .exists()
    );
    assert!(
        cache
            .join("own-0a1b2c3d-1111-4222-8333-777788889999")
            .exists()
    );

    // What is gone is not offered any more, and cannot be asked for.
    let listed = world.list(Kind::Plugin).await;
    let before: Vec<_> = listed.iter().map(|item| item.before.clone()).collect();
    assert_eq!(before, [None, Some("beta-1.jar".to_string())]);
    let refused = world.change(vec![Edit::Back(listed[0].at.clone())]).await;
    assert!(matches!(refused, Err(Error::NoSuchChange)), "{refused:?}");
    world
        .change(vec![Edit::Back(listed[1].at.clone())])
        .await
        .unwrap();
    assert_eq!(
        names(&files_below(&dir.join("plugins"))),
        ["alpha-2.jar", "beta-1.jar"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_takes_along_what_is_off_and_what_waits() {
    let files = cdn(&[("alpha.jar", b"alpha"), ("new.jar", b"new")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    let alpha = plugin(&files.uri(), "alpha", "1", "alpha.jar", b"alpha");
    world.change(vec![alpha]).await.unwrap();
    write(&dir, "plugins/beta.jar", b"beta");
    let beta = world.item(Kind::Plugin, "beta.jar").await;
    world.change(vec![Edit::Off(beta)]).await.unwrap();
    world.run(ID).await;
    let new = plugin(&files.uri(), "new", "1", "new.jar", b"new");
    assert_eq!(
        world.change(vec![new]).await.unwrap().told,
        Told::AtNextStart
    );

    let request = CopyRequest {
        from: ID.to_string(),
        name: "the copy".to_string(),
        pick: CopyPick::default(),
        eula_accepted: true,
        parent_dir: None,
    };
    let job = world
        .ctx
        .jobs
        .start_copy(world.ctx.clone(), world.backups.clone(), request);
    let mut jobs = world.ctx.jobs.watch();
    let of = |jobs: &[JobView]| jobs.iter().find(|one| one.id == job).cloned().unwrap();
    let over = jobs.wait_for(|jobs| !matches!(of(jobs).state, JobState::Active));
    let ended = tokio::time::timeout(PATIENCE, over).await.unwrap().unwrap();
    let ended = of(&ended);
    assert!(matches!(ended.state, JobState::Done), "{:?}", ended.state);
    let copy = ended.server_id.unwrap();
    world.servers.lock().unwrap().push(world.dir(&copy));
    let copied = world
        .ctx
        .store
        .with_server(&copy, |server| Ok(server.dir.clone()));
    let copied = copied.unwrap();

    assert_eq!(
        names(&files_below(&copied.join("plugins"))),
        ["alpha.jar", "beta.jar.disabled"]
    );
    // What was known of the files, and what waits, is the copy's too.
    let listed = world.contents.list(&copy, Kind::Plugin).await.unwrap();
    let named: Vec<(&str, bool)> = listed.iter().map(|item| (&*item.name, item.on)).collect();
    assert_eq!(named, [("beta.jar", false), ("The alpha", true)]);
    assert_eq!(world.contents.waiting(&copy), 1);
    let applied = world.contents.apply(&world.backups, &copy).await.unwrap();
    assert_eq!(applied.changed, 1);
    assert_eq!(fs::read(copied.join("plugins/new.jar")).unwrap(), b"new");
    // And the server it was copied from still waits for its own.
    assert_eq!(world.contents.waiting(ID), 1);
    assert!(!dir.join("plugins/new.jar").exists());
    world.stop(ID).await;

    // A server that is taken off the list leaves nothing behind.
    world.ctx.store.forget(&copy).unwrap();
    world.contents.forget(&copy);
    let state = world.paths.state.join("content");
    let left: Vec<String> = files_below(&state).into_keys().collect();
    assert!(left.iter().all(|name| !name.contains(&copy)), "{left:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_during_a_restore_or_core_change_is_refused() {
    let files = cdn(&[("one.jar", b"one")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    write(&dir, "plugins/own.jar", b"own");
    let own = world.item(Kind::Plugin, "own.jar").await;
    let made = world.backups.auto(ID, Cause::Manual).await.unwrap();
    let mcsm_core::backup::Auto::Made(backup) = made else {
        panic!("nobody was there");
    };
    write(&dir, "world/level.dat", b"played on");

    // The backup is being put back, and is held in the middle of it.
    let (tell, reached) = mpsc::channel();
    let (open, opened) = mpsc::channel::<()>();
    let mut once = Some((tell, opened));
    *world.hook.lock().unwrap() = Some(Box::new(move |step| {
        if step == Step::Swapping
            && let Some((tell, opened)) = once.take()
        {
            tell.send(()).unwrap();
            let _ = opened.recv();
        }
    }));
    let (backups, id) = (world.backups.clone(), backup.id.clone());
    let restoring =
        tokio::spawn(async move { backups.restore(ID, Tab::Auto, &id, What::World, true).await });
    let start = Instant::now();
    while reached.try_recv().is_err() {
        assert!(start.elapsed() < PATIENCE, "it does not come there");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let one = plugin(&files.uri(), "one", "1", "one.jar", b"one");
    for edit in [one, Edit::Off(own.clone()), Edit::Out(own.clone())] {
        let refused = world.change(vec![edit]).await;
        assert!(matches!(refused, Err(Error::Changing(_))), "{refused:?}");
    }
    let last = ChangeId::clone(&world.change_id_of_nothing());
    let refused = world.contents.take_back(&world.backups, ID, last).await;
    assert!(matches!(refused, Err(Error::Changing(_))), "{refused:?}");
    assert_eq!(world.contents.waiting(ID), 0);
    assert_eq!(names(&files_below(&dir.join("plugins"))), ["own.jar"]);

    open.send(()).unwrap();
    restoring.await.unwrap().unwrap();
    world.change(vec![Edit::Off(own)]).await.unwrap();
    assert!(dir.join("plugins/own.jar.disabled").exists());
}

impl World {
    /// The id of a change that was never made, as text of the same kind.
    fn change_id_of_nothing(&self) -> ChangeId {
        serde_json::from_str("\"00000000-0000-4000-8000-000000000000\"").unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_and_cannot_be_read_is_set_aside_and_the_server_starts() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/own.jar", b"own");
    fs::create_dir_all(world.waits_file().parent().unwrap()).unwrap();
    for unreadable in ["{ half of it", r#"{"schema":9,"change":"x","steps":[]}"#] {
        fs::write(world.waits_file(), unreadable).unwrap();
        let world = world.again();
        assert_eq!(world.apply().await, Applied::default());
        assert!(!world.waits_file().exists());
        assert_eq!(world.contents.waiting(ID), 0);
    }
    // Nor does one that names a place outside of the folder do anything.
    let outside = serde_json::json!({
        "schema": 1, "change": "c", "steps": [{
            "kind": "plugin", "title": "t",
            "was": { "path": "../../outside.jar", "sha512": null },
            "then": null,
        }],
    });
    write(&world.root, "outside.jar", b"outside");
    fs::write(world.waits_file(), outside.to_string()).unwrap();
    let world = world.again();
    assert_eq!(world.apply().await, Applied::default());
    assert!(world.root.join("outside.jar").exists());
    assert_eq!(names(&files_below(&dir.join("plugins"))), ["own.jar"]);
    world.run(ID).await;
    world.stop(ID).await;
}

/// A file of this PC that is put in under `name`.
fn own_file(world: &World, name: &str, bytes: &[u8]) -> Edit {
    let from = world.root.join("from").join(name);
    write(&world.root, &format!("from/{name}"), bytes);
    Edit::PutFile {
        from,
        name: name.to_string(),
        kind: Kind::Plugin,
        page: None,
        curseforge: false,
        over: None,
        seen: None,
    }
}

/// Holds a file as a program does that reads it: it cannot be moved.
fn held(file: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .share_mode(SHARE_READ)
        .open(file)
        .unwrap()
}

/// Does the edits, each as a change of its own. For a server that is on they
/// wait, and are done as at its next start.
async fn each(world: &World, on: bool, edits: Vec<Edit>) -> Vec<mcsm_core::Result<Told>> {
    let mut told = Vec::new();
    for edit in edits {
        told.push(world.change(vec![edit]).await.map(|done| done.told));
    }
    if on {
        world.stop(ID).await;
        world.apply().await;
    }
    told
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_put_in_where_one_waits_to_go_takes_its_place() {
    for (on, same) in [(false, true), (false, false), (true, true), (true, false)] {
        let name = format!("on: {on}, same: {same}");
        let world = World::new(NOWHERE);
        let dir = world.add(ID);
        write(&dir, "plugins/pack.jar", b"old");
        if on {
            world.run(ID).await;
        }
        let new: &[u8] = if same { b"old" } else { b"new" };
        let out = Edit::Out(world.item(Kind::Plugin, "pack.jar").await);
        let put = own_file(&world, "pack.jar", new);
        if on {
            let told = each(&world, on, vec![out, put]).await;
            assert!(told.iter().all(|told| told.is_ok()), "{name}: {told:?}");
        } else {
            let done = world.change(vec![out, put]).await.unwrap();
            assert_eq!(done.told, Told::Now, "{name}");
        }
        // Whatever was said of it: the file is there, and nothing went.
        let now = files_below(&dir.join("plugins"));
        assert_eq!(names(&now), ["pack.jar"], "{name}");
        assert_eq!(now["pack.jar"], new, "{name}");
        assert!(world.bin().is_empty(), "{name}");
        assert_eq!(world.contents.waiting(ID), 0, "{name}");
        let old = world.paths.state.join("content").join(ID).join("old");
        let kept = old.join(sha512(b"old").hex());
        assert_eq!(kept.exists(), !same, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_comes_to_a_place_that_another_is_only_to_leave() {
    for on in [false, true] {
        // A file that is turned off, and a new one under its name.
        let world = World::new(NOWHERE);
        let dir = world.add(ID);
        write(&dir, "plugins/x.jar", b"x");
        if on {
            world.run(ID).await;
        }
        let off = Edit::Off(world.item(Kind::Plugin, "x.jar").await);
        let put = own_file(&world, "x.jar", b"another");
        let now = if on {
            let told = each(&world, on, vec![off, put]).await;
            assert!(told[0].is_ok(), "{told:?}");
            assert!(matches!(told[1], Err(Error::Exists { .. })), "{told:?}");
            // What was asked first is done.
            "x.jar.disabled"
        } else {
            let refused = world.change(vec![off, put]).await;
            assert!(matches!(refused, Err(Error::Exists { .. })), "{refused:?}");
            "x.jar"
        };
        let files = files_below(&dir.join("plugins"));
        assert_eq!(names(&files), [now], "on: {on}");
        assert_eq!(files[now], b"x", "on: {on}");

        // Two of one name, of which one is on: they do not change places.
        for first_on in [true, false] {
            let world = World::new(NOWHERE);
            let dir = world.add(ID);
            write(&dir, "plugins/x.jar", b"on");
            write(&dir, "plugins/x.jar.disabled", b"off");
            if on {
                world.run(ID).await;
            }
            let turn_on = Edit::On(world.item(Kind::Plugin, "x.jar.disabled").await);
            let turn_off = Edit::Off(world.item(Kind::Plugin, "x.jar").await);
            let edits = match first_on {
                true => vec![turn_on, turn_off],
                false => vec![turn_off, turn_on],
            };
            let refused = world.change(edits).await;
            assert!(matches!(refused, Err(Error::Exists { .. })), "{refused:?}");
            if on {
                world.stop(ID).await;
                assert_eq!(world.apply().await, Applied::default());
            }
            let files = files_below(&dir.join("plugins"));
            assert_eq!(names(&files), ["x.jar", "x.jar.disabled"]);
            assert_eq!(
                (&*files["x.jar"], &*files["x.jar.disabled"]),
                (&b"on"[..], &b"off"[..])
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn taking_back_the_change_that_waits_leaves_the_ones_before_it() {
    let files = cdn(&[("b.jar", b"b")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/a.jar", b"a");
    write(&dir, "plugins/c.jar", b"c");
    world.run(ID).await;
    let a = world.item(Kind::Plugin, "a.jar").await;
    let c = world.item(Kind::Plugin, "c.jar").await;
    world.change(vec![Edit::Off(a)]).await.unwrap();
    let b = plugin(&files.uri(), "b", "1", "b.jar", b"b");
    let second = world.change(vec![b]).await.unwrap();
    let third = world.change(vec![Edit::Off(c)]).await.unwrap();
    assert_eq!(world.contents.waiting(ID), 3);

    // The one before it is not the last, and cannot be taken back yet.
    let early = world
        .contents
        .take_back(&world.backups, ID, second.change.clone());
    assert!(matches!(early.await, Err(Error::NoSuchChange)));
    let told = world.contents.take_back(&world.backups, ID, third.change);
    assert_eq!(told.await.unwrap(), Told::Now);
    assert_eq!(world.contents.waiting(ID), 2);

    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!(applied.changed, 2);
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["a.jar.disabled", "b.jar", "c.jar"]);
}

#[tokio::test]
async fn of_two_updates_that_wait_the_second_is_taken_back_and_the_first_is_done() {
    let files = cdn(&[("a-2.jar", b"a two"), ("c-2.jar", b"c two")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/a-1.jar", b"a one");
    write(&dir, "plugins/c-1.jar", b"c one");
    world.run(ID).await;
    let update = |project: &str, name: &str, bytes: &[u8], over: ItemId| {
        let version = version(&files.uri(), project, "2", name, bytes);
        put(Kind::Plugin, version, Some(over))
    };
    let a = world.item(Kind::Plugin, "a-1.jar").await;
    let c = world.item(Kind::Plugin, "c-1.jar").await;
    let edit = update("a", "a-2.jar", b"a two", a);
    let first = world.change(vec![edit]).await.unwrap();
    let edit = update("c", "c-2.jar", b"c two", c);
    let second = world.change(vec![edit]).await.unwrap();
    assert_eq!(world.contents.waiting(ID), 2);

    let told = world.contents.take_back(&world.backups, ID, second.change);
    assert_eq!(told.await.unwrap(), Told::Now);
    assert_eq!(world.contents.waiting(ID), 1);
    // One level: what was before that one cannot be taken back after it.
    let again = world.contents.take_back(&world.backups, ID, first.change);
    assert!(matches!(again.await, Err(Error::NoSuchChange)));
    assert_eq!(world.contents.waiting(ID), 1);

    world.stop(ID).await;
    assert_eq!(world.apply().await.changed, 1);
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["a-2.jar", "c-1.jar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_an_earlier_version_wrote_down_as_waiting_is_done() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/a.jar", b"a");
    let sha = sha512(b"a").hex();
    // Without what waited before it.
    let next = serde_json::json!({
        "schema": 1, "change": "c", "steps": [{
            "kind": "plugin", "title": "a.jar",
            "was": { "path": "plugins/a.jar", "sha512": sha },
            "then": { "path": "plugins/a.jar.disabled", "sha512": sha },
        }],
    });
    fs::create_dir_all(world.waits_file().parent().unwrap()).unwrap();
    fs::write(world.waits_file(), next.to_string()).unwrap();
    let world = world.again();
    assert_eq!(world.contents.waiting(ID), 1);
    assert_eq!(world.apply().await.changed, 1);
    assert_eq!(
        names(&files_below(&dir.join("plugins"))),
        ["a.jar.disabled"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_exchange_that_fails_is_told_and_what_waits_stays_for_the_next_start() {
    let files = cdn(&[("alpha-2.jar", b"alpha two")]).await;
    let uri = files.uri();

    // A server that is off: the change fails, and nothing of it waits.
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let reading = held(&dir.join("plugins/alpha-1.jar"));
    let newer = plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha.clone());
    let refused = world.change(vec![newer]).await;
    assert!(matches!(refused, Err(Error::InUse { .. })), "{refused:?}");
    assert_eq!(names(&files_below(&dir.join("plugins"))), ["alpha-1.jar"]);
    assert_eq!(world.contents.waiting(ID), 0);
    assert!(!dir.join(".mcsm-restore").exists());
    drop(reading);

    // One that is on: at its start it fails, all of it still waits, and the
    // next start does it.
    world.run(ID).await;
    let newer = plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha);
    world.change(vec![newer]).await.unwrap();
    world.stop(ID).await;
    let reading = held(&dir.join("plugins/alpha-1.jar"));
    for _ in 0..2 {
        let refused = world.contents.apply(&world.backups, ID).await;
        assert!(matches!(refused, Err(Error::InUse { .. })), "{refused:?}");
        assert_eq!(names(&files_below(&dir.join("plugins"))), ["alpha-1.jar"]);
        assert_eq!(world.contents.waiting(ID), 1);
        assert!(world.waits_file().exists());
        assert!(!dir.join(".mcsm-restore").exists());
    }
    drop(reading);
    assert_eq!(world.apply().await.changed, 1);
    assert_eq!(names(&files_below(&dir.join("plugins"))), ["alpha-2.jar"]);

    // Or what waits is given up, and it starts as it is.
    world.run(ID).await;
    let two = world.item(Kind::Plugin, "alpha-2.jar").await;
    world.change(vec![Edit::Off(two)]).await.unwrap();
    world.stop(ID).await;
    let reading = held(&dir.join("plugins/alpha-2.jar"));
    assert!(world.contents.apply(&world.backups, ID).await.is_err());
    let dropped = world.contents.drop_waiting(&world.backups, ID);
    dropped.await.unwrap();
    assert_eq!(world.apply().await, Applied::default());
    drop(reading);
    assert_eq!(names(&files_below(&dir.join("plugins"))), ["alpha-2.jar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_what_the_user_was_asked_about_is_given_up() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/alpha.jar", b"alpha");
    write(&dir, "plugins/beta.jar", b"beta");
    world.run(ID).await;
    let alpha = world.item(Kind::Plugin, "alpha.jar").await;
    let beta = world.item(Kind::Plugin, "beta.jar").await;
    world.change(vec![Edit::Off(alpha)]).await.unwrap();
    let (count, asked) = world.contents.waiting_as(ID);
    assert_eq!(count, 1);

    // Another change while the question is up: nothing is given up.
    world.change(vec![Edit::Off(beta)]).await.unwrap();
    let dropped = world
        .contents
        .drop_waiting_of(&world.backups, ID, asked.as_ref());
    assert!(!dropped.await.unwrap());
    assert_eq!(world.contents.waiting(ID), 2);

    // Asked anew, the answer counts.
    let (_, asked) = world.contents.waiting_as(ID);
    let dropped = world
        .contents
        .drop_waiting_of(&world.backups, ID, asked.as_ref());
    assert!(dropped.await.unwrap());
    assert_eq!(world.contents.waiting(ID), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cache_that_is_away_keeps_what_waits_and_a_file_that_is_missing_is_left() {
    use mcsm_core::places;
    let files = cdn(&[("one.jar", b"one"), ("two.jar", b"two")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    // The user keeps the cache on another drive.
    let drive = world.root.join("drive");
    fs::create_dir_all(&drive).unwrap();
    places::change(&world.paths, places::Kind::Cache, &drive).unwrap();
    world.run(ID).await;
    let edits = vec![
        plugin(&uri, "one", "1", "one.jar", b"one"),
        plugin(&uri, "two", "1", "two.jar", b"two"),
    ];
    world.change(edits).await.unwrap();
    world.stop(ID).await;

    // The drive is not plugged in.
    let away = world.root.join("away");
    fs::rename(&drive, &away).unwrap();
    let refused = world.contents.apply(&world.backups, ID).await;
    assert!(matches!(refused, Err(Error::PlaceAway(_))), "{refused:?}");
    assert_eq!(world.contents.waiting(ID), 2);
    assert!(files_below(&dir.join("plugins")).is_empty());

    // It is back, without one of the files.
    fs::rename(&away, &drive).unwrap();
    let cached = files_below(&drive);
    let one = cached
        .keys()
        .find(|name| name.ends_with(&sha512(b"one").hex()));
    fs::remove_file(drive.join(one.expect("it was fetched"))).unwrap();
    let applied = world.apply().await;
    assert_eq!(applied.changed, 1);
    let left = vec![Left {
        title: "The one".to_string(),
        why: Why::NotHad,
    }];
    assert_eq!(applied.left, left);
    assert_eq!(names(&files_below(&dir.join("plugins"))), ["two.jar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_put_over_one_that_is_off_and_turned_on_with_it_ends_on() {
    let files = cdn(&[("a-2.jar", b"a two"), ("b-2.jar", b"b two")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "plugins/a-1.jar.disabled", b"a one");
    write(&dir, "plugins/b-1.jar.disabled", b"b one");
    let a = world.item(Kind::Plugin, "a-1.jar.disabled").await;
    let b = world.item(Kind::Plugin, "b-1.jar.disabled").await;
    let put_a = put(
        Kind::Plugin,
        version(&uri, "a", "2", "a-2.jar", b"a two"),
        Some(a.clone()),
    );
    let put_b = put(
        Kind::Plugin,
        version(&uri, "b", "2", "b-2.jar", b"b two"),
        Some(b.clone()),
    );
    // In either order.
    world.change(vec![put_a, Edit::On(a)]).await.unwrap();
    world.change(vec![Edit::On(b), put_b]).await.unwrap();
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["a-2.jar", "b-2.jar"]);
    assert_eq!(now["b-2.jar"], b"b two");
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_are_kept_do_not_go_with_a_record_that_could_not_be_read() {
    let files = cdn(&[
        ("alpha-2.jar", b"alpha two"),
        ("new.jar", b"new"),
        ("more.jar", b"more"),
    ])
    .await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let newer = plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha);
    world.change(vec![newer]).await.unwrap();
    let old = world.paths.state.join("content").join(ID).join("old");
    let kept = old.join(sha512(b"alpha one").hex());
    assert!(kept.exists());

    let record = world.paths.state.join("content").join(format!("{ID}.json"));
    fs::write(&record, "{ half of it").unwrap();
    let world = world.again();
    let new = plugin(&uri, "new", "1", "new.jar", b"new");
    world.change(vec![new]).await.unwrap();
    assert!(dir.join("plugins/new.jar").exists());
    assert_eq!(fs::read(&kept).unwrap(), b"alpha one");

    // Nor after the app is started again, when the record that was begun
    // anew is read as any other: it never named that file.
    let world = world.again();
    let more = plugin(&uri, "more", "1", "more.jar", b"more");
    world.change(vec![more]).await.unwrap();
    assert!(dir.join("plugins/more.jar").exists());
    assert_eq!(fs::read(&kept).unwrap(), b"alpha one");
    // What the record named and names no more goes with the change.
    let more = world.item(Kind::Plugin, "more.jar").await;
    world.change(vec![Edit::Out(more)]).await.unwrap();
    let named = old.join(sha512(b"more").hex());
    assert!(named.exists());
    let new = world.item(Kind::Plugin, "new.jar").await;
    world.change(vec![Edit::Out(new)]).await.unwrap();
    assert!(!named.exists());
    assert_eq!(fs::read(&kept).unwrap(), b"alpha one");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_place_that_is_no_content_is_never_touched() {
    let files = cdn(&[("alpha-2.jar", b"alpha two")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    write(&dir, "plugins/notes.txt", b"notes");
    fs::create_dir_all(world.waits_file().parent().unwrap()).unwrap();
    let step = |kind: &str, was: serde_json::Value| {
        serde_json::json!({
            "schema": 1, "change": "c",
            "steps": [{ "kind": kind, "title": "t", "was": was, "then": null }],
        })
    };
    let text = sha512(b"notes").hex();
    for unsound in [
        step(
            "datapack",
            serde_json::json!({ "path": "world", "sha512": null }),
        ),
        step(
            "datapack",
            serde_json::json!({ "path": "world/level.dat", "sha512": null }),
        ),
        step(
            "plugin",
            serde_json::json!({ "path": "plugins", "sha512": null }),
        ),
        step(
            "plugin",
            serde_json::json!({ "path": "plugins/notes.txt", "sha512": text }),
        ),
        step(
            "mod",
            serde_json::json!({ "path": "plugins/alpha-1.jar", "sha512": null }),
        ),
    ] {
        fs::write(world.waits_file(), unsound.to_string()).unwrap();
        let world = world.again();
        assert_eq!(world.apply().await, Applied::default(), "{unsound}");
        assert!(world.bin().is_empty(), "{unsound}");
    }

    // Nor by what the record says was changed last, or was there before.
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let newer = plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha);
    world.change(vec![newer]).await.unwrap();
    let file = world.paths.state.join("content").join(format!("{ID}.json"));
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let nothing = world.change_id_of_nothing();
    record["last_change"] = serde_json::json!({
        "id": nothing.as_str(), "at": 1_900_000_000, "ran": true,
        "parts": [{
            "kind": "datapack", "title": "w", "was": null,
            "then": { "path": "world", "sha512": null },
        }],
    });
    record["files"]["plugins/alpha-2.jar"]["before"]["file"] = "../../alpha-1.jar".into();
    fs::write(&file, record.to_string()).unwrap();
    let world = world.again();
    let _ = world.contents.take_back(&world.backups, ID, nothing).await;
    let two = world.item(Kind::Plugin, "alpha-2.jar").await;
    let refused = world.change(vec![Edit::Back(two)]).await;
    assert!(matches!(refused, Err(Error::NoSuchChange)), "{refused:?}");
    assert_eq!(fs::read(dir.join("world/level.dat")).unwrap(), b"level");
    assert!(world.bin().is_empty());
    assert_eq!(
        names(&files_below(&dir.join("plugins"))),
        ["alpha-2.jar", "notes.txt"]
    );
    assert_eq!(world.contents.waiting(ID), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_changed_by_hand_and_chosen_again_is_done() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/beta.jar", b"beta");
    world.run(ID).await;
    let beta = world.item(Kind::Plugin, "beta.jar").await;
    world.change(vec![Edit::Off(beta.clone())]).await.unwrap();
    // A build of the user's own, and the same wish once more.
    write(&dir, "plugins/beta.jar", b"beta, by hand");
    world.change(vec![Edit::Off(beta)]).await.unwrap();
    assert_eq!(world.contents.waiting(ID), 1);
    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.left.len()), (1, 0));
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["beta.jar.disabled"]);
    assert_eq!(now["beta.jar.disabled"], b"beta, by hand");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_needs_one_that_is_only_turned_on_is_left_with_it() {
    let files = cdn(&[("lib.jar", b"lib"), ("needy.jar", b"needy")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    let lib = plugin(&uri, "lib", "1", "lib.jar", b"lib");
    world.change(vec![lib]).await.unwrap();
    let lib = world.item(Kind::Plugin, "lib.jar").await;
    world.change(vec![Edit::Off(lib)]).await.unwrap();
    world.run(ID).await;

    let lib = world.item(Kind::Plugin, "lib.jar.disabled").await;
    let mut needing = version(&uri, "needy", "1", "needy.jar", b"needy");
    needing.needs = vec![Need {
        project: Some("lib".to_string()),
        version: None,
        how: How::Required,
    }];
    let edits = vec![Edit::On(lib), put(Kind::Plugin, needing, None)];
    world.change(edits).await.unwrap();
    // The one it needs is gone by the time of the start.
    fs::remove_file(dir.join("plugins/lib.jar.disabled")).unwrap();
    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.left.len()), (0, 2));
    assert!(files_below(&dir.join("plugins")).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn taking_back_leaves_a_part_whose_old_place_the_user_filled() {
    let files = cdn(&[("alpha-2.jar", b"alpha two"), ("new.jar", b"new")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let edits = vec![
        plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha),
        plugin(&uri, "new", "1", "new.jar", b"new"),
    ];
    let done = world.change(edits).await.unwrap();
    write(&dir, "plugins/alpha-1.jar", b"my own again");

    let told = world.contents.take_back(&world.backups, ID, done.change);
    assert_eq!(told.await.unwrap(), Told::Now);
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha-1.jar", "alpha-2.jar"]);
    assert_eq!(now["alpha-1.jar"], b"my own again");
    assert_eq!(names(&world.bin()), ["new.jar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_replaced_by_hand_does_not_keep_what_was_known_of_the_old_one() {
    let files = cdn(&[("alpha.jar", b"alpha")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    let alpha = plugin(&uri, "alpha", "1", "alpha.jar", b"alpha");
    world.change(vec![alpha]).await.unwrap();
    let alpha = world.item(Kind::Plugin, "alpha.jar").await;
    // Not looked at since it was written by hand.
    write(&dir, "plugins/alpha.jar", b"something of my own");
    world.change(vec![Edit::Off(alpha)]).await.unwrap();
    let listed = world.list(Kind::Plugin).await;
    assert_eq!(listed[0].file, "alpha.jar.disabled");
    assert_eq!(listed[0].from, From::Own);
    assert_eq!((&*listed[0].name, &listed[0].version), ("alpha.jar", &None));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_zip_among_the_folders_that_are_off_is_turned_on() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world/datapacks-disabled/zipped.zip", b"a zip");
    let zipped = world.item(Kind::DataPack, "zipped.zip").await;
    world.change(vec![Edit::On(zipped)]).await.unwrap();
    assert!(!dir.join("world/datapacks-disabled/zipped.zip").exists());
    assert_eq!(
        fs::read(dir.join("world/datapacks/zipped.zip")).unwrap(),
        b"a zip"
    );
    let listed = world.list(Kind::DataPack).await;
    assert!(listed[0].on);
    // And off again it is where a file that is off is.
    world
        .change(vec![Edit::Off(listed[0].at.clone())])
        .await
        .unwrap();
    assert!(dir.join("world/datapacks/zipped.zip.disabled").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_written_down_that_would_not_be_read_again() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    write(&dir, "plugins/a.jar", b"a");
    write(&dir, "plugins/b.jar", b"b");
    world.run(ID).await;
    let a = world.item(Kind::Plugin, "a.jar").await;
    let b = world.item(Kind::Plugin, "b.jar").await;
    world.change(vec![Edit::Off(b)]).await.unwrap();
    let waited = fs::read(world.waits_file()).unwrap();

    // A data pack is no file of the kind that a plugin is.
    write(&world.root, "from/pack.zip", b"a pack");
    let pack = Edit::PutFile {
        from: world.root.join("from/pack.zip"),
        name: "pack.zip".to_string(),
        kind: Kind::DataPack,
        page: None,
        curseforge: false,
        over: Some(a),
        seen: None,
    };
    let refused = world.change(vec![pack]).await;
    assert!(matches!(refused, Err(Error::BadName(_))), "{refused:?}");
    // What waited does so still, as it did.
    assert_eq!(fs::read(world.waits_file()).unwrap(), waited);
    assert!(!world.waits_file().with_extension("unread").exists());
    world.stop(ID).await;
    let world = world.again();
    assert_eq!(world.contents.waiting(ID), 1);
    assert!(!world.waits_file().with_extension("unread").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mod_is_put_in_over_a_plugin_of_a_server_that_has_both() {
    let files = cdn(&[("x-2.jar", b"x as a mod")]).await;
    let uri = files.uri();
    for on in [false, true] {
        let world = World::new(&uri);
        let dir = world.add_as(ID, ServerKind::Arclight);
        write(&dir, "plugins/x-1.jar", b"x as a plugin");
        write(&dir, "plugins/other.jar", b"other");
        // Something waits already.
        world.run(ID).await;
        let other = world.item(Kind::Plugin, "other.jar").await;
        world.change(vec![Edit::Off(other)]).await.unwrap();
        if !on {
            world.supervisor.stop(ID).await.unwrap();
            world.until(ID, RunState::is_off).await;
        }
        let x = world.item(Kind::Plugin, "x-1.jar").await;
        let newer = version(&uri, "x", "2", "x-2.jar", b"x as a mod");
        // Turned off and on with it, which leaves it a mod.
        let edits = vec![
            put(Kind::Mod, newer, Some(x.clone())),
            Edit::Off(x.clone()),
            Edit::On(x),
        ];
        let done = world.change(edits).await.unwrap();
        if on {
            assert_eq!(done.told, Told::AtNextStart);
            assert_eq!(world.contents.waiting(ID), 2);
            world.stop(ID).await;
            let applied = world.apply().await;
            assert_eq!((applied.changed, applied.left), (2, Vec::new()));
        } else {
            assert_eq!((done.told, done.left), (Told::Now, Vec::new()));
        }
        assert_eq!(world.contents.waiting(ID), 0, "on: {on}");
        assert!(!world.waits_file().with_extension("unread").exists());
        let mods = files_below(&dir.join("mods"));
        assert_eq!(names(&mods), ["x-2.jar"], "on: {on}");
        assert_eq!(mods["x-2.jar"], b"x as a mod");
        let plugins = files_below(&dir.join("plugins"));
        assert_eq!(names(&plugins), ["other.jar.disabled"], "on: {on}");
        let old = world.paths.state.join("content").join(ID).join("old");
        let kept = old.join(sha512(b"x as a plugin").hex());
        assert_eq!(fs::read(kept).unwrap(), b"x as a plugin");

        // And back.
        let told = world.contents.take_back(&world.backups, ID, done.change);
        assert_eq!(told.await.unwrap(), Told::Now, "on: {on}");
        assert!(files_below(&dir.join("mods")).is_empty(), "on: {on}");
        let plugins = files_below(&dir.join("plugins"));
        assert_eq!(plugins["x-1.jar"], b"x as a plugin", "on: {on}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_chosen_again_after_a_change_by_hand_is_done() {
    let files = cdn(&[
        ("alpha-2.jar", b"alpha two"),
        ("alpha-3.jar", b"alpha three"),
    ])
    .await;
    let uri = files.uri();
    for over in [true, false] {
        let world = World::new(&uri);
        let dir = world.add(ID);
        write(&dir, "plugins/alpha-1.jar", b"alpha one");
        world.run(ID).await;
        let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
        let newer = plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha.clone());
        world.change(vec![newer]).await.unwrap();
        // A build of the user's own, and a version is chosen once more.
        write(&dir, "plugins/alpha-1.jar", b"alpha, by hand");
        let newest = match over {
            true => plugin_over(&uri, "3", "alpha-3.jar", b"alpha three", alpha),
            false => plugin(&uri, "alpha", "3", "alpha-3.jar", b"alpha three"),
        };
        world.change(vec![newest]).await.unwrap();
        assert_eq!(world.contents.waiting(ID), 1, "over: {over}");
        world.stop(ID).await;
        let applied = world.apply().await;
        let now = files_below(&dir.join("plugins"));
        if !over {
            // Nobody chose the build of the user's own: the file that was
            // chosen first stays the one that gives way, and it is not there.
            assert_eq!(applied.changed, 0);
            assert_eq!(applied.left.len(), 1);
            assert_eq!(applied.left[0].why, Why::Changed);
            assert_eq!(names(&now), ["alpha-1.jar"]);
            assert_eq!(now["alpha-1.jar"], b"alpha, by hand");
            continue;
        }
        assert_eq!((applied.changed, applied.left), (1, Vec::new()));
        assert_eq!(names(&now), ["alpha-3.jar"]);
        let old = world.paths.state.join("content").join(ID).join("old");
        let kept = old.join(sha512(b"alpha, by hand").hex());
        assert_eq!(fs::read(kept).unwrap(), b"alpha, by hand");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_file_for_one_that_waits_to_go_and_was_changed_by_hand_takes_its_place() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/pack.jar", b"old");
    world.run(ID).await;
    let pack = world.item(Kind::Plugin, "pack.jar").await;
    world.change(vec![Edit::Out(pack)]).await.unwrap();
    write(&dir, "plugins/pack.jar", b"by hand");
    // With the bytes of before the change by hand. It names nothing to take
    // the place of, so the file by hand was chosen by nobody.
    let put = own_file(&world, "pack.jar", b"old");
    let refused = world.change(vec![put]).await;
    assert!(matches!(refused, Err(Error::Changed { .. })), "{refused:?}");
    assert_eq!(world.contents.waiting(ID), 1);
    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.left.len()), (0, 1));
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["pack.jar"]);
    assert_eq!(now["pack.jar"], b"by hand");
    assert!(world.bin().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn taking_back_that_something_was_turned_off_keeps_the_update_that_waits() {
    let files = cdn(&[("x-1.jar", b"x one"), ("x-2.jar", b"x two")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    let first = plugin(&uri, "x", "1", "x-1.jar", b"x one");
    world.change(vec![first]).await.unwrap();
    let x = world.item(Kind::Plugin, "x-1.jar").await;
    let off = world.change(vec![Edit::Off(x)]).await.unwrap();
    world.run(ID).await;
    let x = world.item(Kind::Plugin, "x-1.jar.disabled").await;
    let newer = put(
        Kind::Plugin,
        version(&uri, "x", "2", "x-2.jar", b"x two"),
        Some(x),
    );
    world.change(vec![newer]).await.unwrap();

    let told = world.contents.take_back(&world.backups, ID, off.change);
    assert_eq!(told.await.unwrap(), Told::AtNextStart);
    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!(applied.left, Vec::new());
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["x-2.jar"]);
    assert_eq!(now["x-2.jar"], b"x two");
}

/// An exchange of contents that was left open keeps the server off. Once
/// what waited is given up, a start still takes it back.
#[test]
fn a_start_takes_back_an_exchange_that_was_left_open_where_nothing_waits() {
    let runtime = Runtime::new().unwrap();
    let files = runtime.block_on(cdn(&[
        ("alpha-2.jar", b"alpha two"),
        ("beta.jar", b"beta"),
        ("new.jar", b"new"),
    ]));
    let cdn = files.uri();
    let root = tempfile::tempdir().unwrap();
    let plugins = {
        let world = World::open(root.path(), &cdn);
        let dir = world.add(ID);
        for (file, bytes) in before_the_change() {
            write(&dir, &format!("plugins/{file}"), &bytes);
        }
        dir.join("plugins")
    };
    // In the middle of the moves.
    let ended = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--ignored"])
        .env(WHERE, root.path())
        .env(CDN, &cdn)
        .env(WHEN, "Moved 2")
        .output()
        .unwrap();
    assert_eq!(ended.status.code(), Some(ENDED as i32), "{ended:?}");

    let world = World::open(root.path(), NOWHERE);
    assert!(world.backups.restore_unfinished(ID));
    // What waited is gone, and nothing says what was begun.
    fs::remove_file(world.waits_file()).unwrap();
    let applied = runtime.block_on(world.contents.apply(&world.backups, ID));
    assert_eq!(applied.unwrap(), Applied::default());
    assert!(!world.backups.restore_unfinished(ID));
    assert_eq!(files_below(&plugins), before_the_change());
    assert!(!plugins.with_file_name(".mcsm-restore").exists());
    assert!(world.bin().is_empty());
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

/// Copies the one server with all of it, and gives the id and folder of the
/// copy.
async fn copy_of(world: &World) -> (String, PathBuf) {
    let ended = copy_job(world).await;
    assert!(matches!(ended.state, JobState::Done), "{:?}", ended.state);
    let copy = ended.server_id.unwrap();
    world.servers.lock().unwrap().push(world.dir(&copy));
    let dir = world
        .ctx
        .store
        .with_server(&copy, |server| Ok(server.dir.clone()));
    (copy, dir.unwrap())
}

/// Copies the one server with all of it, and gives the job as it ended.
async fn copy_job(world: &World) -> JobView {
    let request = CopyRequest {
        from: ID.to_string(),
        name: "the copy".to_string(),
        pick: CopyPick::default(),
        eula_accepted: true,
        parent_dir: None,
    };
    let job = world
        .ctx
        .jobs
        .start_copy(world.ctx.clone(), world.backups.clone(), request);
    let mut jobs = world.ctx.jobs.watch();
    let of = |jobs: &[JobView]| jobs.iter().find(|one| one.id == job).cloned().unwrap();
    let over = jobs.wait_for(|jobs| !matches!(of(jobs).state, JobState::Active));
    let ended = tokio::time::timeout(PATIENCE, over).await.unwrap().unwrap();
    of(&ended)
}

#[tokio::test(flavor = "multi_thread")]
async fn only_what_the_app_put_there_expires() {
    let files = cdn(&[("alpha-2.jar", b"alpha two")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    world.add("b");
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let newer = plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha);
    world.change(vec![newer]).await.unwrap();
    let content = world.paths.state.join("content");
    let old = content.join(ID).join("old");
    let cache = world.paths.cache.join("content");
    let kept = old.join(sha512(b"alpha one").hex());
    let fetched = cache.join(sha512(b"alpha two").hex());
    assert!(kept.exists() && fetched.exists());

    // Files of the user's, which nobody put there for the app.
    let own = "own-6f1c1d2e-0b7a-4c55-9d43-2f1f0e9a7b11";
    let theirs = [
        old.join("notes.txt"),
        old.join("abc123"),
        // In the cache that is a name of the app's; where files are kept
        // only one that is being written is.
        old.join(own),
        cache.join("readme.txt"),
        cache.join("own-notes.txt"),
    ];
    // And what the app itself leaves there.
    let ours = [
        kept,
        fetched,
        cache.join(own),
        cache.join(format!("{own}.part")),
        old.join(format!("{own}.part")),
    ];
    // A folder of the user's where the kept files of a server are looked for.
    let elsewhere = world.root.join("elsewhere");
    let linked = [
        elsewhere.join("letter.txt"),
        elsewhere.join(sha512(b"something").hex()),
    ];
    fs::create_dir_all(&elsewhere).unwrap();
    fs::create_dir_all(content.join("b")).unwrap();
    for file in theirs.iter().chain(&ours).chain(&linked) {
        if !file.exists() {
            fs::write(file, b"something").unwrap();
        }
        age(file, 31);
    }
    junction(&content.join("b").join("old"), &elsewhere);

    world.contents.expire();
    for file in theirs.iter().chain(&linked) {
        assert!(file.exists(), "{file:?}");
    }
    for file in &ours {
        assert!(!file.exists(), "{file:?}");
    }
    // Nor is anything written through it.
    fs::remove_dir(content.join("b").join("old")).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_changed_while_others_are_fetched_is_left_alone() {
    let files = cdn(&[("alpha-2.jar", b"alpha two")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    write(&dir, "plugins/beta.jar", b"beta");
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let beta = world.item(Kind::Plugin, "beta.jar").await;
    let edits = vec![
        plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha),
        Edit::Out(beta),
    ];
    // While it is fetched, in Explorer: builds of the user's own.
    let plugins = dir.join("plugins");
    let by_hand = Arc::new(move |_, _| {
        fs::write(plugins.join("alpha-1.jar"), b"my own alpha").unwrap();
        fs::write(plugins.join("beta.jar"), b"my own beta").unwrap();
    });
    let cancel = CancellationToken::new();
    let done = world
        .contents
        .change(&world.backups, ID, edits, by_hand, cancel)
        .await
        .unwrap();
    assert_eq!(done.told, Told::Now);
    let mut left: Vec<&str> = done.left.iter().map(|left| &*left.title).collect();
    left.sort_unstable();
    assert_eq!(left, ["The alpha", "beta.jar"]);
    assert!(done.left.iter().all(|left| left.why == Why::Changed));
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha-1.jar", "beta.jar"]);
    assert_eq!(now["alpha-1.jar"], b"my own alpha");
    assert_eq!(now["beta.jar"], b"my own beta");
    assert!(world.bin().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_file_comes_where_one_that_waited_to_go_is_gone_already() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/pack.jar", b"old");
    world.run(ID).await;
    let pack = world.item(Kind::Plugin, "pack.jar").await;
    world.change(vec![Edit::Out(pack)]).await.unwrap();
    fs::remove_file(dir.join("plugins/pack.jar")).unwrap();
    let put = own_file(&world, "pack.jar", b"new");
    world.change(vec![put]).await.unwrap();
    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.left), (1, Vec::new()));
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["pack.jar"]);
    assert_eq!(now["pack.jar"], b"new");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_file_that_was_chosen_goes_to_the_recycle_bin() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/a.jar", b"a");
    write(&dir, "plugins/b.jar", b"b");
    let a = world.item(Kind::Plugin, "a.jar").await;
    let b = world.item(Kind::Plugin, "b.jar").await;
    // While the first goes, the second is written anew in Explorer.
    let bin = world.root.join("bin");
    world.contents.trash_with(Arc::new(move |server, at| {
        let name = at.rsplit('/').next().unwrap().to_string();
        fs::write(server.dir.join("plugins/b.jar"), b"my own b").unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::rename(server.dir.join(at), bin.join(name)).unwrap();
        Ok(())
    }));
    let done = world.change(vec![Edit::Out(a), Edit::Out(b)]).await;
    let left = vec![Left {
        title: "b.jar".to_string(),
        why: Why::Changed,
    }];
    assert_eq!(done.unwrap().left, left);
    assert_eq!(names(&world.bin()), ["a.jar"]);
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["b.jar"]);
    assert_eq!(now["b.jar"], b"my own b");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_user_did_themselves_is_not_the_doing_of_the_app() {
    let files = cdn(&[("new.jar", b"new")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "plugins/gone.jar", b"gone");
    world.run(ID).await;
    let gone = world.item(Kind::Plugin, "gone.jar").await;
    let edits = vec![plugin(&uri, "new", "1", "new.jar", b"new"), Edit::Out(gone)];
    let done = world.change(edits).await.unwrap();
    // The user does both by hand before the server is started again.
    write(&dir, "plugins/new.jar", b"new");
    fs::remove_file(dir.join("plugins/gone.jar")).unwrap();
    world.stop(ID).await;
    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.left), (0, Vec::new()));
    assert_eq!(world.contents.waiting(ID), 0);

    // So nothing of it is taken back.
    assert_eq!(world.contents.failed_after(ID), None);
    let back = world.contents.take_back(&world.backups, ID, done.change);
    assert!(matches!(back.await, Err(Error::NoSuchChange)));
    assert_eq!(names(&files_below(&dir.join("plugins"))), ["new.jar"]);
    assert!(world.bin().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_is_another_one_by_now_is_left_alone() {
    for out in [false, true] {
        let world = World::new(NOWHERE);
        let dir = world.add(ID);
        write(&dir, "world/level.dat", b"level");
        write(&dir, "world/datapacks/pack/pack.mcmeta", b"{}");
        world.run(ID).await;
        let pack = world.item(Kind::DataPack, "pack").await;
        let edit = if out {
            Edit::Out(pack)
        } else {
            Edit::Off(pack)
        };
        world.change(vec![edit]).await.unwrap();
        // Another folder of that name.
        fs::remove_dir_all(dir.join("world/datapacks/pack")).unwrap();
        write(&dir, "world/datapacks/pack/pack.mcmeta", b"{ \"mine\": 1 }");
        world.stop(ID).await;
        let applied = world.apply().await;
        let left = vec![Left {
            title: "pack".to_string(),
            why: Why::Changed,
        }];
        assert_eq!((applied.changed, applied.left), (0, left), "out: {out}");
        assert!(dir.join("world/datapacks/pack/pack.mcmeta").exists());
        assert!(!dir.join("world/datapacks-disabled").exists());
        assert!(world.bin().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_place_that_the_server_has_no_more_is_left() {
    // The world is another by the time of the start.
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    write(&dir, "other/level.dat", b"level");
    world.run(ID).await;
    write(&world.root, "from/pack.zip", b"a pack");
    let pack = Edit::PutFile {
        from: world.root.join("from/pack.zip"),
        name: "pack.zip".to_string(),
        kind: Kind::DataPack,
        page: None,
        curseforge: false,
        over: None,
        seen: None,
    };
    let done = world.change(vec![pack]).await.unwrap();
    world.stop(ID).await;
    let settings = fs::read_to_string(dir.join("server.properties")).unwrap();
    let settings = format!("{settings}level-name=other\n");
    fs::write(dir.join("server.properties"), settings).unwrap();
    let applied = world.apply().await;
    let left = |title: &str| {
        vec![Left {
            title: title.to_string(),
            why: Why::Elsewhere,
        }]
    };
    assert_eq!((applied.changed, applied.left), (0, left("pack.zip")));
    assert!(!dir.join("world/datapacks").exists());
    assert_eq!(world.contents.waiting(ID), 0);
    assert_eq!(world.contents.failed_after(ID), None);
    let back = world.contents.take_back(&world.backups, ID, done.change);
    assert!(matches!(back.await, Err(Error::NoSuchChange)));

    // The server has no mods any more, after another core.
    let files = cdn(&[("x.jar", b"x")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add_as(ID, ServerKind::Arclight);
    world.run(ID).await;
    let x = put(Kind::Mod, version(&uri, "x", "1", "x.jar", b"x"), None);
    world.change(vec![x]).await.unwrap();
    world.stop(ID).await;
    let paper = ServerConfig {
        kind: ServerKind::Paper,
        ..config(ID, "")
    };
    world.ctx.store.update(&paper).unwrap();
    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.left), (0, left("The x")));
    assert!(!dir.join("mods").exists());
    assert_eq!(world.contents.waiting(ID), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_that_cannot_be_written_does_not_lose_the_change() {
    let files = cdn(&[("alpha-2.jar", b"alpha two"), ("first.jar", b"first")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    // So that there is a record.
    let first = plugin(&uri, "first", "1", "first.jar", b"first");
    world.change(vec![first]).await.unwrap();
    let record = world.paths.state.join("content").join(format!("{ID}.json"));
    let reading = held(&record);

    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let newer = plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha);
    let done = world.change(vec![newer]).await.unwrap();
    // It is done, and told so.
    assert_eq!((done.told, &done.left), (Told::Now, &Vec::new()));
    assert!(dir.join("plugins/alpha-2.jar").exists());
    // And a start goes on.
    assert_eq!(world.apply().await.left, Vec::new());

    // The app is started again: the change is known still.
    let world = world.again();
    assert_eq!(world.contents.failed_after(ID), Some(done.change.clone()));
    drop(reading);
    let told = world.contents.take_back(&world.backups, ID, done.change);
    assert_eq!(told.await.unwrap(), Told::Now);
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha-1.jar", "first.jar"]);
    assert_eq!(now["alpha-1.jar"], b"alpha one");
    assert_eq!(world.contents.waiting(ID), 0);
    assert!(!world.waits_file().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_that_cannot_be_read_at_a_start_does_not_lose_the_way_back() {
    use std::os::windows::fs::OpenOptionsExt;
    let files = cdn(&[("alpha-2.jar", b"alpha two"), ("first.jar", b"first")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    // So that there is a record.
    let first = plugin(&uri, "first", "1", "first.jar", b"first");
    world.change(vec![first]).await.unwrap();
    let record = world.paths.state.join("content").join(format!("{ID}.json"));
    // The replacement is done, and waits to be noted.
    let reading = held(&record);
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    let newer = plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha);
    let done = world.change(vec![newer]).await.unwrap();
    assert_eq!(done.told, Told::Now);
    drop(reading);

    // The app is started again while another program has the record to
    // itself: nothing is noted, and what waits to be stays.
    let alone = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&record);
    let alone = alone.unwrap();
    let world = world.again();
    world.contents.failed_after(ID);
    let _ = world.apply().await;
    assert!(world.waits_file().exists());
    drop(alone);

    // Once it can be read it is noted, and the change is taken back.
    assert_eq!(world.contents.failed_after(ID), Some(done.change.clone()));
    let told = world.contents.take_back(&world.backups, ID, done.change);
    assert_eq!(told.await.unwrap(), Told::Now);
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["alpha-1.jar", "first.jar"]);
    assert_eq!(now["alpha-1.jar"], b"alpha one");
    assert!(!world.waits_file().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_that_cannot_be_read_is_no_plan_without_backups() {
    let files = cdn(&[("one.jar", b"one"), ("two.jar", b"two")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    let causes = async |world: &World| {
        let listed = world.backups.overview(ID).await.unwrap().auto.backups;
        listed.into_iter().map(|one| one.cause).collect::<Vec<_>>()
    };
    let every = |plans: &mut mcsm_core::plans::Plans| {
        plans.set_auto_backup(Some(When::Every { minutes: 180 }));
        Ok(())
    };
    world.ctx.plans.change(ID, every).unwrap();
    world.run(ID).await;
    let one = plugin(&uri, "one", "1", "one.jar", b"one");
    world.change(vec![one]).await.unwrap();

    // A server that is on is not backed up for what cannot be done.
    let refused = world.contents.apply(&world.backups, ID).await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(causes(&world).await, []);
    world.stop(ID).await;

    // Whether it makes backups cannot be read: it is not changed without.
    let plan = world.paths.state.join("plans").join(format!("{ID}.json"));
    let whole = fs::read(&plan).unwrap();
    fs::write(&plan, "{ half of it").unwrap();
    let refused = world.contents.apply(&world.backups, ID).await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(world.contents.waiting(ID), 1);
    assert!(!dir.join("plugins/one.jar").exists());
    fs::write(&plan, whole).unwrap();
    assert_eq!(world.apply().await.changed, 1);
    assert_eq!(causes(&world).await, [Cause::BeforeContent]);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_needs_another_goes_by_the_one_that_waits_of_it_now() {
    let files = cdn(&[
        ("lib-1.jar", b"lib one"),
        ("lib-2.jar", b"lib two"),
        ("needy.jar", b"needy"),
    ])
    .await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    world.run(ID).await;
    let mut needing = version(&uri, "needy", "1", "needy.jar", b"needy");
    needing.needs = vec![Need {
        project: Some("lib".to_string()),
        version: None,
        how: How::Required,
    }];
    let edits = vec![
        plugin(&uri, "lib", "1", "lib-1.jar", b"lib one"),
        put(Kind::Plugin, needing, None),
    ];
    world.change(edits).await.unwrap();
    // Another version of what it needs, under another name.
    let newer = plugin(&uri, "lib", "2", "lib-2.jar", b"lib two");
    world.change(vec![newer]).await.unwrap();
    assert_eq!(world.contents.waiting(ID), 2);
    // Which cannot come: something of the user's has its place.
    write(&dir, "plugins/lib-2.jar", b"my own");
    world.stop(ID).await;
    let applied = world.apply().await;
    let mut left: Vec<(&str, Why)> = applied
        .left
        .iter()
        .map(|left| (&*left.title, left.why))
        .collect();
    left.sort_by_key(|(title, _)| *title);
    assert_eq!(
        (applied.changed, left),
        (
            0,
            vec![("The lib", Why::Changed), ("The needy", Why::Needs)]
        )
    );
    assert_eq!(names(&files_below(&dir.join("plugins"))), ["lib-2.jar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_takes_along_the_kept_files_that_wait_to_come_back() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    write(&dir, "plugins/own.jar", b"one");
    let own = world.item(Kind::Plugin, "own.jar").await;
    write(&world.root, "from/own.jar", b"two");
    let newer = Edit::PutFile {
        from: world.root.join("from/own.jar"),
        name: "own.jar".to_string(),
        kind: Kind::Plugin,
        page: None,
        curseforge: false,
        over: Some(own),
        seen: None,
    };
    world.change(vec![newer]).await.unwrap();
    world.run(ID).await;
    let own = world.item(Kind::Plugin, "own.jar").await;
    let back = world.change(vec![Edit::Back(own)]).await.unwrap();
    assert_eq!(back.told, Told::AtNextStart);

    let (copy, copied) = copy_of(&world).await;
    world.stop(ID).await;
    assert_eq!(world.contents.waiting(&copy), 1);
    let applied = world.contents.apply(&world.backups, &copy).await.unwrap();
    assert_eq!((applied.changed, applied.left), (1, Vec::new()));
    assert_eq!(fs::read(copied.join("plugins/own.jar")).unwrap(), b"one");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_is_never_written_larger_than_it_is_read() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/a.jar", b"a");
    world.run(ID).await;
    let a = world.item(Kind::Plugin, "a.jar").await;
    world.change(vec![Edit::Off(a)]).await.unwrap();
    let waited = fs::read(world.waits_file()).unwrap();

    write(&world.root, "from/big.jar", b"big");
    let big = Edit::PutFile {
        from: world.root.join("from/big.jar"),
        name: "big.jar".to_string(),
        kind: Kind::Plugin,
        // More than half of what the app reads of what waits: the forms
        // it takes later, while it is done, have to fit as well.
        page: Some("p".repeat(9 * 1024 * 1024)),
        curseforge: false,
        over: None,
        seen: None,
    };
    let refused = world.change(vec![big]).await;
    assert!(refused.is_err(), "{:?}", refused.map(|done| done.told));
    assert_eq!(fs::read(world.waits_file()).unwrap(), waited);
    assert!(!world.waits_file().with_extension("unread").exists());
    world.stop(ID).await;
    let world = world.again();
    assert_eq!(world.contents.waiting(ID), 1);
    assert_eq!(world.apply().await.changed, 1);
}

/// The app ends after the exchange, with one file still to go to the
/// Recycle Bin. Giving up what waits then gives up that, and notes the rest.
#[test]
fn giving_up_what_waits_notes_what_was_done_of_it_already() {
    let runtime = Runtime::new().unwrap();
    let files = runtime.block_on(cdn(&[
        ("alpha-2.jar", b"alpha two"),
        ("beta.jar", b"beta"),
        ("new.jar", b"new"),
    ]));
    let cdn = files.uri();
    let root = tempfile::tempdir().unwrap();
    let plugins = {
        let world = World::open(root.path(), &cdn);
        let dir = world.add(ID);
        for (file, bytes) in before_the_change() {
            write(&dir, &format!("plugins/{file}"), &bytes);
        }
        dir.join("plugins")
    };
    let ended = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--ignored"])
        .env(WHERE, root.path())
        .env(CDN, &cdn)
        .env(WHEN, "ContentSwapped 1")
        .output()
        .unwrap();
    assert_eq!(ended.status.code(), Some(ENDED as i32), "{ended:?}");

    let world = World::open(root.path(), NOWHERE);
    for (id, taken_back) in world.backups.recover() {
        taken_back.unwrap_or_else(|error| panic!("{id}: {error:?}"));
    }
    let dropped = world.contents.drop_waiting(&world.backups, ID);
    runtime.block_on(dropped).unwrap();
    assert_eq!(world.contents.waiting(ID), 0);
    assert!(!world.waits_file().exists());
    // What was not done is given up.
    let mut now = after_the_change();
    now.insert("gamma.jar".to_string(), b"gamma".to_vec());
    assert_eq!(files_below(&plugins), now);
    assert!(world.bin().is_empty());
    // What was done is known, and can be taken back.
    let change = world.contents.failed_after(ID).expect("it is noted");
    let told = world.contents.take_back(&world.backups, ID, change);
    assert_eq!(runtime.block_on(told).unwrap(), Told::Now);
    assert_eq!(files_below(&plugins), before_the_change());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_put_in_for_one_taken_out_with_it_goes_by_the_file_that_was_chosen() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/beta.jar", b"beta");
    let beta = world.item(Kind::Plugin, "beta.jar").await;
    // Both in one request.
    let edits = vec![Edit::Out(beta), own_file(&world, "beta.jar", b"another")];
    // While it is fetched, in Explorer: a build of the user's own.
    let plugins = dir.join("plugins");
    let by_hand = Arc::new(move |_, _| {
        fs::write(plugins.join("beta.jar"), b"my own beta").unwrap();
    });
    let cancel = CancellationToken::new();
    let done = world
        .contents
        .change(&world.backups, ID, edits, by_hand, cancel)
        .await
        .unwrap();
    let left = vec![Left {
        title: "beta.jar".to_string(),
        why: Why::Changed,
    }];
    assert_eq!((done.told, done.left), (Told::Now, left));
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["beta.jar"]);
    assert_eq!(now["beta.jar"], b"my own beta");
    let old = world.paths.state.join("content").join(ID).join("old");
    assert!(!old.join(sha512(b"my own beta").hex()).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_that_cannot_take_a_kept_file_along_is_none() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    write(&dir, "plugins/own.jar", b"one");
    let own = world.item(Kind::Plugin, "own.jar").await;
    write(&world.root, "from/own.jar", b"two");
    let newer = Edit::PutFile {
        from: world.root.join("from/own.jar"),
        name: "own.jar".to_string(),
        kind: Kind::Plugin,
        page: None,
        curseforge: false,
        over: Some(own),
        seen: None,
    };
    world.change(vec![newer]).await.unwrap();
    world.run(ID).await;
    let own = world.item(Kind::Plugin, "own.jar").await;
    world.change(vec![Edit::Back(own)]).await.unwrap();

    // Where the kept files are cannot be looked into as the app's own.
    let old = world.paths.state.join("content").join(ID).join("old");
    let elsewhere = world.root.join("elsewhere");
    fs::rename(&old, &elsewhere).unwrap();
    junction(&old, &elsewhere);
    let before = world.ctx.store.ids().len();
    let ended = copy_job(&world).await;
    assert!(
        matches!(ended.state, JobState::Failed(_)),
        "{:?}",
        ended.state
    );
    assert_eq!(world.ctx.store.ids().len(), before);
    world.stop(ID).await;
    fs::remove_dir(&old).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_takes_what_waits_for_a_folder_as_of_its_own_folder() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world/datapacks/pack/pack.mcmeta", b"{}");
    write(&dir, "world/datapacks/other/pack.mcmeta", b"{}");
    world.run(ID).await;
    let pack = world.item(Kind::DataPack, "pack").await;
    world.change(vec![Edit::Off(pack)]).await.unwrap();
    // One more, and the folder of the first is another by the time of the
    // copy: that one is not taken along.
    let other = world.item(Kind::DataPack, "other").await;
    world.change(vec![Edit::Off(other)]).await.unwrap();
    fs::remove_dir_all(dir.join("world/datapacks/other")).unwrap();
    write(
        &dir,
        "world/datapacks/other/pack.mcmeta",
        b"{ \"mine\": 1 }",
    );

    let (copy, copied) = copy_of(&world).await;
    world.stop(ID).await;
    assert_eq!(world.contents.waiting(&copy), 1);
    // Both are started: it is off in both, each by its own folder.
    let applied = world.contents.apply(&world.backups, &copy).await.unwrap();
    assert_eq!((applied.changed, applied.left), (1, Vec::new()));
    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.left.len()), (1, 1));
    for dir in [&dir, &copied] {
        assert!(
            dir.join("world/datapacks-disabled/pack/pack.mcmeta")
                .exists()
        );
        assert!(!dir.join("world/datapacks/pack").exists());
        assert!(dir.join("world/datapacks/other/pack.mcmeta").exists());
    }
}

/// The app ends when a change is begun and nothing is moved yet. Taking that
/// change back does nothing of it first.
#[test]
fn taking_back_a_change_that_was_begun_does_not_do_the_rest_of_it() {
    let runtime = Runtime::new().unwrap();
    let root = tempfile::tempdir().unwrap();
    let dir = {
        let world = World::open(root.path(), NOWHERE);
        let dir = world.add(ID);
        write(&dir, "world/level.dat", b"level");
        write(&dir, "world/datapacks/pack/pack.mcmeta", b"{}");
        dir
    };
    let ended = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--ignored"])
        .env(WHERE, root.path())
        .env(CDN, NOWHERE)
        .env(WHEN, "ContentBegun 1")
        .env(PACK, "1")
        .output()
        .unwrap();
    assert_eq!(ended.status.code(), Some(ENDED as i32), "{ended:?}");

    let world = World::open(root.path(), NOWHERE);
    for (id, taken_back) in world.backups.recover() {
        taken_back.unwrap_or_else(|error| panic!("{id}: {error:?}"));
    }
    let waits: serde_json::Value =
        serde_json::from_slice(&fs::read(world.waits_file()).unwrap()).unwrap();
    let change: ChangeId = serde_json::from_value(waits["change"].clone()).unwrap();
    let told = world.contents.take_back(&world.backups, ID, change);
    assert_eq!(runtime.block_on(told).unwrap(), Told::Now);
    // Nothing went to the Recycle Bin that was not there before.
    assert!(dir.join("world/datapacks/pack/pack.mcmeta").exists());
    assert!(world.bin().is_empty());
    assert_eq!(world.contents.waiting(ID), 0);
    assert!(!world.waits_file().exists());
}

/// A server whose plugins a child is about to change, with a record of its
/// contents already: one of them was put in before.
fn before_a_child(runtime: &Runtime, root: &Path, cdn: &str) -> PathBuf {
    let world = World::open(root, cdn);
    let dir = world.add(ID);
    for (file, bytes) in before_the_change() {
        write(&dir, &format!("plugins/{file}"), &bytes);
    }
    fs::remove_file(dir.join("plugins/beta.jar")).unwrap();
    let beta = plugin(cdn, "beta", "1", "beta.jar", b"beta");
    runtime.block_on(world.change(vec![beta])).unwrap();
    dir.join("plugins")
}

/// Has a child change the plugins and end at `when`.
fn child_ends_at(root: &Path, cdn: &str, when: &str) {
    let ended = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--ignored"])
        .env(WHERE, root)
        .env(CDN, cdn)
        .env(WHEN, when)
        .output()
        .unwrap();
    assert_eq!(ended.status.code(), Some(ENDED as i32), "{ended:?}");
}

/// The change that is written down as waiting.
fn waiting_change(world: &World) -> (ChangeId, serde_json::Value) {
    let waits: serde_json::Value =
        serde_json::from_slice(&fs::read(world.waits_file()).unwrap()).unwrap();
    let change = serde_json::from_value(waits["change"].clone()).unwrap();
    (change, waits)
}

/// The app ends after the exchange of a change and before that is noted.
/// While the record cannot be written, taking the change back is refused:
/// nobody is told that it is taken back with nothing turned back.
#[test]
fn taking_back_what_was_begun_waits_for_a_record_that_can_be_written() {
    let runtime = Runtime::new().unwrap();
    let files = runtime.block_on(cdn(&[
        ("alpha-2.jar", b"alpha two"),
        ("beta.jar", b"beta"),
        ("new.jar", b"new"),
    ]));
    let cdn = files.uri();
    let root = tempfile::tempdir().unwrap();
    let plugins = before_a_child(&runtime, root.path(), &cdn);
    child_ends_at(root.path(), &cdn, "ContentSwapped 1");

    let world = World::open(root.path(), NOWHERE);
    for (id, taken_back) in world.backups.recover() {
        taken_back.unwrap_or_else(|error| panic!("{id}: {error:?}"));
    }
    let (change, _) = waiting_change(&world);
    let record = world.paths.state.join("content").join(format!("{ID}.json"));
    let reading = held(&record);
    let refused = world.contents.take_back(&world.backups, ID, change.clone());
    let refused = runtime.block_on(refused);
    assert!(refused.is_err(), "{refused:?}");
    // What came is in, and what was not done yet is not done.
    let mut exchanged = after_the_change();
    exchanged.insert("gamma.jar".to_string(), b"gamma".to_vec());
    assert_eq!(files_below(&plugins), exchanged);
    assert!(world.bin().is_empty());

    drop(reading);
    let told = world.contents.take_back(&world.backups, ID, change);
    assert_eq!(runtime.block_on(told).unwrap(), Told::Now);
    assert_eq!(files_below(&plugins), before_the_change());
    assert!(!world.waits_file().exists());
}

/// The app ends when a change is begun and nothing is moved. At the next
/// start the exchange fails with the folder as it was: nothing of the change
/// is begun then, so what the user does by hand is not the doing of the app.
#[test]
fn what_was_begun_before_a_break_is_not_begun_after_an_exchange_that_fails() {
    let runtime = Runtime::new().unwrap();
    let files = runtime.block_on(cdn(&[
        ("alpha-2.jar", b"alpha two"),
        ("beta.jar", b"beta"),
        ("new.jar", b"new"),
    ]));
    let cdn = files.uri();
    let root = tempfile::tempdir().unwrap();
    let plugins = before_a_child(&runtime, root.path(), &cdn);
    child_ends_at(root.path(), &cdn, "ContentBegun 1");

    let world = World::open(root.path(), NOWHERE);
    for (id, taken_back) in world.backups.recover() {
        taken_back.unwrap_or_else(|error| panic!("{id}: {error:?}"));
    }
    let reading = held(&plugins.join("alpha-1.jar"));
    let refused = runtime.block_on(world.contents.apply(&world.backups, ID));
    assert!(matches!(refused, Err(Error::InUse { .. })), "{refused:?}");
    drop(reading);
    assert_eq!(files_below(&plugins), before_the_change());
    let (_, waits) = waiting_change(&world);
    let steps = waits["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 4);
    assert!(
        steps.iter().all(|step| step.get("begun").is_none()),
        "{steps:?}"
    );

    fs::remove_file(plugins.join("gamma.jar")).unwrap();
    let applied = runtime.block_on(world.apply());
    assert_eq!((applied.changed, applied.left), (3, Vec::new()));
    assert_eq!(files_below(&plugins), after_the_change());
    assert!(world.bin().is_empty());
}

/// Where the mark of an exchange is changed, for the test below.
static OTHER_MARK: Mutex<Option<PathBuf>> = Mutex::new(None);

#[tokio::test(flavor = "multi_thread")]
async fn an_exchange_that_ends_before_its_first_move_leaves_nothing_begun() {
    let files = cdn(&[("alpha-2.jar", b"alpha two")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    write(&dir, "plugins/alpha-1.jar", b"alpha one");
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    // The folder that was made for the exchange is another's by the time
    // anything would be moved. Of other folders this changes nothing.
    moment::watch(|reached| {
        let mark = OTHER_MARK.lock().unwrap().clone();
        if let (Moment::Owned, Some(mark)) = (reached, mark)
            && mark.exists()
        {
            fs::write(mark, "00000000-0000-4000-8000-000000000000").unwrap();
        }
    });
    *OTHER_MARK.lock().unwrap() = Some(dir.join(".mcsm-restore/id"));
    let newer = plugin_over(&uri, "2", "alpha-2.jar", b"alpha two", alpha);
    let refused = world.change(vec![newer]).await;
    *OTHER_MARK.lock().unwrap() = None;
    assert!(matches!(refused, Err(Error::Changed { .. })), "{refused:?}");
    // Nothing of it stays, begun or waiting.
    assert_eq!(world.contents.waiting(ID), 0);
    assert!(!world.waits_file().exists());
    assert_eq!(names(&files_below(&dir.join("plugins"))), ["alpha-1.jar"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_data_pack_is_left_where_nobody_can_tell_the_world_of_the_server() {
    use std::os::windows::fs::OpenOptionsExt;
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    write(&dir, "world/datapacks/pack.zip", b"a pack");
    world.run(ID).await;
    let pack = world.item(Kind::DataPack, "pack.zip").await;
    world.change(vec![Edit::Off(pack)]).await.unwrap();
    world.stop(ID).await;
    // Another program has the settings to itself.
    let mut options = fs::OpenOptions::new();
    let alone = options.read(true).share_mode(0);
    let reading = alone.open(dir.join("server.properties")).unwrap();
    let applied = world.apply().await;
    drop(reading);
    let left = vec![Left {
        title: "pack.zip".to_string(),
        why: Why::Elsewhere,
    }];
    assert_eq!((applied.changed, applied.left), (0, left));
    assert!(dir.join("world/datapacks/pack.zip").exists());

    // Settings that are not there mean the world that the game takes.
    world.run(ID).await;
    let pack = world.item(Kind::DataPack, "pack.zip").await;
    world.change(vec![Edit::Off(pack)]).await.unwrap();
    world.stop(ID).await;
    fs::remove_file(dir.join("server.properties")).unwrap();
    assert_eq!(world.apply().await.changed, 1);
    assert!(dir.join("world/datapacks/pack.zip.disabled").exists());
}

/// Ends this process where it stands. Unlike `abort` it leaves no report of a
/// crash with Windows, which would be in the profile of whoever runs the tests.
fn end() -> ! {
    // SAFETY: the handle is that of this process and needs no closing.
    unsafe { TerminateProcess(GetCurrentProcess(), ENDED) };
    unreachable!("the process has ended")
}

/// What the plugins of the server that a child changes are before, and after.
fn before_the_change() -> BTreeMap<String, Vec<u8>> {
    [
        ("alpha-1.jar", &b"alpha one"[..]),
        ("beta.jar", b"beta"),
        ("gamma.jar", b"gamma"),
    ]
    .into_iter()
    .map(|(name, bytes)| (name.to_string(), bytes.to_vec()))
    .collect()
}

fn after_the_change() -> BTreeMap<String, Vec<u8>> {
    [
        ("alpha-2.jar", &b"alpha two"[..]),
        ("beta.jar.disabled", b"beta"),
        ("new.jar", b"new"),
    ]
    .into_iter()
    .map(|(name, bytes)| (name.to_string(), bytes.to_vec()))
    .collect()
}

#[test]
#[ignore = "is started by the other test, to be ended"]
fn child() {
    let Some(root) = std::env::var_os(WHERE) else {
        return;
    };
    let cdn = std::env::var(CDN).unwrap();
    let when = std::env::var(WHEN).unwrap();
    let (awaited, count) = when.split_once(' ').unwrap();
    static AWAITED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    static LEFT: AtomicU32 = AtomicU32::new(0);
    LEFT.store(count.parse().unwrap(), Ordering::SeqCst);
    AWAITED.set(awaited.to_string()).unwrap();
    moment::watch(|reached| {
        let is_awaited = AWAITED.get() == Some(&format!("{reached:?}"));
        if is_awaited && LEFT.fetch_sub(1, Ordering::SeqCst) == 1 {
            end();
        }
    });
    let world = World::open(Path::new(&root), &cdn);
    let runtime = Runtime::new().unwrap();
    runtime.block_on(async {
        // Or only a data pack that is a folder is taken out.
        if std::env::var_os(PACK).is_some() {
            let pack = world.item(Kind::DataPack, "pack").await;
            world.change(vec![Edit::Out(pack)]).await.unwrap();
            return;
        }
        let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
        let beta = world.item(Kind::Plugin, "beta.jar").await;
        let gamma = world.item(Kind::Plugin, "gamma.jar").await;
        let edits = vec![
            plugin_over(&cdn, "2", "alpha-2.jar", b"alpha two", alpha),
            Edit::Off(beta),
            Edit::Out(gamma),
            plugin(&cdn, "new", "1", "new.jar", b"new"),
        ];
        world.change(edits).await.unwrap();
    });
    panic!("the moment never came");
}

#[test]
fn whenever_the_app_ends_all_is_changed_or_nothing() {
    let mut ends = vec![
        (Moment::ContentWaits, 1),
        (Moment::Begun, 1),
        // Its mark is made and empty, and so is later the file that settles.
        (Moment::Noting, 1),
        (Moment::Noting, 2),
        (Moment::Owned, 1),
        (Moment::Recorded, 1),
        (Moment::Unmarked, 1),
        (Moment::Marked, 1),
        (Moment::PartCleared, 1),
        (Moment::PartCleared, 3),
        (Moment::Cleared, 1),
        (Moment::ContentBegun, 1),
        (Moment::ContentSwapped, 1),
        (Moment::ContentDone, 1),
        (Moment::ContentNoted, 1),
    ];
    // Two files go and three come, each by one move.
    for number in 1..=5 {
        ends.push((Moment::Moving, number));
        ends.push((Moment::Moved, number));
    }
    let runtime = Runtime::new().unwrap();
    let files = runtime.block_on(cdn(&[
        ("alpha-2.jar", b"alpha two"),
        ("beta.jar", b"beta"),
        ("new.jar", b"new"),
    ]));
    let next = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(end) = ends.get(next.fetch_add(1, Ordering::SeqCst) as usize) {
                    ends_at(&runtime, &files.uri(), *end);
                }
            });
        }
    });
}

/// Has a child change the plugins of a server and end at its moment, and
/// looks at what the next start of the app and of the server make of it.
fn ends_at(runtime: &Runtime, cdn: &str, (moment, count): (Moment, u32)) {
    let name = format!("{moment:?} {count}");
    let root = tempfile::tempdir().unwrap();
    let plugins = {
        let world = World::open(root.path(), cdn);
        let dir = world.add(ID);
        for (file, bytes) in before_the_change() {
            write(&dir, &format!("plugins/{file}"), &bytes);
        }
        // One of them is known to be of Modrinth.
        fs::remove_file(dir.join("plugins/beta.jar")).unwrap();
        let beta = plugin(cdn, "beta", "1", "beta.jar", b"beta");
        runtime.block_on(world.change(vec![beta])).unwrap();
        dir.join("plugins")
    };
    let ended = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--ignored"])
        .env(WHERE, root.path())
        .env(CDN, cdn)
        .env(WHEN, &name)
        .output()
        .unwrap();
    assert_eq!(ended.status.code(), Some(ENDED as i32), "{name}: {ended:?}");

    // The app is started again, and has no internet.
    let world = World::open(root.path(), NOWHERE);
    for (id, taken_back) in world.backups.recover() {
        taken_back.unwrap_or_else(|error| panic!("{name}: {id}: {error:?}"));
    }
    assert!(!world.backups.restore_unfinished(ID), "{name}");
    // The folder is whole: as it was, or as it is to be, with at most what
    // is taken out still to go. No file is lost in either.
    let (before, after) = (before_the_change(), after_the_change());
    let mut with_gamma = after.clone();
    with_gamma.insert("gamma.jar".to_string(), b"gamma".to_vec());
    let now = files_below(&plugins);
    assert!(
        [&before, &after, &with_gamma].contains(&&now),
        "{name}: {:?}",
        names(&now)
    );
    let in_bin = |world: &World| world.bin().get("gamma.jar").cloned();
    assert_eq!(
        now.contains_key("gamma.jar"),
        in_bin(&world).is_none(),
        "{name}"
    );

    // Before the server is started the next time, all of it is done.
    let applied = runtime.block_on(world.contents.apply(&world.backups, ID));
    let applied = applied.unwrap_or_else(|error| panic!("{name}: {error:?}"));
    assert_eq!(applied.left, Vec::new(), "{name}");
    assert_eq!(files_below(&plugins), after, "{name}");
    assert_eq!(in_bin(&world).as_deref(), Some(&b"gamma"[..]), "{name}");
    assert_eq!(world.contents.waiting(ID), 0, "{name}");
    assert!(!plugins.with_file_name(".mcsm-restore").exists(), "{name}");
    // And the file that another took the place of can still be had back.
    let listed = runtime.block_on(world.list(Kind::Plugin));
    // What was known of the one that was turned off is known of it still.
    let beta = listed.iter().find(|item| item.file == "beta.jar.disabled");
    assert_eq!(beta.unwrap().name, "The beta", "{name}");
    let alpha = listed
        .iter()
        .find(|item| item.file == "alpha-2.jar")
        .unwrap();
    assert_eq!(alpha.before.as_deref(), Some("alpha-1.jar"), "{name}");
    let back = runtime.block_on(world.change(vec![Edit::Back(alpha.at.clone())]));
    back.unwrap_or_else(|error| panic!("{name}: {error:?}"));
    assert_eq!(fs::read(plugins.join("alpha-1.jar")).unwrap(), b"alpha one");
}

#[tokio::test]
async fn an_update_that_waits_and_is_turned_off_or_on_is_told_as_both() {
    let files = cdn(&[("a-2.jar", b"a two")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "plugins/a-1.jar", b"a one");
    world.run(ID).await;
    let a = world.item(Kind::Plugin, "a-1.jar").await;
    let edit = plugin_over(&files.uri(), "2", "a-2.jar", b"a two", a.clone());
    world.change(vec![edit]).await.unwrap();

    for (edit, on) in [(Edit::Off(a.clone()), false), (Edit::On(a), true)] {
        world.change(vec![edit]).await.unwrap();
        let listed = world.list(Kind::Plugin).await;
        let number = "2".to_string();
        assert_eq!(listed[0].waiting, Some(Waiting::Becomes { number, on }));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_other_version_is_chosen_for_a_file_that_waits_for_something() {
    let files = cdn(&[("alpha-1.jar", b"alpha one")]).await;
    let world = World::new(&files.uri());
    world.add(ID);
    let put = plugin(&files.uri(), "alpha", "1", "alpha-1.jar", b"alpha one");
    world.change(vec![put]).await.unwrap();
    world.run(ID).await;
    let alpha = world.item(Kind::Plugin, "alpha-1.jar").await;
    world.change(vec![Edit::Off(alpha.clone())]).await.unwrap();

    let refused = world
        .contents
        .choose_over(ID, Kind::Plugin, &alpha, "alpha-2")
        .await;
    assert!(
        matches!(&refused, Err(Error::Changed { name }) if name == "alpha-1.jar"),
        "{refused:?}"
    );
    world.stop(ID).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_other_version_is_chosen_while_another_file_of_the_project_waits() {
    let files = cdn(&[("alpha-1.jar", b"alpha one"), ("alpha-2.jar", b"alpha two")]).await;
    let world = World::new(&files.uri());
    world.add(ID);
    for (number, name, bytes) in [
        ("1", "alpha-1.jar", &b"alpha one"[..]),
        ("2", "alpha-2.jar", &b"alpha two"[..]),
    ] {
        let put = plugin(&files.uri(), "alpha", number, name, bytes);
        world.change(vec![put]).await.unwrap();
    }
    world.run(ID).await;
    let first = world.item(Kind::Plugin, "alpha-1.jar").await;
    let second = world.item(Kind::Plugin, "alpha-2.jar").await;
    world.change(vec![Edit::Off(first)]).await.unwrap();

    // What would be put in would be folded into what waits of the other one.
    let refused = world
        .contents
        .choose_over(ID, Kind::Plugin, &second, "alpha-3")
        .await;
    assert!(
        matches!(&refused, Err(Error::Changed { name }) if name == "alpha-2.jar"),
        "{refused:?}"
    );
    world.stop(ID).await;
}

/// Has the server back up on its own, with no folder for that yet and none that
/// could be made.
fn backs_up_nowhere(world: &World) -> Unwritable {
    let every = |plans: &mut mcsm_core::plans::Plans| {
        plans.set_auto_backup(Some(When::Every { minutes: 180 }));
        Ok(())
    };
    world.ctx.plans.change(ID, every).unwrap();
    // Where the backups go unless the user chooses.
    let servers = world.root.join("locked");
    let locked = Unwritable::new(&servers);
    let mut app = world.ctx.store.settings();
    app.servers_dir = servers;
    world.ctx.store.save_settings(&app).unwrap();
    locked
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_fetched_for_a_change_without_a_folder_for_its_backup() {
    let files = cdn(&[("one.jar", b"one")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    write(&dir, "world/level.dat", b"level");
    let _locked = backs_up_nowhere(&world);

    // Of a server that is off, and of one whose change would wait.
    for runs in [false, true] {
        if runs {
            world.run(ID).await;
        }
        let one = plugin(&files.uri(), "one", "1", "one.jar", b"one");

        let refused = world.change(vec![one]).await;

        assert!(matches!(refused, Err(Error::NoRights(_))), "{refused:?}");
        assert!(files.received_requests().await.unwrap().is_empty());
        assert_eq!(world.contents.waiting(ID), 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_is_not_noted_to_be_taken_back_without_a_folder_for_its_backup() {
    let files = cdn(&[("one.jar", b"one")]).await;
    let world = World::new(&files.uri());
    let dir = world.add(ID);
    let one = plugin(&files.uri(), "one", "1", "one.jar", b"one");
    let done = world.change(vec![one]).await.unwrap();
    let _locked = backs_up_nowhere(&world);
    world.run(ID).await;

    let told = world
        .contents
        .take_back(&world.backups, ID, done.change)
        .await;

    assert!(matches!(told, Err(Error::NoRights(_))), "{told:?}");
    assert_eq!(world.contents.waiting(ID), 0);
    assert!(dir.join("plugins/one.jar").is_file());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_leaves_nothing_waiting_is_not_asked_about() {
    let world = World::new("http://127.0.0.1:1");
    let dir = world.add(ID);
    write(&dir, "plugins/beta.jar", b"beta");
    write(&dir, "world/level.dat", b"level");
    world.run(ID).await;
    let beta = world.item(Kind::Plugin, "beta.jar").await;
    world.change(vec![Edit::Off(beta.clone())]).await.unwrap();
    let _locked = backs_up_nowhere(&world);

    // Back to how it is: there is nothing to back up for.
    world.change(vec![Edit::On(beta)]).await.unwrap();

    assert_eq!(world.contents.waiting(ID), 0);
}

// ---- Terrain, by Modrinth's categories

/// The projects that a Modrinth of a test lists, each with whether it makes
/// terrain.
type Listed = Arc<Mutex<BTreeMap<&'static str, bool>>>;

/// The version of a Fabric mod as Modrinth gives it, whose file at `cdn` holds
/// its own name.
fn fabric_version(cdn: &str, project: &str, number: u8, needs: &[&str]) -> Value {
    let id = format!("{project}-{number}");
    let needs: Vec<Value> = needs
        .iter()
        .map(|project| json!({ "project_id": project, "dependency_type": "required" }))
        .collect();
    json!({
        "id": id,
        "project_id": project,
        "version_number": number.to_string(),
        "version_type": "release",
        "date_published": format!("2026-12-{number:02}T12:00:00Z"),
        "game_versions": ["26.4.1"],
        "loaders": ["fabric"],
        "environment": "server_only",
        "dependencies": needs,
        "files": [{
            "filename": format!("{id}.jar"),
            "url": format!("{cdn}/files/{id}.jar"),
            "hashes": { "sha512": sha512(id.as_bytes()).hex() },
            "size": id.len(),
            "primary": true
        }]
    })
}

/// A Modrinth beside the files, which knows these versions, by the number and
/// what is needed of each. The newest of a project is the last of them.
async fn modrinth_of(versions: &[(&str, u8, &[&str])], listed: &Listed) -> MockServer {
    let server = MockServer::start().await;
    let cdn = server.uri();
    let all: Vec<Value> = versions
        .iter()
        .map(|(project, number, needs)| fabric_version(&cdn, project, *number, needs))
        .collect();
    let mut known = HashMap::new();
    let mut newest = HashMap::new();
    for version in &all {
        let id = version["id"].as_str().unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/files/{id}.jar")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(id.as_bytes().to_vec()))
            .mount(&server)
            .await;
        let last = all
            .iter()
            .rfind(|other| other["project_id"] == version["project_id"]);
        known.insert(sha512(id.as_bytes()).hex(), version.clone());
        newest.insert(sha512(id.as_bytes()).hex(), last.unwrap().clone());
    }
    for (at, told) in [
        ("/v2/version_files", known),
        ("/v2/version_files/update", newest),
    ] {
        Mock::given(method("POST"))
            .and(path(at))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let asked = body["hashes"].as_array().unwrap().iter();
                let found = asked.filter_map(|hash| {
                    let hash = hash.as_str()?;
                    Some((hash.to_string(), told.get(hash)?.clone()))
                });
                ResponseTemplate::new(200).set_body_json(Value::Object(found.collect()))
            })
            .mount(&server)
            .await;
    }
    let listed = listed.clone();
    Mock::given(method("GET"))
        .and(path("/v2/projects"))
        .respond_with(move |request: &Request| {
            let listed = listed.lock().unwrap();
            let projects: Vec<Value> = ids_asked(request)
                .iter()
                .filter_map(|asked| listed.get_key_value(asked.as_str()))
                .map(|(id, terrain)| {
                    let categories: &[&str] = if *terrain {
                        &["worldgen"]
                    } else {
                        &["utility"]
                    };
                    json!({
                        "id": id,
                        "slug": id,
                        "title": id,
                        "categories": categories,
                    })
                })
                .collect();
            ResponseTemplate::new(200).set_body_json(projects)
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v2/project/[^/]+/version$"))
        .respond_with(move |request: &Request| {
            let project = request.url.path_segments().unwrap().nth(2).unwrap();
            let of: Vec<&Value> = all
                .iter()
                .filter(|version| version["project_id"] == project)
                .collect();
            ResponseTemplate::new(200).set_body_json(of)
        })
        .mount(&server)
        .await;
    server
}

fn ids_asked(request: &Request) -> Vec<String> {
    let mut pairs = request.url.query_pairs();
    let (_, ids) = pairs.find(|(key, _)| key == "ids").unwrap();
    serde_json::from_str(&ids).unwrap()
}

/// The projects each question about projects named, in order.
async fn projects_asked(server: &MockServer) -> Vec<Vec<String>> {
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .filter(|request| request.url.path() == "/v2/projects")
        .map(|request| {
            let mut ids = ids_asked(request);
            ids.sort();
            ids
        })
        .collect()
}

/// The files of the mods that the list tells to make terrain.
async fn making_terrain(world: &World) -> Vec<String> {
    let listed = world.list(Kind::Mod).await.into_iter();
    let mut files: Vec<String> = listed
        .filter(|item| item.makes_terrain)
        .map(|item| item.file)
        .collect();
    files.sort();
    files
}

/// Puts in what is chosen for each of these versions, by project and number.
async fn chosen_and_put(world: &World, wanted: &[(&str, u8)]) {
    let mut edits = Vec::new();
    for (project, number) in wanted {
        let version = format!("{project}-{number}");
        let chosen = world
            .contents
            .choose(ID, Kind::Mod, project, Some(&version))
            .await
            .unwrap();
        edits.extend(chosen.puts.into_iter().map(Edit::Put));
    }
    world.change(edits).await.unwrap();
}

/// Updates the mod of this file and gives the change that did it.
async fn updated(world: &World, file: &str) -> ChangeId {
    let item = world.item(Kind::Mod, file).await;
    let chosen = world.contents.choose_updates(ID, &[item]).await.unwrap();
    let edits = chosen.puts.into_iter().map(Edit::Put).collect();
    world.change(edits).await.unwrap().change
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_put_in_from_modrinth_is_told_to_make_terrain_by_its_categories() {
    let listed: Listed = Arc::new(Mutex::new(BTreeMap::from([
        ("terra", true),
        ("lib", true),
        ("plain", false),
    ])));
    let versions: [(&str, u8, &[&str]); 4] = [
        ("terra", 1, &["lib"]),
        ("terra", 2, &["lib"]),
        ("lib", 1, &[]),
        ("plain", 1, &[]),
    ];
    let shop = modrinth_of(&versions, &listed).await;
    let world = World::new(&shop.uri());
    world.add_as(ID, ServerKind::Fabric);

    // Chosen, and brought along as needed.
    chosen_and_put(&world, &[("terra", 1), ("plain", 1)]).await;
    assert_eq!(making_terrain(&world).await, ["lib-1.jar", "terra-1.jar"]);

    // Updated, and taken back.
    world.contents.look_for_updates(ID).await.unwrap();
    let asked = projects_asked(&shop).await.len();
    let change = updated(&world, "terra-1.jar").await;
    assert_eq!(making_terrain(&world).await, ["lib-1.jar", "terra-2.jar"]);
    assert_eq!(
        projects_asked(&shop).await.len(),
        asked + 1,
        "for its title"
    );
    world
        .contents
        .take_back(&world.backups, ID, change)
        .await
        .unwrap();
    assert_eq!(making_terrain(&world).await, ["lib-1.jar", "terra-1.jar"]);

    // Updated when Modrinth lists the project no more: what is known stays.
    listed.lock().unwrap().remove("terra");
    updated(&world, "terra-1.jar").await;
    assert_eq!(making_terrain(&world).await, ["lib-1.jar", "terra-2.jar"]);
}

/// Makes the record of the server one that was written when the categories of
/// what the app put in were not noted with its title.
fn forget_categories(world: &World) {
    let file = world.paths.state.join("content").join(format!("{ID}.json"));
    let mut record: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for known in record["files"].as_object_mut().unwrap().values_mut() {
        let known = known.as_object_mut().unwrap();
        known.insert("terrain".to_string(), false.into());
        known.remove("terrain_told");
    }
    fs::write(&file, record.to_string()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_noted_without_its_categories_gets_them_when_modrinth_is_asked_anyway() {
    let listed: Listed = Arc::new(Mutex::new(BTreeMap::from([
        ("terra", true),
        ("plain", false),
        ("hand", true),
    ])));
    let versions: [(&str, u8, &[&str]); 3] =
        [("terra", 1, &[]), ("plain", 1, &[]), ("hand", 1, &[])];
    let shop = modrinth_of(&versions, &listed).await;
    let world = World::new(&shop.uri());
    let dir = world.add_as(ID, ServerKind::Fabric);
    chosen_and_put(&world, &[("terra", 1), ("plain", 1)]).await;
    forget_categories(&world);
    let before = projects_asked(&shop).await.len();

    // Nothing is asked for this alone.
    let started = world.again();
    started.contents.recognise(ID).await.unwrap();
    assert_eq!(projects_asked(&shop).await.len(), before);

    // A look for updates asks Modrinth anyway.
    started.contents.look_for_updates(ID).await.unwrap();
    assert_eq!(making_terrain(&started).await, ["terra-1.jar"]);
    let asked = projects_asked(&shop).await;
    assert_eq!(asked[before..], [["plain", "terra"]]);

    // Once told, it is not asked again.
    let started = world.again();
    started.contents.look_for_updates(ID).await.unwrap();
    assert_eq!(projects_asked(&shop).await.len(), before + 1);

    // With a file that has no name yet, one question names all of them.
    forget_categories(&world);
    write(&dir, "mods/hand.jar", b"hand-1");
    let started = world.again();
    started.contents.recognise(ID).await.unwrap();
    assert_eq!(making_terrain(&started).await, ["hand.jar", "terra-1.jar"]);
    let asked = projects_asked(&shop).await;
    assert_eq!(asked[before + 1..], [["hand", "plain", "terra"]]);
}

/// Holds a file as a program does that lets nobody else read it.
fn shut(file: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    let mut options = fs::OpenOptions::new();
    options.read(true).share_mode(0).open(file).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_cannot_be_read_just_now_is_not_changed_and_what_waits_stays() {
    for (edit, after) in [("off", "a.jar.disabled"), ("out", "")] {
        let world = World::new(NOWHERE);
        let dir = world.add(ID);
        write(&dir, "plugins/a.jar", b"a");
        write(&dir, "plugins/b.jar", b"b");
        world.run(ID).await;
        let a = world.item(Kind::Plugin, "a.jar").await;
        let b = world.item(Kind::Plugin, "b.jar").await;
        let asked = match edit {
            "off" => Edit::Off(a),
            _ => Edit::Out(a),
        };
        world.change(vec![asked, Edit::Off(b)]).await.unwrap();
        world.stop(ID).await;

        let holds = shut(&dir.join("plugins/a.jar"));
        let applied = world.contents.apply(&world.backups, ID).await;
        assert!(
            matches!(applied, Err(Error::InUse { .. } | Error::Io { .. })),
            "{edit}: {applied:?}"
        );
        assert_eq!(world.contents.waiting(ID), 2, "{edit}");
        assert!(dir.join("plugins/b.jar").exists(), "{edit}");

        // The next start, once it can be read.
        drop(holds);
        let applied = world.apply().await;
        assert_eq!((applied.changed, applied.left), (2, Vec::new()), "{edit}");
        let now = files_below(&dir.join("plugins"));
        let mut expected = vec!["b.jar.disabled"];
        if !after.is_empty() {
            expected.insert(0, after);
        }
        assert_eq!(names(&now), expected, "{edit}");
    }
}

/// A file of this PC as `own_file` gives it, with what a look found: the file
/// it is, and the one it is to take the place of.
fn looked_at(edit: Edit, over: Option<(ItemId, &[u8])>) -> Edit {
    let Edit::PutFile {
        from,
        name,
        kind,
        page,
        curseforge,
        ..
    } = edit
    else {
        panic!("not a file of this PC");
    };
    let seen = Seen {
        sha512: sha512(&fs::read(&from).unwrap()),
        over: over.as_ref().map(|(_, bytes)| sha512(bytes)),
        version: None,
    };
    Edit::PutFile {
        from,
        name,
        kind,
        page,
        curseforge,
        over: over.map(|(at, _)| at),
        seen: Some(Box::new(seen)),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_goes_in_and_what_gives_way_are_the_files_that_were_looked_at() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/a.jar", b"a");
    let a = world.item(Kind::Plugin, "a.jar").await;

    // The file that was chosen is another by the time it is put in.
    let new = looked_at(own_file(&world, "new.jar", b"new"), None);
    write(&world.root, "from/new.jar", b"half of another");
    let refused = world.change(vec![new]).await;
    assert!(
        matches!(&refused, Err(Error::Changed { name }) if name == "new.jar"),
        "{refused:?}"
    );

    // So is the one in the server that was asked about.
    let newer = own_file(&world, "a2.jar", b"a two");
    let newer = looked_at(newer, Some((a.clone(), b"a")));
    write(&dir, "plugins/a.jar", b"a, by hand");
    let refused = world.change(vec![newer]).await;
    assert!(
        matches!(&refused, Err(Error::Changed { name }) if name == "a.jar"),
        "{refused:?}"
    );
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["a.jar"]);
    assert_eq!(now["a.jar"], b"a, by hand");
    assert_eq!(world.contents.waiting(ID), 0);

    // Looked at anew, it goes.
    let newer = own_file(&world, "a2.jar", b"a two");
    let newer = looked_at(newer, Some((a, b"a, by hand")));
    world.change(vec![newer]).await.unwrap();
    let now = files_below(&dir.join("plugins"));
    assert_eq!(names(&now), ["a2.jar"]);
}

/// The bytes of a Fabric mod that calls itself `id`.
fn fabric_mod(id: &str, number: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    let said = json!({ "schemaVersion": 1, "id": id, "version": number });
    std::io::Write::write_all(&mut zip, said.to_string().as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

/// A mod of this PC that is put in under `name`.
fn own_mod(world: &World, name: &str, bytes: &[u8]) -> Edit {
    let Edit::PutFile { from, name, .. } = own_file(world, name, bytes) else {
        unreachable!()
    };
    Edit::PutFile {
        from,
        name,
        kind: Kind::Mod,
        page: None,
        curseforge: false,
        over: None,
        seen: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_files_of_one_mod_do_not_both_go_in() {
    for on in [false, true] {
        let world = World::new(NOWHERE);
        let dir = world.add_as(ID, ServerKind::Fabric);
        if on {
            world.run(ID).await;
        }
        let one = own_mod(&world, "one-1.jar", &fabric_mod("one", "1"));
        let two = own_mod(&world, "one-2.jar", &fabric_mod("One", "2"));
        let other = own_mod(&world, "other.jar", &fabric_mod("other", "1"));
        // Chosen together, and one more while they wait.
        world.change(vec![one, two, other]).await.unwrap();
        if on {
            assert_eq!(world.contents.waiting(ID), 2);
            let three = own_mod(&world, "one-3.jar", &fabric_mod("one", "3"));
            world.change(vec![three]).await.unwrap();
            assert_eq!(world.contents.waiting(ID), 2);
            world.stop(ID).await;
            world.apply().await;
        }
        let now = files_below(&dir.join("mods"));
        let last = if on { "one-3.jar" } else { "one-2.jar" };
        assert_eq!(names(&now), [last, "other.jar"], "on: {on}");
    }
}

/// Puts in `needy`, which does not work without `lib`, and `lib`, both of
/// Modrinth's.
async fn needy_and_lib(world: &World, uri: &str) -> (ItemId, ItemId) {
    let lib = plugin(uri, "lib", "1", "lib.jar", b"lib");
    let mut needing = version(uri, "needy", "1", "needy.jar", b"needy");
    needing.needs = vec![Need {
        project: Some("lib".to_string()),
        version: None,
        how: How::Required,
    }];
    let edits = vec![lib, put(Kind::Plugin, needing, None)];
    world.change(edits).await.unwrap();
    let lib = world.item(Kind::Plugin, "lib.jar").await;
    let needy = world.item(Kind::Plugin, "needy.jar").await;
    (needy, lib)
}

#[tokio::test(flavor = "multi_thread")]
async fn what_came_to_be_needed_is_not_taken_away_at_the_start() {
    let files = cdn(&[("lib.jar", b"lib"), ("needy.jar", b"needy")]).await;
    let uri = files.uri();
    for out in [true, false] {
        let world = World::new(&uri);
        let dir = world.add(ID);
        let (needy, lib) = needy_and_lib(&world, &uri).await;
        world.change(vec![Edit::Off(needy)]).await.unwrap();
        world.run(ID).await;
        let needy = world.item(Kind::Plugin, "needy.jar.disabled").await;
        // Nothing that is on needs it when it is asked to go.
        let goes = match out {
            true => Edit::Out(lib),
            false => Edit::Off(lib),
        };
        world.change(vec![goes]).await.unwrap();
        world.change(vec![Edit::On(needy)]).await.unwrap();
        world.stop(ID).await;

        let applied = world.apply().await;
        let left = vec![Left {
            title: "The lib".to_string(),
            why: Why::Needed,
        }];
        assert_eq!((applied.changed, applied.left), (1, left), "out: {out}");
        let now = files_below(&dir.join("plugins"));
        assert_eq!(names(&now), ["lib.jar", "needy.jar"], "out: {out}");
        assert!(world.bin().is_empty(), "out: {out}");
        assert_eq!(world.contents.waiting(ID), 0, "out: {out}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_user_was_told_is_needed_goes_all_the_same() {
    let files = cdn(&[("lib.jar", b"lib"), ("needy.jar", b"needy")]).await;
    let uri = files.uri();
    for (on, out) in [(false, true), (false, false), (true, true), (true, false)] {
        let world = World::new(&uri);
        let dir = world.add(ID);
        let (_, lib) = needy_and_lib(&world, &uri).await;
        if on {
            world.run(ID).await;
        }
        let goes = match out {
            true => Edit::Out(lib),
            false => Edit::Off(lib),
        };
        world.change(vec![goes]).await.unwrap();
        if on {
            world.stop(ID).await;
            assert_eq!(world.apply().await.left, Vec::new(), "on: {on}, out: {out}");
        }
        let now = files_below(&dir.join("plugins"));
        let expected: &[&str] = match out {
            true => &["needy.jar"],
            false => &["lib.jar.disabled", "needy.jar"],
        };
        assert_eq!(names(&now), expected, "on: {on}, out: {out}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_left_is_told_by_which_it_is() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/a.jar", b"a");
    write(&dir, "plugins/b.jar.disabled", b"b");
    let a = world.item(Kind::Plugin, "a.jar").await;
    let b = world.item(Kind::Plugin, "b.jar.disabled").await;
    world.bin_works.store(false, Ordering::SeqCst);

    let done = world
        .change(vec![Edit::Out(a.clone()), Edit::Out(b.clone())])
        .await
        .unwrap();
    assert_eq!(done.left.len(), 2);
    assert_eq!(done.left_at, [a, b]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_tells_of_the_one_that_waits_to_be_put_in_as_the_same() {
    let world = World::new(NOWHERE);
    world.add_as(ID, ServerKind::Fabric);
    world.run(ID).await;
    let one = own_mod(&world, "one-1.jar", &fabric_mod("one", "1"));
    world.change(vec![one]).await.unwrap();

    for (id, coming) in [("one", Some("one-1.jar")), ("other", None)] {
        let file = world.root.join("from").join(format!("{id}-2.jar"));
        fs::write(&file, fabric_mod(id, "2")).unwrap();
        let on = Arc::new(|_, _| {});
        let looked = world
            .contents
            .look_at(ID, Own::File(file), on, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(looked.coming.as_deref(), coming, "{id}");
        assert_eq!(looked.has, None, "{id}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_to_go_in_that_cannot_be_read_just_now_is_not_used_up() {
    let files = cdn(&[("one.jar", b"one"), ("two.jar", b"two")]).await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    world.run(ID).await;
    let edits = vec![
        plugin(&uri, "one", "1", "one.jar", b"one"),
        plugin(&uri, "two", "1", "two.jar", b"two"),
    ];
    world.change(edits).await.unwrap();
    world.stop(ID).await;

    // Another program holds what was fetched.
    let fetched = world.paths.cache.join("content").join(sha512(b"one").hex());
    let holds = shut(&fetched);
    let applied = world.contents.apply(&world.backups, ID).await;
    assert!(
        matches!(applied, Err(Error::InUse { .. } | Error::Io { .. })),
        "{applied:?}"
    );
    assert_eq!(world.contents.waiting(ID), 2);
    assert!(files_below(&dir.join("plugins")).is_empty());

    drop(holds);
    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.left), (2, Vec::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_that_fails_for_a_moment_waits_for_the_next_start() {
    // Why it cannot go just now: it cannot be moved, or it cannot be read
    // any more once the rest is exchanged.
    for unreadable in [false, true] {
        let world = World::new(NOWHERE);
        let dir = world.add(ID);
        write(&dir, "plugins/a.jar", b"a");
        write(&dir, "plugins/b.jar", b"b");
        world.run(ID).await;
        let a = world.item(Kind::Plugin, "a.jar").await;
        let b = world.item(Kind::Plugin, "b.jar").await;
        let edits = vec![Edit::Out(a), Edit::Off(b)];
        world.change(edits).await.unwrap();
        world.stop(ID).await;

        let holds: Arc<Mutex<Option<fs::File>>> = Arc::default();
        if unreadable {
            let (kept, file) = (holds.clone(), dir.join("plugins/a.jar"));
            *world.hook.lock().unwrap() = Some(Box::new(move |_| {
                kept.lock().unwrap().get_or_insert_with(|| shut(&file));
            }));
        } else {
            let fails = AtomicBool::new(true);
            let bin = world.root.join("moved");
            world.contents.trash_with(Arc::new(move |server, at| {
                if fails.swap(false, Ordering::SeqCst) {
                    return Err(Error::Cancelled);
                }
                fs::create_dir_all(&bin).unwrap();
                fs::rename(server.dir.join(at), bin.join("a.jar")).unwrap();
                Ok(())
            }));
        }

        let applied = world.apply().await;
        let left = vec![Left {
            title: "a.jar".to_string(),
            why: Why::NotTakenOut,
        }];
        assert_eq!((applied.changed, applied.left), (1, left), "{unreadable}");
        assert!(applied.still_waits, "{unreadable}");
        assert_eq!(world.contents.waiting(ID), 1, "{unreadable}");

        // The next start, once it can.
        *world.hook.lock().unwrap() = None;
        holds.lock().unwrap().take();
        let applied = world.apply().await;
        assert_eq!(
            (applied.changed, applied.left, applied.still_waits),
            (1, Vec::new(), false),
            "{unreadable}"
        );
        let now = files_below(&dir.join("plugins"));
        assert_eq!(names(&now), ["b.jar.disabled"], "{unreadable}");
    }
}

/// What fails to go and is not there any more cannot be waited for.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_of_what_is_gone_by_then_does_not_wait() {
    let world = World::new(NOWHERE);
    let dir = world.add(ID);
    write(&dir, "plugins/a.jar", b"a");
    world.run(ID).await;
    let a = world.item(Kind::Plugin, "a.jar").await;
    world.change(vec![Edit::Out(a)]).await.unwrap();
    world.stop(ID).await;
    world.contents.trash_with(Arc::new(|server, at| {
        fs::remove_file(server.dir.join(at)).unwrap();
        Err(Error::Cancelled)
    }));

    let applied = world.apply().await;
    assert_eq!((applied.changed, applied.still_waits), (0, false));
    assert_eq!(world.contents.waiting(ID), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_on_outlasts_a_record_that_cannot_be_written() {
    for given_up in [false, true] {
        let world = World::new(NOWHERE);
        let dir = world.add(ID);
        write(&dir, "plugins/a.jar", b"a");
        write(&dir, "plugins/b.jar", b"b");
        // Done at once, so that there is a record to hold.
        write(&dir, "plugins/c.jar", b"c");
        let c = world.item(Kind::Plugin, "c.jar").await;
        world.change(vec![Edit::Off(c)]).await.unwrap();
        world.run(ID).await;
        let a = world.item(Kind::Plugin, "a.jar").await;
        let b = world.item(Kind::Plugin, "b.jar").await;
        let edits = vec![Edit::Out(a), Edit::Off(b)];
        world.change(edits).await.unwrap();
        world.stop(ID).await;
        world
            .contents
            .trash_with(Arc::new(|_, _| Err(Error::Cancelled)));
        let record = world.paths.state.join("content").join(format!("{ID}.json"));
        let reading = held(&record);
        let applied = world.apply().await;
        assert_eq!((applied.changed, applied.still_waits), (1, true));
        drop(reading);

        if given_up {
            let dropped = world.contents.drop_waiting(&world.backups, ID);
            dropped.await.unwrap();
            assert_eq!(world.contents.waiting(ID), 0);
        } else {
            world.apply().await;
            assert_eq!(world.contents.waiting(ID), 1);
        }
        assert!(dir.join("plugins/a.jar").exists());
    }
}

/// A version of Modrinth's that does not work without `lib`.
fn needing_lib(uri: &str, kind: Kind, name: &str) -> Edit {
    let mut needing = version(uri, "needy", "1", name, b"needy");
    needing.needs = vec![Need {
        project: Some("lib".to_string()),
        version: None,
        how: How::Required,
    }];
    put(kind, needing, None)
}

fn lib_as(uri: &str, kind: Kind) -> Edit {
    let (name, bytes): (_, &[u8]) = match kind {
        Kind::DataPack => ("lib.zip", b"lib pack"),
        _ => ("lib.jar", b"lib"),
    };
    put(kind, version(uri, "lib", "1", name, bytes), None)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_data_pack_and_a_plugin_of_one_project_do_not_stand_for_each_other() {
    let files = cdn(&[
        ("lib.jar", b"lib"),
        ("lib.zip", b"lib pack"),
        ("needy.jar", b"needy"),
        ("needy.zip", b"needy"),
    ])
    .await;
    let uri = files.uri();
    // Of what kind the one is that needs, whether there is the other kind of
    // it too, which of the two is turned off, and whether that is left.
    for (needer, both, off, left) in [
        (Kind::Plugin, true, Kind::Plugin, true),
        (Kind::DataPack, true, Kind::DataPack, true),
        (Kind::Plugin, true, Kind::DataPack, false),
        // Nothing of its own kind: the other stands in.
        (Kind::Plugin, false, Kind::DataPack, true),
    ] {
        let case = format!("{needer:?} {both} {off:?}");
        let world = World::new(&uri);
        world.add(ID);
        let name = match needer {
            Kind::DataPack => "needy.zip",
            _ => "needy.jar",
        };
        let mut edits = vec![needing_lib(&uri, needer, name), lib_as(&uri, off)];
        if both {
            let other = match off {
                Kind::DataPack => Kind::Plugin,
                _ => Kind::DataPack,
            };
            edits.push(lib_as(&uri, other));
        }
        world.change(edits).await.unwrap();
        let needy = world.item(needer, name).await;
        world.change(vec![Edit::Off(needy)]).await.unwrap();
        world.run(ID).await;
        let file = if off == Kind::DataPack {
            "lib.zip"
        } else {
            "lib.jar"
        };
        let lib = world.item(off, file).await;
        let listed = world.list(needer).await;
        let needy = listed.iter().find(|item| item.file.starts_with("needy"));
        let needy = needy.unwrap().at.clone();
        world.change(vec![Edit::Off(lib)]).await.unwrap();
        world.change(vec![Edit::On(needy)]).await.unwrap();
        world.stop(ID).await;

        let applied = world.apply().await;
        let needed = Left {
            title: "The lib".to_string(),
            why: Why::Needed,
        };
        let expected = if left { vec![needed] } else { Vec::new() };
        assert_eq!(applied.left, expected, "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_data_pack_that_comes_does_not_stand_for_a_plugin_that_does_not() {
    let files = cdn(&[
        ("lib.jar", b"lib"),
        ("lib.zip", b"lib pack"),
        ("needy.jar", b"needy"),
    ])
    .await;
    let uri = files.uri();
    let world = World::new(&uri);
    let dir = world.add(ID);
    world.run(ID).await;
    let edits = vec![
        lib_as(&uri, Kind::Plugin),
        lib_as(&uri, Kind::DataPack),
        needing_lib(&uri, Kind::Plugin, "needy.jar"),
    ];
    world.change(edits).await.unwrap();
    world.stop(ID).await;
    let fetched = world.paths.cache.join("content").join(sha512(b"lib").hex());
    fs::remove_file(fetched).unwrap();

    let applied = world.apply().await;
    let left = |title: &str, why| Left {
        title: title.to_string(),
        why,
    };
    let expected = [left("The lib", Why::NotHad), left("The needy", Why::Needs)];
    assert_eq!(applied.left, expected);
    assert!(files_below(&dir.join("plugins")).is_empty());
}
