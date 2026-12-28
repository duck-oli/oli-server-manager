//! Listing a server's settings before its first run. In place of Java runs
//! `examples/fake_tool.rs`, which does what the lines of the "server jar" say:
//! no server is ever started.

use std::fs;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use mcsm_core::catalog::Catalog;
use mcsm_core::config::{InitLimits, SettingsSource, basic_entries, init_settings};
use mcsm_core::http::{Artifact, Fetch, Hash, Http};
use mcsm_core::install::{InstallRequest, Progress, Step, clean_leftovers, install_with};
use mcsm_core::java::{JavaHome, JavaStore};
use mcsm_core::jobs::Jobs;
use mcsm_core::model::{JavaChoice, JavaVendor, LaunchSpec, Server, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::plans::PlanStore;
use mcsm_core::provider::{
    Build, Channel, GameVersion, InstallPlan, LaunchDetect, Method, Provider,
};
use mcsm_core::store::Store;
use mcsm_core::{CoreCtx, Error, Result};
use sha1::{Digest, Sha1};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Log, names, put};

const GAME: &str = "26.4.1";
/// Where the Vanilla server is downloaded from.
const VANILLA: &str = "/vanilla/server.jar";

/// The built `fake_tool`, under a name of its own: the tests of installing build
/// one too.
fn fake_tool() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let exe = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fake_tool_init.exe");
        let made = Command::new(Path::new(env!("CARGO")).with_file_name("rustc.exe"))
            .args(["--edition", "2024", "-o"])
            .arg(&exe)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fake_tool.rs"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        exe
    })
}

/// The order that writes a `server.properties` of `entries` entries.
fn listing(entries: usize) -> String {
    let lines: Vec<String> = (0..entries).map(|n| format!("key-{n}=v")).collect();
    format!("write=server.properties:{}", lines.join("|"))
}

/// How many entries the `server.properties` in `dir` has.
fn entries(dir: &Path) -> usize {
    let text = fs::read(dir.join("server.properties")).unwrap();
    mcsm_core::config::Properties::parse(&text).keys().count()
}

/// Offers one Java 25 build of `plan`, or cannot be reached.
#[derive(Clone)]
struct Fake {
    plan: Option<InstallPlan>,
    asked: Arc<Mutex<Vec<(ServerKind, String)>>>,
    kind: ServerKind,
}

#[async_trait]
impl Provider for Fake {
    async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
        unreachable!("listing settings asks for no versions")
    }

    async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
        Ok(vec![Build {
            id: "7".to_string(),
            channel: Channel::Stable,
            recommended: false,
        }])
    }

    async fn plan(&self, _: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        self.asked
            .lock()
            .unwrap()
            .push((self.kind, format!("{game} {build}")));
        self.plan.clone().ok_or(Error::Offline)
    }
}

struct World {
    server: MockServer,
    ctx: CoreCtx,
    paths: Paths,
    dir: TempDir,
    java: JavaHome,
    asked: Arc<Mutex<Vec<(ServerKind, String)>>>,
}

/// Limits no test run takes as long as.
const AMPLE: InitLimits = InitLimits {
    usual: Duration::from_secs(60),
    first_run: Duration::from_secs(60),
};

/// The time limits for a run that a test means to be ended, shortest first. On a
/// busy PC the run may not get as far as the test needs in time, and is then
/// tried again with more.
fn limits_to_try() -> impl Iterator<Item = InitLimits> {
    [3, 15, 60].into_iter().map(|seconds| {
        let limit = Duration::from_secs(seconds);
        InitLimits {
            usual: limit,
            first_run: limit,
        }
    })
}

const TOO_BUSY: &str = "the run never got far enough to be ended";

impl World {
    /// With a Vanilla server that does what `vanilla` says. `None`: it cannot be
    /// looked up.
    async fn new(vanilla: Option<&[&str]>) -> World {
        World::with_limits(vanilla, AMPLE).await
    }

