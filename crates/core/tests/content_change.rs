//! Changing the mods, plugins and data packs of a server: all of a change or
//! nothing of it, also when the app ends in the middle, and never over what
//! the user did meanwhile. Files come from a server on this computer, and what
//! is taken out goes to a folder that stands in for the Recycle Bin.

mod fake;

use std::collections::BTreeMap;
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
use mcsm_core::content::choose::Put;
use mcsm_core::content::modrinth::{Channel, How, Modrinth, Need, Version, VersionFile};
use mcsm_core::content::{
    Applied, ChangeId, Contents, Edit, From, Item, ItemId, Kind, Sha512, Told, Waiting,
};
use mcsm_core::copy::{CopyPick, CopyRequest};
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::{JobState, JobView, Jobs};
use mcsm_core::paths::Paths;
use mcsm_core::plans::{PlanStore, When};
use mcsm_core::run::{self, RunState, Supervisor};
use mcsm_core::store::Store;
use mcsm_core::{CoreCtx, Error};
use sha2::Digest;
use tempfile::TempDir;
use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use fake::{config, fake_server, free_port, java_exe};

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
        let dir = self.paths.servers.join(id);
        self.ctx.store.add(&dir, &config(id, "")).unwrap();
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
        [Some(Waiting::Becomes("2".to_string())), Some(Waiting::Off)]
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
    let mut left = applied.left.clone();
    left.sort();
    // What needs the one that was not put in is not put in either.
    assert_eq!(
        left,
        ["The alpha", "The lib", "The needy", "beta.jar", "gamma.jar"]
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
    assert_eq!(done.left, ["own.jar"]);
    assert!(dir.join("plugins/own.jar").exists());
    world.bin_works.store(true, Ordering::SeqCst);

    let alpha = world.item(Kind::Plugin, "alpha.jar").await;
    let done = world
        .change(vec![Edit::Out(alpha), Edit::Out(own)])
        .await
        .unwrap();
    assert_eq!(done.left, Vec::<String>::new());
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
    assert_eq!(later.contents.failed_after(ID), Some(done.change));

    later.contents.ran(ID);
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
    for (name, days) in [("own-old", 31), ("own-new", 29)] {
        fs::write(cache.join(name), "fetched").unwrap();
        age(&cache.join(name), days);
    }
    let world = world.again();
    world.contents.expire();
    assert!(!kept(sha512(b"alpha one")).exists());
    assert!(kept(sha512(b"beta one")).exists());
    assert!(!cache.join(sha512(b"alpha two").hex()).exists());
    assert!(cache.join(sha512(b"beta two").hex()).exists());
    assert!(!cache.join("own-old").exists());
    assert!(cache.join("own-new").exists());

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
        (Moment::ContentSwapped, 1),
        (Moment::ContentNoted, 1),
    ];
    // Two files go and three come, each by one move.
    for number in 1..=5 {
        ends.push((Moment::Moving, number));
        ends.push((Moment::Moved, number));
    }
    let runtime = Runtime::new().unwrap();
    let files = runtime.block_on(cdn(&[("alpha-2.jar", b"alpha two"), ("new.jar", b"new")]));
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
    assert_eq!(applied.left, Vec::<String>::new(), "{name}");
    assert_eq!(files_below(&plugins), after, "{name}");
    assert_eq!(in_bin(&world).as_deref(), Some(&b"gamma"[..]), "{name}");
    assert_eq!(world.contents.waiting(ID), 0, "{name}");
    assert!(!plugins.with_file_name(".mcsm-restore").exists(), "{name}");
    // And the file that another took the place of can still be had back.
    let listed = runtime.block_on(world.list(Kind::Plugin));
    let alpha = listed
        .iter()
        .find(|item| item.file == "alpha-2.jar")
        .unwrap();
    assert_eq!(alpha.before.as_deref(), Some("alpha-1.jar"), "{name}");
    let back = runtime.block_on(world.change(vec![Edit::Back(alpha.at.clone())]));
    back.unwrap_or_else(|error| panic!("{name}: {error:?}"));
    assert_eq!(fs::read(plugins.join("alpha-1.jar")).unwrap(), b"alpha one");
}