    async fn with_limits(vanilla: Option<&[&str]>, limits: InitLimits) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let server = MockServer::start().await;
        let http = Arc::new(
            Http::new(&paths)
                .unwrap()
                .with_retry_delays([Duration::ZERO; 3]),
        );
        let plan = match vanilla {
            None => None,
            Some(orders) => {
                let body = orders.join("\n").into_bytes();
                Mock::given(method("GET"))
                    .and(path(VANILLA))
                    .respond_with(ResponseTemplate::new(200).set_body_bytes(body.clone()))
                    .mount(&server)
                    .await;
                Some(run_jar(format!("{}{VANILLA}", server.uri()), &body))
            }
        };
        let asked = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            plan,
            asked: asked.clone(),
            kind: ServerKind::Vanilla,
        };
        let jobs = Jobs::new()
            .with_providers(move |kind, _| {
                Box::new(Fake {
                    kind,
                    ..fake.clone()
                })
            })
            .with_init_limits(limits);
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
            jobs: Arc::new(jobs),
            layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: mcsm_core::cores::Cores::open(&paths),
            reach: mcsm_core::reach::Reach::open(&paths),
            http,
        };
        let exe = paths.java.join("mojang-25-jre/bin/java.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::copy(fake_tool(), &exe).unwrap();
        World {
            server,
            ctx,
            paths,
            dir,
            java: JavaHome {
                exe,
                vendor: JavaVendor::Mojang,
                major: 25,
            },
            asked,
        }
    }

    /// A server folder whose jar does what `orders` say.
    fn server(&self, orders: &[&str]) -> PathBuf {
        let dir = self.outside("server");
        put(&dir, "server.jar", orders.join("\n"));
        dir
    }

    fn outside(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    async fn list(&self, dir: &Path, config: &ServerConfig) -> Result<SettingsSource> {
        let cancel = CancellationToken::new();
        init_settings(&self.ctx, dir, config, &self.java, &cancel).await
    }

    /// How often the Vanilla jar was downloaded.
    async fn downloads(&self) -> usize {
        let requests = self.server.received_requests().await.unwrap();
        requests
            .iter()
            .filter(|request| request.url.path() == VANILLA)
            .count()
    }

    /// The Vanilla server's own folders that are left.
    fn scratch(&self) -> Vec<String> {
        match fs::read_dir(&self.paths.tmp) {
            Ok(_) => names(&self.paths.tmp),
            Err(_) => Vec::new(),
        }
    }

    /// Installs a server whose jar does what `orders` say.
    async fn install(
        &self,
        req: InstallRequest,
        method: Method,
        orders: &[&str],
    ) -> (Result<Server>, Vec<Progress>) {
        let body = orders.join("\n").into_bytes();
        let at = "/server/server.jar";
        Mock::given(wiremock::matchers::method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body.clone()))
            .mount(&self.server)
            .await;
        let mut plan = run_jar(format!("{}{at}", self.server.uri()), &body);
        plan.method = method;
        if matches!(plan.method, Method::BuildTools { .. }) {
            plan.artifact.file_name = "BuildTools.jar".to_string();
        }
        let provider = Fake {
            plan: Some(plan),
            asked: Arc::default(),
            kind: req.kind,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let result = install_with(&self.ctx, &provider, req, tx, cancel).await;
        (result, std::iter::from_fn(|| rx.try_recv().ok()).collect())
    }
}

fn run_jar(url: String, body: &[u8]) -> InstallPlan {
    InstallPlan {
        java_major: 25,
        artifact: Artifact {
            url,
            file_name: "server.jar".to_string(),
            hash: Some(Hash::Sha1(sha1(body))),
            size: Some(body.len() as u64),
        },
        method: Method::RunJar,
    }
}

fn sha1(body: &[u8]) -> String {
    Sha1::digest(body)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn config(kind: ServerKind) -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: "a".to_string(),
        name: "a".to_string(),
        kind,
        loader: None,
        game: GAME.to_string(),
        build: "7".to_string(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 4096,
        jvm_args: "-XX:+UseZGC -Xmx9G".to_string(),
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        color: 0,
        settings_ready: false,
    }
}

fn request() -> InstallRequest {
    InstallRequest {
        name: "a".to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: GAME.to_string(),
        build: None,
        memory_mb: 2048,
        java: JavaChoice::Auto,
        parent_dir: None,
        eula_accepted: true,
    }
}

/// Whether some process keeps the file open for itself.
fn is_held(path: &Path) -> bool {
    let open = fs::OpenOptions::new().write(true).share_mode(0).open(path);
    open.is_err()
}

async fn until(mut done: impl FnMut() -> bool) {
    for _ in 0..6000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("waited in vain");
}

/// The arguments the fake wrote down, and the folder it ran in.
fn seen(file: &Path) -> (PathBuf, Vec<String>) {
    let text = fs::read_to_string(file).unwrap();
    let mut lines = text.lines().map(String::from);
    (lines.next().unwrap().into(), lines.collect())
}

/// What the app logs while the guard is kept. Only for tests on one thread.
fn capture() -> (Log, tracing::subscriber::DefaultGuard) {
    // Without a subscriber for the other threads, one of them that reaches a
    // line first can switch it off for this one too.
    static OTHERS: Once = Once::new();
    OTHERS.call_once(|| {
        let nowhere = tracing_subscriber::fmt().with_writer(io::sink).finish();
        let _ = tracing::subscriber::set_global_default(nowhere);
    });
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (log, tracing::subscriber::set_default(subscriber))
}

const FIXED: [&str; 9] = [
    "-Xmx1G",
    "-Dfile.encoding=UTF-8",
    "-Dstdin.encoding=UTF-8",
    "-Dstdout.encoding=UTF-8",
    "-Dstderr.encoding=UTF-8",
    "-Dsun.stdout.encoding=UTF-8",
    "-Dsun.stderr.encoding=UTF-8",
    "-Dterminal.jline=false",
    "-Dterminal.ansi=false",
];

fn command(rest: &[&str]) -> Vec<String> {
    FIXED
        .iter()
        .chain(rest)
        .map(|word| word.to_string())
        .collect()
}

#[tokio::test]
async fn init_uses_own_server() {
    let world = World::new(Some(&[])).await;
    let dir = world.server(&["args=seen.txt", &listing(73)]);

    let source = world.list(&dir, &config(ServerKind::Paper)).await.unwrap();

    assert_eq!(source, SettingsSource::Own);
    assert_eq!(entries(&dir), 73);
    let (folder, args) = seen(&dir.join("seen.txt"));
    assert_eq!(
        fs::canonicalize(folder).unwrap(),
        fs::canonicalize(&dir).unwrap()
    );
    // Without the user's own options and the server's memory.
    assert_eq!(
        args,
        command(&["-jar", "server.jar", "--initSettings", "nogui"])
    );
    assert!(world.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn init_command_is_protected_like_the_start() {
    let world = World::new(None).await;
    let dir = world.server(&["args=seen.txt", &listing(10)]);
    let mut server = config(ServerKind::Vanilla);
    server.game = "1.17.1".to_string();

    world.list(&dir, &server).await.unwrap();

    assert_eq!(
        seen(&dir.join("seen.txt")).1,
        command(&[
            "-Dlog4j2.formatMsgNoLookups=true",
            "-jar",
            "server.jar",
            "--initSettings",
            "nogui"
        ])
    );

    // One that needs a file finds it, and is told of it last of all.
    let dir = world.outside("old");
    put(&dir, "first.txt", "args=seen.txt\n");
    put(&dir, "second.txt", listing(10));
    server.game = "1.12.2".to_string();
    server.launch = LaunchSpec::ArgFiles {
        files: vec!["first.txt".to_string(), "second.txt".to_string()],
    };
    world.list(&dir, &server).await.unwrap();
    assert_eq!(
        seen(&dir.join("seen.txt")).1,
        command(&[
            "@first.txt",
            "-Dlog4j.configurationFile=oli-log4j2-1.12.xml",
            "@second.txt",
            "--initSettings",
            "nogui"
        ])
    );
    let text = fs::read_to_string(dir.join("oli-log4j2-1.12.xml")).unwrap();
    assert!(text.contains("%msg{nolookups}"), "{text}");

    // Started from argument files, as Forge is.
    let dir = world.outside("forge");
    put(&dir, "user_jvm_args.txt", "args=seen.txt\n");
    put(&dir, "libraries/win_args.txt", listing(10));
    let mut server = config(ServerKind::Forge);
    server.launch = LaunchSpec::ArgFiles {
        files: vec![
            "user_jvm_args.txt".to_string(),
            "libraries/win_args.txt".to_string(),
        ],
    };

    let source = world.list(&dir, &server).await.unwrap();

    assert_eq!(source, SettingsSource::Own);
    assert_eq!(
        seen(&dir.join("seen.txt")).1,
        command(&[
            "@user_jvm_args.txt",
            "@libraries/win_args.txt",
            "--initSettings",
            "nogui"
        ])
    );
}

#[tokio::test]
async fn init_runs_nothing_when_the_list_is_there() {
    let world = World::new(Some(&[&listing(73)])).await;
    let dir = world.server(&["write=ran", &listing(73)]);
    let ten: String = (0..10).map(|n| format!("k{n}=v\n")).collect();
    put(&dir, "server.properties", &ten);

    let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

    assert_eq!(source, SettingsSource::Own);
    assert!(!dir.join("ran").exists());
    assert_eq!(
        fs::read_to_string(dir.join("server.properties")).unwrap(),
        ten
    );

    // One fewer is too few to be a server's list, and too many to write over.
    for short in [ten.replace("k9=v\n", ""), "motd=mine\n".to_string()] {
        put(&dir, "server.properties", &short);
        let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();
        assert_eq!(source, SettingsSource::NotYet);
        assert!(!dir.join("ran").exists());
        let left = fs::read_to_string(dir.join("server.properties")).unwrap();
        assert_eq!(left, short);
        assert!(world.asked.lock().unwrap().is_empty());
    }

    // A file without entries is no list.
    put(&dir, "server.properties", "# nothing yet\n");
    world.list(&dir, &config(ServerKind::Forge)).await.unwrap();
    assert!(dir.join("ran").exists());
}

#[tokio::test]
async fn init_ignores_the_exit_code_and_reads_all_the_output() {
    let world = World::new(None).await;
    // More than a pipe holds, so that a run that is not read would hang.
    let dir = world.server(&["flood=20", &listing(10), "exit=1"]);

    let source = world.list(&dir, &config(ServerKind::Paper)).await.unwrap();

    assert_eq!(source, SettingsSource::Own);
}

#[tokio::test]
async fn init_falls_back_to_vanilla() {
    let outside = tempfile::tempdir().unwrap();
    let note = outside.path().join("args");
    let found = outside.path().join("found");
    let orders = [
        format!("args={}", note.display()),
        format!("ls={}", found.display()),
        listing(73),
        "write=world/level.dat".to_string(),
        "write=eula.txt:eula=false".to_string(),
    ];
    let orders: Vec<&str> = orders.iter().map(String::as_str).collect();
    let world = World::new(Some(&orders)).await;
    // Like Forge, which takes no notice of `--initSettings`.
    let dir = world.server(&["write=server.properties:#Minecraft server properties"]);

    let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

    assert_eq!(source, SettingsSource::VanillaCopy);
    assert_eq!(entries(&dir), 73);
    // Nothing but the list moved over.
    assert_eq!(names(&dir), ["server.jar", "server.properties"]);
    assert_eq!(
        *world.asked.lock().unwrap(),
        [(ServerKind::Vanilla, format!("{GAME} {GAME}"))]
    );
    let (folder, args) = seen(&note);
    assert_eq!(
        args,
        command(&["-jar", "server.jar", "--initSettings", "nogui"])
    );
    // A folder of its own, with nothing but the jar, and gone afterwards.
    assert_eq!(
        folder.parent().map(|parent| parent.file_name()),
        Some(world.paths.tmp.file_name())
    );
    assert_eq!(
        fs::read_to_string(&found).unwrap(),
        ".temporary\nserver.jar"
    );
    assert!(!folder.exists());
    assert_eq!(world.scratch(), [""; 0]);
}

#[tokio::test]
async fn init_keeps_a_list_that_came_while_the_copy_ran() {
    // From `<local>/<app>/tmp/<folder of the copy>` to the server's folder.
    let meanwhile = listing(12).replace("write=", "write=../../../../server/");
    let world = World::new(Some(&[&meanwhile, &listing(73)])).await;
    let dir = world.server(&[]);

    let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

    assert_eq!(source, SettingsSource::Own);
    assert_eq!(entries(&dir), 12);
}

#[tokio::test]
async fn init_reuses_the_jar_forge_downloaded() {
    let body = listing(73);
    let world = World::new(Some(&[&body])).await;
    let dir = world.server(&[]);
    put(
        &dir,
        "libraries/net/minecraft/server/26.4.1/server-26.4.1-bundled.jar",
        &body,
    );

    let source = world
        .list(&dir, &config(ServerKind::NeoForge))
        .await
        .unwrap();

    assert_eq!(source, SettingsSource::VanillaCopy);
    assert_eq!(world.downloads().await, 0);
}

#[tokio::test]
async fn init_takes_the_right_one_of_jars_of_one_size() {
    let body = listing(73);
    let world = World::new(Some(&[&body])).await;
    let dir = world.server(&[]);
    let folder = "libraries/net/minecraft/server";
    put(
        &dir,
        &format!("{folder}/a.jar"),
        body.replace("key-0=v", "key-0=w"),
    );
    put(&dir, &format!("{folder}/b.jar"), &body);

    let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

    assert_eq!(source, SettingsSource::VanillaCopy);
    assert_eq!(world.downloads().await, 0);
    assert!(
        !fs::read_to_string(dir.join("server.properties"))
            .unwrap()
            .contains("key-0=w")
    );
}

#[tokio::test]
async fn init_downloads_a_jar_that_is_not_the_right_one() {
    let body = listing(73);
    let world = World::new(Some(&[&body])).await;
    let dir = world.server(&[]);
    // The same size, so only the checksum tells.
    put(
        &dir,
        "libraries/net/minecraft/server/x.jar",
        body.replace("key-0=v", "key-0=w"),
    );
    // Not where Forge keeps the server.
    put(&dir, "libraries/net/minecraft/x.jar", &body);
    // Behind a link, which is not followed.
    let away = world.outside("away");
    put(&away, "y.jar", &body);
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&dir.join(r"libraries\net\minecraft\server\linked"), &away])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");

    let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

    assert_eq!(source, SettingsSource::VanillaCopy);
    assert_eq!(world.downloads().await, 1);
}

#[tokio::test]
async fn init_never_touches_eula_or_world() {
    let world = World::new(Some(&[&listing(73)])).await;
    // An old server would make a world with an accepted EULA.
    let dir = world.server(&["write=world/level.dat", "write=eula.txt:eula=false"]);
    let eula = "#By Mojang\neula = TRUE\n";
    put(&dir, "eula.txt", eula);

    // Vanilla too: the copy is the first run of it, not a second one.
    for kind in [ServerKind::Paper, ServerKind::Vanilla] {
        let _ = fs::remove_file(dir.join("server.properties"));

        let source = world.list(&dir, &config(kind)).await.unwrap();

        assert_eq!(source, SettingsSource::VanillaCopy, "{kind:?}");
        assert_eq!(fs::read_to_string(dir.join("eula.txt")).unwrap(), eula);
        assert_eq!(names(&dir), ["eula.txt", "server.jar", "server.properties"]);
    }
}

#[tokio::test]
async fn init_vanilla_does_not_try_itself_twice() {
    let world = World::new(Some(&[&listing(73)])).await;
    // Vanilla 1.12.2 writes an empty file.
    let dir = world.server(&["write=server.properties:#Minecraft server properties"]);

    let source = world
        .list(&dir, &config(ServerKind::Vanilla))
        .await
        .unwrap();

    assert_eq!(source, SettingsSource::NotYet);
    assert!(world.asked.lock().unwrap().is_empty());
    // An empty file gets the basic entries.
    let written = fs::read(dir.join("server.properties")).unwrap();
    assert_eq!(written, basic_entries(Some(GAME)));
    // Since 26.3 the game has the whitelist on by itself.
    assert!(String::from_utf8_lossy(&written).contains("white-list=true\r\n"));
}

#[tokio::test]
async fn init_writes_no_copy_over_a_short_list() {
    let world = World::new(Some(&[&listing(73)])).await;
    // The server itself leaves a few entries.
    let dir = world.server(&["write=server.properties:motd=mine"]);

    let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

    assert_eq!(source, SettingsSource::NotYet);
    let left = fs::read_to_string(dir.join("server.properties")).unwrap();
    assert_eq!(left, "motd=mine");
    assert!(world.asked.lock().unwrap().is_empty());

    // They come while the copy runs, which writes to the server's folder here.
    let meanwhile = "write=../../../../server/server.properties:motd=late";
    let world = World::new(Some(&[meanwhile, &listing(73)])).await;
    let dir = world.server(&[]);

    let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

    assert_eq!(source, SettingsSource::NotYet);
    let left = fs::read_to_string(dir.join("server.properties")).unwrap();
    assert_eq!(left, "motd=late");
}

#[tokio::test]
async fn init_logs_the_kind_of_a_failure_and_no_path_or_output() {
    let world = World::new(None).await;
    let dir = world.server(&["say=SECRET-OUTPUT", "exit=1"]);
    let (log, guard) = capture();

    let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

    drop(guard);
    assert_eq!(source, SettingsSource::NotYet);
    assert_eq!(entries(&dir), 8);
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("WARN"), "{log}");
    assert!(log.contains("offline"), "{log}");
    assert!(!log.contains("SECRET-OUTPUT"), "{log}");
    let folder = world.dir.path().file_name().unwrap().to_str().unwrap();
    assert!(!log.contains(folder), "{log}");
}

#[tokio::test]
async fn init_that_cannot_start_java_ends_in_not_yet() {
    let mut world = World::new(Some(&[&listing(73)])).await;
    world.java.exe = world.outside("no").join("java.exe");
    let dir = world.server(&[]);

    let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

    assert_eq!(source, SettingsSource::NotYet);
    assert_eq!(world.scratch(), [""; 0]);
}

#[tokio::test]
async fn init_that_cannot_download_vanilla_leaves_nothing_behind() {
    let world = World::new(Some(&[&listing(73)])).await;
    world.server.reset().await;
    let dir = world.server(&[]);

    let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

    assert_eq!(source, SettingsSource::NotYet);
    assert_eq!(world.scratch(), [""; 0]);
}

#[tokio::test]
async fn init_reports_a_full_disk() {
    let world = World::new(Some(&[&listing(73)])).await;
    let dir = world.server(&["disk-full", "exit=1"]);

    let result = world.list(&dir, &config(ServerKind::Forge)).await;

    assert!(matches!(result, Err(Error::DiskFull { .. })), "{result:?}");

    // Also with the whole list written: something else did not fit.
    fs::remove_file(dir.join("server.jar")).unwrap();
    fs::remove_file(dir.join("server.properties")).ok();
    put(&dir, "server.jar", format!("{}\ndisk-full", listing(73)));
    let result = world.list(&dir, &config(ServerKind::Paper)).await;
    assert!(matches!(result, Err(Error::DiskFull { .. })), "{result:?}");

    // Also from the copy, and in an install, which then leaves nothing.
    let world = World::new(Some(&["disk-full", "exit=1"])).await;
    let (result, _) = world.install(request(), Method::RunJar, &[]).await;
    assert!(matches!(result, Err(Error::DiskFull { .. })), "{result:?}");
    assert_eq!(world.scratch(), [""; 0]);
    // The folder for servers was made for this one and is gone again.
    assert!(!world.paths.servers.exists());
}

#[tokio::test]
async fn init_times_out() {
    for limits in limits_to_try() {
        let held = tempfile::tempdir().unwrap();
        let held = held.path().join("held");
        let child = format!("child={}", held.display());
        let world = World::with_limits(None, limits).await;
        let dir = world.server(&["write=begun", &child, "wait"]);

        let source = world.list(&dir, &config(ServerKind::Forge)).await.unwrap();

        assert_eq!(source, SettingsSource::NotYet);
        if !held.exists() {
            continue;
        }
        // What the run started is gone too.
        assert!(!is_held(&held));
        // Nothing is removed from a folder that is not being installed to.
        assert!(dir.join("begun").exists());
        return;
    }
    panic!("{TOO_BUSY}");
}

#[tokio::test]
async fn init_gives_each_kind_its_time() {
    let limits = InitLimits {
        usual: Duration::from_millis(200),
        first_run: Duration::from_secs(60),
    };
    let world = World::with_limits(None, limits).await;
    let dir = world.server(&["sleep=1500", &listing(10)]);
    use ServerKind::*;
    for kind in [Vanilla, Forge, NeoForge, Quilt, Spigot] {
        let source = world.list(&dir, &config(kind)).await.unwrap();
        assert_eq!(source, SettingsSource::NotYet, "{kind:?}");
        fs::remove_file(dir.join("server.properties")).unwrap();
    }
    for kind in [Fabric, Paper, Purpur, Arclight] {
        let source = world.list(&dir, &config(kind)).await.unwrap();
        assert_eq!(source, SettingsSource::Own, "{kind:?}");
        fs::remove_file(dir.join("server.properties")).unwrap();
    }
}

#[tokio::test]
async fn init_is_cancelled() {
    let held = tempfile::tempdir().unwrap();
    let held = held.path().join("held");
    let child = format!("child={}", held.display());
    // Once in the server's own run and once in the Vanilla copy.
    for copy in [false, true] {
        let hang: &[&str] = &[&child, "wait"];
        let world = World::new(Some(if copy { hang } else { &[] })).await;
        let dir = world.server(if copy { &[] } else { hang });
        let cancel = CancellationToken::new();
        let server = config(ServerKind::Forge);
        let listing = init_settings(&world.ctx, &dir, &server, &world.java, &cancel);
        let stop = async {
            until(|| held.exists() && is_held(&held)).await;
            cancel.cancel();
        };

        let (result, ()) = tokio::join!(listing, stop);

        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(!is_held(&held), "the process it started is gone too");
        assert_eq!(world.scratch(), [""; 0]);
        assert!(!dir.join("server.properties").exists());
        fs::remove_file(&held).unwrap();

        // One that was cancelled before runs nothing.
        let result = init_settings(&world.ctx, &dir, &server, &world.java, &cancel).await;
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(!held.exists());
    }
}

#[tokio::test]
async fn init_during_an_install_comes_before_the_eula() {
    let outside = tempfile::tempdir().unwrap();
    let found = outside.path().join("found");
    let ls = format!("ls={}", found.display());
    let world = World::new(None).await;

    let (result, progress) = world
        .install(request(), Method::RunJar, &[&ls, &listing(73)])
        .await;

    let server = result.unwrap();
    assert!(!fs::read_to_string(&found).unwrap().contains("eula.txt"));
    assert_eq!(entries(&server.dir), 73);
    assert!(server.config.settings_ready);
    let saved = fs::read(server.dir.join("server.json")).unwrap();
    let saved: ServerConfig = serde_json::from_slice(&saved).unwrap();
    assert!(saved.settings_ready);
    assert!(progress.contains(&Progress::Step(Step::Settings)));
    assert!(world.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn init_gives_up_quietly() {
    let world = World::new(Some(&["write=server.properties:"])).await;
    let mut req = request();
    req.kind = ServerKind::Forge;

    let (result, _) = world
        .install(req, Method::RunJar, &["write=server.properties:"])
        .await;

    let server = result.unwrap();
    assert!(!server.config.settings_ready);
    assert_eq!(entries(&server.dir), 8);
    assert_eq!(
        fs::read_to_string(server.dir.join("eula.txt")).unwrap(),
        "eula=true\n"
    );
    assert_eq!(world.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn init_install_removes_what_a_cut_off_run_began() {
    let list = listing(73);
    let run = ["write=half.jar", "write=libraries/a/b.jar", &list];

    let (_world, result) = install_cut_off(&[], &run).await;

    let server = result.unwrap();
    assert_eq!(
        names(&server.dir),
        ["eula.txt", "run.jar", "server.json", "server.properties"]
    );
    assert_eq!(entries(&server.dir), 8);
    assert!(!server.config.settings_ready);
}

#[tokio::test]
async fn init_install_keeps_what_a_finished_run_made() {
    let world = World::new(None).await;

    let (result, _) = world
        .install(request(), Method::RunJar, &["write=libraries/a.jar"])
        .await;

    assert!(result.unwrap().dir.join("libraries/a.jar").exists());
}

#[tokio::test]
async fn init_runs_with_the_java_of_the_server_and_not_the_one_that_builds() {
    let outside = tempfile::tempdir().unwrap();
    let used = outside.path().join("exe");
    let world = World::new(None).await;
    let jdk = world.paths.java.join("adoptium-25-jdk/bin/java.exe");
    fs::create_dir_all(jdk.parent().unwrap()).unwrap();
    fs::copy(fake_tool(), jdk).unwrap();
    let mut req = request();
    req.kind = ServerKind::Spigot;
    let method = Method::BuildTools {
        rev: GAME.to_string(),
        sha256: None,
    };
    let built = format!("result=spigot-{GAME}.jar:exe={}", used.display());

    let (result, _) = world.install(req, method, &[&built]).await;

    result.unwrap();
    let used = fs::read_to_string(used).unwrap();
    assert!(used.contains("mojang-25-jre"), "{used}");
}

fn icacls(path: &Path, args: &[&str]) {
    let done = Command::new("icacls")
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

/// Makes the file of a run that goes on one that cannot be removed. The folder
/// it is in can still be moved. `false` while there is none.
fn deny_removal(installing: &Path) -> bool {
    for folder in fs::read_dir(installing).into_iter().flatten().flatten() {
        let libraries = folder.path().join("libraries");
        let file = libraries.join("stuck.jar");
        if file.exists() {
            icacls(&file, &["/deny", &format!("{EVERYONE}:(D)")]);
            icacls(&libraries, &["/deny", &format!("{EVERYONE}:(DC)")]);
            return true;
        }
    }
    false
}

/// By the id that every Windows knows.
const EVERYONE: &str = "*S-1-1-0";

#[tokio::test]
async fn init_install_fails_when_what_a_cut_off_run_began_cannot_be_removed() {
    for limits in limits_to_try() {
        let world = World::with_limits(None, limits).await;
        let installing = world.paths.servers.join(".installing");
        let orders = ["write=libraries/stuck.jar:half", "wait"];
        let install = world.install(request(), Method::RunJar, &orders);
        tokio::pin!(install);
        let mut denied = false;

        let (result, _) = loop {
            tokio::select! {
                done = &mut install => break done,
                () = tokio::time::sleep(Duration::from_millis(5)), if !denied => {
                    denied = deny_removal(&installing);
                }
            }
        };

        // Given back, so that the folder of the test can be removed.
        let left = fs::read_dir(&installing).into_iter().flatten().flatten();
        let published = [world.paths.servers.join("a")];
        for folder in left.map(|folder| folder.path()).chain(published) {
            let libraries = folder.join("libraries");
            if denied && libraries.exists() {
                icacls(&libraries, &["/remove:d", EVERYONE]);
                icacls(&libraries.join("stuck.jar"), &["/remove:d", EVERYONE]);
            }
        }
        if !denied {
            continue;
        }
        assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
        assert!(world.ctx.store.servers().is_empty());
        assert!(!world.paths.servers.join("a").exists());
        return;
    }
    panic!("{TOO_BUSY}");
}

#[test]
fn init_leaves_the_folder_of_the_copy_to_the_thread_that_fills_it() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let body = listing(73);
        let world = World::new(Some(&[&body])).await;
        let dir = world.server(&[]);
        // Straight to the copy.
        put(&dir, "eula.txt", "eula=true\n");
        put(&dir, "libraries/net/minecraft/server/a.jar", &body);
        // The one thread for blocking work is taken, so that copying waits.
        let (release, released) = std::sync::mpsc::channel::<()>();
        let blocker =
            tokio::task::spawn_blocking(move || released.recv_timeout(Duration::from_secs(60)));
        let cancel = CancellationToken::new();
        let server = config(ServerKind::Forge);
        let listing = init_settings(&world.ctx, &dir, &server, &world.java, &cancel);
        let stop = async {
            until(|| !world.scratch().is_empty()).await;
            cancel.cancel();
        };

        let (result, ()) = tokio::join!(listing, stop);

        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert_eq!(world.scratch().len(), 1, "the copy is still to be made");
        release.send(()).unwrap();
        blocker.await.unwrap().unwrap();
        until(|| world.scratch().is_empty()).await;
    });
}

fn junction(link: &Path, to: &Path) {
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([link, to])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[test]
fn init_folders_left_in_tmp_are_removed_at_the_start() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
    let tmp = &paths.tmp;
    let outside = root.path().join("outside");
    put(&outside, "precious", "1");
    let left = tmp.join("settings-0b4f9a1e-1111-4222-8333-944445555666");
    put(&left, "server.jar", "1");
    junction(&left.join("linked"), &outside);
    let others = [
        "settings-mine",
        "other",
        "settings-0b4f9a1e111142228333944445555666",
    ];
    for name in others {
        put(tmp, &format!("{name}/x"), "1");
    }
    let file = "settings-1b4f9a1e-1111-4222-8333-944445555666";
    put(tmp, file, "1");
    let link = "settings-2b4f9a1e-1111-4222-8333-944445555666";
    junction(&tmp.join(link), &outside);
    // The record of installs being damaged is nothing to these folders.
    put(&paths.state, "installing.json", "{");

    clean_leftovers(&paths);

    let mut expected: Vec<&str> = others.to_vec();
    expected.extend([file, link]);
    expected.sort();
    assert_eq!(names(tmp), expected);
    assert_eq!(names(&outside), ["precious"]);
}

/// Installs with an installer that does what `installer` says and leaves a
/// server whose run, which does what `run` says, has to be ended.
async fn install_cut_off(installer: &[&str], run: &[&str]) -> (World, Result<Server>) {
    for limits in limits_to_try() {
        let world = World::with_limits(None, limits).await;
        let started = world.outside("started");
        let mut run: Vec<String> = run.iter().map(|order| order.replace('|', "¦")).collect();
        run.push(format!("args={}", started.display()));
        run.push("wait".to_string());
        let server = format!("write=run.jar:{}", run.join("|"));
        let mut orders = installer.to_vec();
        orders.push(&server);
        let method = Method::Installer {
            args: Vec::new(),
            launch: LaunchDetect::Jar("run.jar".to_string()),
        };

        let (result, _) = world.install(request(), method, &orders).await;

        if started.exists() {
            return (world, result);
        }
    }
    panic!("{TOO_BUSY}");
}

#[tokio::test]
async fn init_install_removes_what_a_cut_off_run_began_in_a_folder_that_was_there() {
    let installer = ["write=libraries/net/made.jar:whole"];
    let run = [
        "write=libraries/net/half.jar:ha",
        "write=libraries/half.jar:ha",
        "write=libraries/new/deeper/half.jar:ha",
    ];

    let (_world, result) = install_cut_off(&installer, &run).await;

    let dir = result.unwrap().dir;
    assert_eq!(names(&dir.join("libraries")), ["net"]);
    assert_eq!(names(&dir.join("libraries/net")), ["made.jar"]);
    let made = fs::read_to_string(dir.join("libraries/net/made.jar")).unwrap();
    assert_eq!(made, "whole");
}

#[tokio::test]
async fn init_install_removes_a_list_that_a_cut_off_run_wrote_over() {
    let installer = ["write=server.properties:#Minecraft server properties"];
    let list = listing(73);

    let (_world, result) = install_cut_off(&installer, &[&list]).await;

    let server = result.unwrap();
    assert!(!server.config.settings_ready);
    // Neither the half-made list nor the server's own: the basic entries.
    let written = fs::read(server.dir.join("server.properties")).unwrap();
    assert_eq!(written, basic_entries(Some(&server.config.game)));
}

#[tokio::test]
async fn init_install_fails_when_a_cut_off_run_changed_what_was_there() {
    let installer = ["write=libraries/net/made.jar:whole"];
    // The same size, shorter and gone.
    for change in [
        "write=libraries/net/made.jar:other",
        "write=libraries/net/made.jar:wh",
        "remove=libraries/net/made.jar",
    ] {
        let (world, result) = install_cut_off(&installer, &[change]).await;

        assert!(
            matches!(&result, Err(Error::Changed { name }) if name == "libraries/net/made.jar"),
            "{change}: {result:?}"
        );
        assert!(world.ctx.store.servers().is_empty());
        assert!(!world.paths.servers.exists(), "{change}");
    }
}
