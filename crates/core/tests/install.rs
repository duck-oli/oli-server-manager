//! Installing servers, with a provider and a publisher made up here. In place of
//! Java runs `examples/fake_tool.rs`: no installer and no server is ever started.

use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use mcsm_core::catalog::Catalog;
use mcsm_core::config;
use mcsm_core::cores::Cores;
use mcsm_core::http::{Artifact, Fetch, Hash, Http};
use mcsm_core::import::{ImportRequest, Seen, import};
use mcsm_core::install::{
    InstallRequest, InstallWarning, Log4jFix, Progress, Step, build_dir, clean_leftovers,
    detect_launch, install_with, log4j_fix, may_have_log4j_hole,
};
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::{JobState, JobView, Jobs, Ring, overall};
use mcsm_core::model::{JavaChoice, JavaVendor, LaunchSpec, Server, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::places::{self, Kind};
use mcsm_core::plans::{PlanStore, Plans};
use mcsm_core::provider::{
    Build, Channel, GameVersion, InstallPlan, LaunchDetect, Method, Provider,
};
use mcsm_core::store::{Listed, Store};
use mcsm_core::{CoreCtx, Error, Result};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

#[path = "fake/stand_in.rs"]
mod stand_in;
use stand_in::stand_in;

const GAME: &str = "26.4.1";

/// The built `fake_tool`. It is built here, because `cargo test --test install`
/// builds no examples.
fn fake_tool() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let exe = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fake_tool.exe");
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

fn sha256(body: &[u8]) -> Hash {
    Hash::Sha256(
        Sha256::digest(body)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

/// A publisher that cannot be reached, so that no test asks Mojang for the
/// server it would list the settings with.
struct Unreachable;

#[async_trait]
impl Provider for Unreachable {
    async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
        Err(Error::Offline)
    }

    async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
        Err(Error::Offline)
    }

    async fn plan(&self, _: &dyn Fetch, _: &str, _: &str) -> Result<InstallPlan> {
        Err(Error::Offline)
    }
}

/// Offers one build, with the plan it was given.
#[derive(Clone)]
struct Fake {
    plan: InstallPlan,
    builds: Vec<Build>,
    asked: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl Provider for Fake {
    async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
        unreachable!("installing asks for no versions")
    }

    async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
        Ok(self.builds.clone())
    }

    async fn plan(&self, _: &dyn Fetch, _: &str, build: &str) -> Result<InstallPlan> {
        self.asked.lock().unwrap().push(build.to_string());
        Ok(self.plan.clone())
    }
}

fn build(id: &str, channel: Channel) -> Build {
    Build {
        id: id.to_string(),
        channel,
        recommended: false,
    }
}

struct World {
    server: MockServer,
    ctx: CoreCtx,
    paths: Paths,
    dir: TempDir,
}

impl World {
    async fn new() -> World {
        World::with(|paths, _| paths.clone()).await
    }

    /// With the paths that `chosen` makes of the usual ones and a folder for it.
    async fn with(chosen: impl FnOnce(&Paths, &Path) -> Paths) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let paths = chosen(&paths, dir.path());
        let server = MockServer::start().await;
        let http = Arc::new(
            Http::new(&paths)
                .unwrap()
                .with_retry_delays([Duration::ZERO; 3]),
        );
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
            jobs: Arc::new(Jobs::new().with_providers(|_, _| Box::new(Unreachable))),
            layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: Cores::open(&paths),
            reach: mcsm_core::reach::Reach::open(&paths),
            http,
        };
        let world = World {
            server,
            ctx,
            paths,
            dir,
        };
        world.java("mojang-25-jre");
        world
    }

    /// Puts the fake tool where an installed Java would be.
    fn java(&self, folder: &str) {
        let exe = self.paths.java.join(folder).join("bin").join("java.exe");
        stand_in(&exe, &std::fs::read(fake_tool()).unwrap());
    }

    async fn serve(&self, at: &str, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(response)
            .mount(&self.server)
            .await;
    }

    /// A provider whose file has this name and content.
    async fn provider(&self, name: &str, body: &[u8], how: Method) -> Fake {
        let at = format!("/{}/{name}", self.requests().await);
        // Served under a path of its own, so that one world can have several.
        let at = format!("{at}-{}", hex_of(body));
        self.serve(
            &at,
            ResponseTemplate::new(200).set_body_bytes(body.to_vec()),
        )
        .await;
        Fake {
            plan: InstallPlan {
                java_major: 25,
                artifact: Artifact {
                    url: format!("{}{at}", self.server.uri()),
                    file_name: name.to_string(),
                    hash: Some(sha256(body)),
                    size: Some(body.len() as u64),
                },
                method: how,
            },
            builds: vec![build("7", Channel::Stable)],
            asked: Arc::default(),
        }
    }

    async fn jar(&self) -> Fake {
        self.provider("server.jar", b"a server", Method::RunJar)
            .await
    }

    /// An installer that is told these orders and leaves `run.jar`.
    async fn installer(&self, orders: &[&str]) -> Fake {
        let args = ["write=run.jar:made"]
            .iter()
            .chain(orders)
            .map(|order| order.to_string())
            .collect();
        let how = Method::Installer {
            args,
            launch: LaunchDetect::Jar("run.jar".to_string()),
        };
        self.provider("setup.jar", b"", how).await
    }

    /// BuildTools that does what the lines of `orders` say.
    async fn build_tools(&self, orders: &str, sha256: Option<String>) -> Fake {
        let how = Method::BuildTools {
            rev: GAME.to_string(),
            sha256,
        };
        let mut fake = self
            .provider("BuildTools.jar", orders.as_bytes(), how)
            .await;
        fake.plan.artifact.hash = None;
        self.java("adoptium-25-jdk");
        fake
    }

    async fn requests(&self) -> usize {
        self.server.received_requests().await.unwrap().len()
    }

    async fn install(&self, p: &Fake, req: InstallRequest) -> (Result<Server>, Vec<Progress>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let result = install_with(&self.ctx, p, req, tx, CancellationToken::new()).await;
        (result, all(rx))
    }

    /// Fails unless an install that did not succeed left nothing in `parent`.
    fn assert_nothing_in(&self, parent: &Path) {
        assert_eq!(names(parent), [""; 0]);
        assert!(self.installing().is_empty());
        assert_eq!(self.ctx.store.servers(), []);
    }

    /// The folders the state file says are being installed to.
    fn installing(&self) -> Vec<serde_json::Value> {
        match std::fs::read(self.paths.state.join("installing.json")) {
            Ok(body) => serde_json::from_slice(&body).unwrap(),
            Err(_) => Vec::new(),
        }
    }

    fn outside(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

fn hex_of(body: &[u8]) -> String {
    match sha256(body) {
        Hash::Sha256(hex) => hex[..8].to_string(),
        _ => unreachable!(),
    }
}

fn request(name: &str) -> InstallRequest {
    InstallRequest {
        name: name.to_string(),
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

fn all(mut rx: mpsc::UnboundedReceiver<Progress>) -> Vec<Progress> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

fn warnings(progress: &[Progress]) -> Vec<InstallWarning> {
    progress
        .iter()
        .filter_map(|p| match p {
            Progress::Warning(warning) => Some(*warning),
            _ => None,
        })
        .collect()
}

fn logs(progress: &[Progress]) -> Vec<&str> {
    progress
        .iter()
        .filter_map(|p| match p {
            Progress::Log(line) => Some(line.as_str()),
            _ => None,
        })
        .collect()
}

/// What lies in a folder, sorted. Nothing if there is no such folder.
fn names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

async fn until(mut done: impl FnMut() -> bool) {
    for _ in 0..4000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("waited in vain");
}

/// Whether some process keeps the file open for itself.
fn is_held(path: &Path) -> bool {
    let open = std::fs::OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(path);
    open.is_err()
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
fn log4j_fix_by_version() {
    // The app's own names, which no server and no user has.
    let name = |g| match log4j_fix(ServerKind::Vanilla, g) {
        Some(Log4jFix::ConfigFile { name, .. }) => name,
        other => panic!("{g}: {other:?}"),
    };
    for g in ["1.7", "1.7.10", "1.8.9", "1.11.2", "1.9-pre4", "13w36a"] {
        assert_eq!(name(g), "oli-log4j2-1.7.xml", "{g}");
    }
    for g in ["1.12", "1.12.2", "1.16.5", "1.14.2 Pre-Release 4", "20w14a"] {
        assert_eq!(name(g), "oli-log4j2-1.12.xml", "{g}");
    }
    for g in ["1.17", "1.17.1", "1.18", "1.18-rc1", "21w40a"] {
        let fix = log4j_fix(ServerKind::Vanilla, g);
        assert!(matches!(fix, Some(Log4jFix::Flag)), "{g}");
    }
    for g in [
        "1.6.4", "1.18.1", "1.20.1", "26.4.1", "22w11a", "13w24a", "11w47a", "12w50a",
    ] {
        assert!(log4j_fix(ServerKind::Vanilla, g).is_none(), "{g}");
    }
    // Forge runs Mojang's server as it is, and brings a mended Log4j from 1.12 on.
    for g in ["1.7.10", "1.8.9", "1.11.2"] {
        let fix = log4j_fix(ServerKind::Forge, g);
        assert_eq!(fix, log4j_fix(ServerKind::Vanilla, g), "{g}");
    }
    for g in [
        "1.6.4", "1.12", "1.12.2", "1.16.5", "1.17.1", "1.18", "1.20.1",
    ] {
        assert!(log4j_fix(ServerKind::Forge, g).is_none(), "{g}");
    }
    for kind in [ServerKind::Paper, ServerKind::Fabric, ServerKind::Arclight] {
        for g in ["1.8.9", "1.12.2"] {
            assert!(log4j_fix(kind, g).is_none(), "{kind:?} {g}");
        }
    }
}

#[test]
fn which_servers_may_have_the_hole_in_log4j() {
    let old = ["1.7", "1.7.10", "1.8.9", "1.11.2"];
    let later = ["1.12", "1.12.2", "1.16.5", "1.17.1", "1.18", "1.18-rc1"];
    let safe = ["1.6.4", "1.18.1", "1.20.1", "26.4.1", "mine", ""];
    let kinds = [
        ServerKind::Paper,
        ServerKind::Purpur,
        ServerKind::Spigot,
        ServerKind::Fabric,
        ServerKind::Quilt,
        ServerKind::Arclight,
    ];
    for kind in kinds {
        for g in old.iter().chain(&later) {
            assert!(may_have_log4j_hole(kind, g), "{kind:?} {g}");
        }
        for g in safe {
            assert!(!may_have_log4j_hole(kind, g), "{kind:?} {g}");
        }
    }
    // The app closes it itself.
    for g in old.iter().chain(&safe) {
        assert!(!may_have_log4j_hole(ServerKind::Forge, g), "{g}");
    }
    for g in later {
        assert!(may_have_log4j_hole(ServerKind::Forge, g), "{g}");
    }
    for g in old.iter().chain(&later).chain(&safe) {
        assert!(!may_have_log4j_hole(ServerKind::Vanilla, g), "{g}");
    }
}

fn folder(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    dir
}

#[test]
fn forge_like_launch_reads_run_bat() {
    let expected = LaunchSpec::ArgFiles {
        files: vec![
            "user_jvm_args.txt".into(),
            "libraries/net/neoforged/neoforge/26.4.1.5-beta/win_args.txt".into(),
        ],
    };
    // real last command of NeoForge 26.4.1.5-beta's run.bat
    let last = "java @user_jvm_args.txt @libraries/net/neoforged/neoforge/26.4.1.5-beta/win_args.txt %*\r\npause\r\n";
    for start in [
        "@echo off\r\n",
        // Newer Forge checks the Java first.
        "REM java @old.txt\r\njava -jar forge-shim.jar --onlyCheckJava || exit /b 1\r\n",
    ] {
        let dir = folder(&[("run.bat", &format!("{start}{last}"))]);
        let launch = detect_launch(dir.path(), &LaunchDetect::ForgeLike).unwrap();
        assert_eq!(launch, expected);
    }
}

#[test]
fn old_forge_uses_its_jar() {
    let dir = folder(&[
        ("forge-1.12.2-14.23.5.2864-installer.jar", ""),
        ("forge-1.12.2-14.23.5.2864.jar", ""),
        ("minecraft_server.1.12.2.jar", ""),
    ]);
    let launch = detect_launch(dir.path(), &LaunchDetect::ForgeLike).unwrap();
    assert_eq!(
        launch,
        LaunchSpec::Jar {
            file: "forge-1.12.2-14.23.5.2864.jar".into()
        }
    );
}

#[test]
fn a_launch_stays_in_the_folder() {
    for path in [
        "../win_args.txt",
        "libraries/../../win_args.txt",
        "C:/win_args.txt",
        "/win_args.txt",
        r"\\pc\share\win_args.txt",
        "con",
    ] {
        let dir = folder(&[
            ("run.bat", &format!("java @user_jvm_args.txt @{path} %*")),
            ("forge-1.jar", ""),
        ]);
        let result = detect_launch(dir.path(), &LaunchDetect::ForgeLike);
        assert!(result.is_err(), "{path}: {result:?}");
    }
    // Nor can a link lead out.
    let outside = folder(&[("win_args.txt", "")]);
    let dir = folder(&[("run.bat", "java @linked/win_args.txt %*")]);
    junction(&dir.path().join("linked"), outside.path());
    assert!(detect_launch(dir.path(), &LaunchDetect::ForgeLike).is_err());

    let out = format!(
        "../{}/win_args.txt",
        outside.path().file_name().unwrap().to_string_lossy()
    );
    assert!(detect_launch(dir.path(), &LaunchDetect::Jar(out)).is_err());
}

#[test]
fn nothing_to_start_is_an_error() {
    let dir = folder(&[("forge-1-installer.jar", "")]);
    for how in [
        LaunchDetect::ForgeLike,
        LaunchDetect::Jar("missing.jar".to_string()),
    ] {
        let result = detect_launch(dir.path(), &how);
        assert!(matches!(result, Err(Error::NothingToStart)), "{result:?}");
    }
}

#[test]
fn build_dir_avoids_non_ascii_and_spaces() {
    let pd = Path::new("C:/ProgramData");
    let dir = |local: &str| {
        let own = Path::new(local).join("mc-server-manager/buildtools");
        build_dir(&own, pd, "26.4.1")
    };
    assert_eq!(
        dir("C:/Users/u/AppData/Local"),
        Path::new("C:/Users/u/AppData/Local/mc-server-manager/buildtools/26.4.1")
    );
    for local in [
        "C:/Users/홍길동/AppData/Local",
        "C:/Users/a b/AppData/Local",
    ] {
        assert_eq!(
            dir(local),
            Path::new("C:/ProgramData/mc-server-manager/buildtools/26.4.1")
        );
    }
}

#[tokio::test]
async fn without_the_folder_the_user_chose_nothing_is_asked_or_made() {
    let world = World::with(|paths, dir| {
        let place = dir.join("usb");
        places::change(paths, Kind::Java, &place).unwrap();
        places::open(paths).unwrap()
    })
    .await;
    let fake = world.jar().await;
    let usb = world.dir.path().join("usb");
    let away = world.dir.path().join("away");
    std::fs::rename(&usb, &away).unwrap();

    let (result, _) = world.install(&fake, request("a")).await;

    let is_away = matches!(result, Err(Error::PlaceAway(Kind::Java)));
    assert!(is_away, "{result:?}");
    assert_eq!(world.requests().await, 0);
    assert!(!usb.exists() && !world.paths.servers.exists());

    // Once it is back, all goes on without a new start of the app.
    std::fs::rename(&away, &usb).unwrap();
    world.install(&fake, request("a")).await.0.unwrap();
}

#[tokio::test]
async fn eula_must_be_accepted() {
    let world = World::new().await;
    let fake = world.jar().await;
    let mut req = request("a");
    req.eula_accepted = false;

    let (result, _) = world.install(&fake, req).await;

    assert!(matches!(result, Err(Error::EulaNotAccepted)), "{result:?}");
    assert_eq!(world.requests().await, 0);
    assert!(fake.asked.lock().unwrap().is_empty());
    assert!(!world.paths.servers.exists());
    world.assert_nothing_in(&world.paths.servers);
}

#[tokio::test]
async fn eula_file_written_when_accepted() {
    let world = World::new().await;
    let (result, _) = world.install(&world.jar().await, request("a")).await;
    let text = std::fs::read_to_string(result.unwrap().dir.join("eula.txt")).unwrap();
    assert!(text.lines().any(|line| line == "eula=true"), "{text}");
}

#[tokio::test]
async fn run_jar_server_is_complete() {
    let world = World::new().await;
    let (result, progress) = world
        .install(&world.jar().await, request("우리 서버?"))
        .await;

    let server = result.unwrap();
    assert_eq!(server.dir.file_name().unwrap(), "우리 서버_");
    assert_eq!(
        names(&server.dir),
        ["eula.txt", "server.jar", "server.json", "server.properties"]
    );
    assert_eq!(
        std::fs::read(server.dir.join("server.jar")).unwrap(),
        b"a server"
    );
    assert_eq!(names(&world.paths.servers), ["우리 서버_"]);
    assert!(world.installing().is_empty());
    let config = &server.config;
    assert_eq!((config.schema, config.name.as_str()), (1, "우리 서버?"));
    assert_eq!((config.game.as_str(), config.build.as_str()), (GAME, "7"));
    assert_eq!((config.java_major, config.memory_mb), (25, 2048));
    assert_eq!(
        config.launch,
        LaunchSpec::Jar {
            file: "server.jar".into()
        }
    );
    assert_eq!(world.ctx.store.servers(), [Listed::Ok(server.clone())]);
    let saved = std::fs::read(server.dir.join("server.json")).unwrap();
    assert_eq!(
        serde_json::from_slice::<ServerConfig>(&saved).unwrap(),
        server.config
    );

    let steps: Vec<Step> = progress
        .iter()
        .filter_map(|p| match p {
            Progress::Step(step) => Some(*step),
            _ => None,
        })
        .collect();
    assert_eq!(
        steps,
        [Step::Java, Step::Download, Step::Settings, Step::Finish]
    );
    assert_eq!(warnings(&progress), []);
}

#[tokio::test]
async fn an_installer_runs_in_the_folder_and_leaves_no_trace() {
    let world = World::new().await;
    let fake = world
        .installer(&[
            "a b & \"c\" %PATH%",
            "args=args.txt",
            "write=setup.jar.log",
            "write=installer.log",
            "ansi",
        ])
        .await;

    let (result, progress) = world.install(&fake, request("a")).await;

    let dir = result.unwrap().dir;
    assert_eq!(
        names(&dir),
        [
            "args.txt",
            "eula.txt",
            "run.jar",
            "server.json",
            "server.properties"
        ]
    );
    let args = std::fs::read_to_string(dir.join("args.txt")).unwrap();
    let mut args = args.lines();
    assert!(args.next().unwrap().contains(".installing"));
    // Every argument arrives as it is: no shell came between.
    let args: Vec<&str> = args.take(4).collect();
    assert_eq!(
        args,
        [
            "-jar",
            "setup.jar",
            "write=run.jar:made",
            "a b & \"c\" %PATH%"
        ]
    );
    assert_eq!(logs(&progress).len(), 1);
    // No full size while the installer runs.
    let setup = progress
        .iter()
        .position(|p| matches!(p, Progress::Step(Step::Setup)))
        .unwrap();
    let last_count = progress[..setup]
        .iter()
        .rfind(|p| matches!(p, Progress::Bytes { .. }));
    assert!(
        matches!(last_count, Some(Progress::Bytes { total: None, .. })),
        "{progress:?}"
    );
}

/// Forge's installer leaves a folder of some MB where temporary files go, and a
/// server that lists its settings may as well.
#[tokio::test]
async fn what_is_run_for_an_install_leaves_no_temporary_files() {
    let world = World::new().await;
    let left = format!("forge_installer-{}", uuid::Uuid::new_v4());
    let order = format!("temp={left}/a.jar:x");
    let own = format!("write=run.jar:{order}|say=run|write=seen");
    let mut fake = world.installer(&[&order]).await;
    let Method::Installer { args, .. } = &mut fake.plan.method else {
        unreachable!()
    };
    args[0] = own;

    let (result, progress) = world.install(&fake, request("a")).await;

    let dir = result.unwrap().dir;
    let said = logs(&progress);
    let folder = said[0].strip_prefix("temporary files go to ").unwrap();
    assert!(folder.contains(".installing"), "{folder}");
    // Its own run came too, and neither shows.
    assert_eq!(
        names(&dir),
        [
            "eula.txt",
            "run.jar",
            "seen",
            "server.json",
            "server.properties"
        ]
    );
    assert!(!std::env::temp_dir().join(left).exists());
}

/// Where the folder of the install is too deep for them, they have one of the app's.
#[tokio::test]
async fn an_installer_in_a_deep_folder_leaves_no_temporary_files_either() {
    let world = World::new().await;
    let left = format!("forge_installer-{}", uuid::Uuid::new_v4());
    let fake = world.installer(&[&format!("temp={left}/a.jar:x")]).await;
    let above = world.outside("");
    let deep = 150 - above.as_os_str().len();
    let parent = above.join("d".repeat(deep));
    let request = InstallRequest {
        parent_dir: Some(parent),
        ..request("a")
    };

    let (result, progress) = world.install(&fake, request).await;

    result.unwrap();
    let said = logs(&progress);
    let folder = Path::new(said[0].strip_prefix("temporary files go to ").unwrap());
    let user = std::env::temp_dir().join(left);
    let there = user.exists();
    let _ = std::fs::remove_dir_all(user);
    assert!(!there, "in the user's folder");
    assert!(folder.starts_with(&world.paths.tmp), "{folder:?}");
    assert!(!folder.exists());

    // What a crash leaves goes at the next start.
    let old = format!("installer-{}", uuid::Uuid::new_v4());
    std::fs::create_dir_all(world.paths.tmp.join(old).join("a")).unwrap();
    clean_leftovers(&world.paths);
    assert_eq!(names(&world.paths.tmp), [""; 0]);
}

/// The orders of a tool that starts another process and then hangs.
fn hanging(file: &Path) -> [String; 2] {
    [format!("child={}", file.display()), "wait".to_string()]
}

#[tokio::test]
async fn cancel_leaves_nothing() {
    let world = World::new().await;
    let held = world.outside("held");
    let orders = hanging(&held);
    let fake = world.installer(&[&orders[0], &orders[1]]).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let installing = install_with(&world.ctx, &fake, request("a"), tx, cancel.clone());
    let stop = async {
        until(|| held.exists()).await;
        assert!(is_held(&held));
        assert_eq!(world.installing().len(), 1);
        cancel.cancel();
    };

    let (result, ()) = tokio::join!(installing, stop);

    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(!is_held(&held), "the process it started is gone too");
    world.assert_nothing_in(&world.paths.servers);
}

#[tokio::test]
async fn a_dropped_install_leaves_nothing() {
    let world = World::new().await;
    let held = world.outside("held");
    let orders = hanging(&held);
    let fake = world.installer(&[&orders[0], &orders[1]]).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    {
        let installing = install_with(
            &world.ctx,
            &fake,
            request("a"),
            tx,
            CancellationToken::new(),
        );
        tokio::select! {
            result = installing => panic!("{result:?}"),
            () = until(|| held.exists()) => {}
        }
    }
    assert!(!is_held(&held));
    // A file that is still held is waited for elsewhere.
    until(|| world.installing().is_empty()).await;
    world.assert_nothing_in(&world.paths.servers);
}

#[tokio::test]
async fn cancel_during_the_download_leaves_nothing() {
    let world = World::new().await;
    let mut fake = world.jar().await;
    world
        .serve(
            "/slow",
            ResponseTemplate::new(200).set_delay(Duration::from_secs(60)),
        )
        .await;
    fake.plan.artifact.url = format!("{}/slow", world.server.uri());
    let (tx, _rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let installing = install_with(&world.ctx, &fake, request("a"), tx, cancel.clone());
    let stop = async {
        until(|| !world.installing().is_empty()).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(installing, stop);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    world.assert_nothing_in(&world.paths.servers);
}

#[tokio::test]
async fn cleaning_up_waits_for_a_scanner() {
    let world = World::new().await;
    let fake = world
        .installer(&["write=scanned", "sleep=300", "exit=1"])
        .await;
    let parent = world.paths.servers.join(".installing");
    let scanner = async {
        let mut file = None;
        until(|| {
            let Some(dir) = names(&parent).pop() else {
                return false;
            };
            // Others may read it, but not delete it.
            file = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(parent.join(dir).join("scanned"))
                .ok();
            file.is_some()
        })
        .await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        drop(file);
    };
    let ((result, _), ()) = tokio::join!(world.install(&fake, request("a")), scanner);
    assert!(
        matches!(result, Err(Error::InstallerFailed { code: 1, .. })),
        "{result:?}"
    );
    world.assert_nothing_in(&world.paths.servers);
}

#[tokio::test]
async fn installer_failure_keeps_log() {
    let world = World::new().await;
    let fake = world.installer(&["print=100", "exit=1"]).await;

    let (result, progress) = world.install(&fake, request("a")).await;

    let Err(Error::InstallerFailed { code: 1, tail }) = &result else {
        panic!("{result:?}");
    };
    let expected: Vec<String> = (61..=100).map(|n| format!("line {n}")).collect();
    assert_eq!(*tail, expected);
    assert_eq!(logs(&progress).len(), 100);
    // The error is written to the app's log, which must not hold the output.
    assert!(!result.unwrap_err().to_string().contains("line"));
    world.assert_nothing_in(&world.paths.servers);
}

#[tokio::test]
async fn output_without_line_breaks_is_cut() {
    let world = World::new().await;
    let fake = world.installer(&["flood=20", "exit=1"]).await;
    let (result, _) = world.install(&fake, request("a")).await;
    let Err(Error::InstallerFailed { tail, .. }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(tail.len(), 1);
    assert!(tail[0].len() <= 4096, "{}", tail[0].len());
}

#[tokio::test]
async fn disk_full_during_setup_cleans_up() {
    let world = World::new().await;
    let fake = world
        .installer(&["write=libraries/a/b.jar:part", "disk-full", "exit=1"])
        .await;
    let (result, _) = world.install(&fake, request("a")).await;
    assert!(matches!(result, Err(Error::DiskFull { .. })), "{result:?}");
    world.assert_nothing_in(&world.paths.servers);
}

#[tokio::test]
async fn an_installer_that_leaves_no_server_fails() {
    let world = World::new().await;
    let mut fake = world
        .installer(&["write=run.bat:java @user_jvm_args.txt @missing.txt %*"])
        .await;
    let Method::Installer { launch, .. } = &mut fake.plan.method else {
        unreachable!()
    };
    *launch = LaunchDetect::ForgeLike;
    let (result, _) = world.install(&fake, request("a")).await;
    assert!(matches!(result, Err(Error::NothingToStart)), "{result:?}");
    world.assert_nothing_in(&world.paths.servers);
}

#[tokio::test]
async fn a_server_that_cannot_be_listed_leaves_nothing() {
    let world = World::new().await;
    // A folder in its place keeps the list from being written.
    std::fs::create_dir(world.paths.state.join("servers.json")).unwrap();
    let (result, _) = world.install(&world.jar().await, request("a")).await;
    assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
    world.assert_nothing_in(&world.paths.servers);
    assert!(!world.paths.state.join("plans").exists());
}

#[tokio::test]
async fn a_server_that_is_made_here_is_backed_up_from_the_start() {
    let world = World::new().await;
    let (result, _) = world.install(&world.jar().await, request("a")).await;
    let server = result.unwrap();
    assert_eq!(
        world.ctx.plans.get(&server.config.id).unwrap(),
        Plans::for_new_server()
    );
    assert!(!server.dir.join("plans").exists());
}

#[tokio::test]
async fn a_server_whose_plans_cannot_be_written_is_installed_all_the_same() {
    let world = World::new().await;
    std::fs::create_dir_all(&world.paths.state).unwrap();
    // A file where the folder of the records would be.
    std::fs::write(world.paths.state.join("plans"), "").unwrap();
    let (result, progress) = world.install(&world.jar().await, request("a")).await;
    let server = result.unwrap();
    assert_eq!(world.ctx.store.servers(), [Listed::Ok(server)]);
    assert_eq!(warnings(&progress), [InstallWarning::NoBackupPlan]);
}

#[tokio::test]
async fn same_name_twice() {
    let world = World::new().await;
    let fake = world.jar().await;
    let mut dirs = Vec::new();
    for name in ["참나무 마을", "참나무 마을"] {
        let (result, _) = world.install(&fake, request(name)).await;
        let server = result.unwrap();
        assert_eq!(server.config.name, name);
        dirs.push(server.dir);
    }
    assert_eq!(
        names(&world.paths.servers),
        ["참나무 마을", "참나무 마을 (2)"]
    );
    assert_eq!(dirs[1].file_name().unwrap(), "참나무 마을 (2)");
}

#[tokio::test]
async fn an_existing_folder_is_never_taken_over() {
    let world = World::new().await;
    std::fs::create_dir_all(world.paths.servers.join("a")).unwrap();
    let (result, _) = world.install(&world.jar().await, request("A")).await;
    assert_eq!(result.unwrap().dir.file_name().unwrap(), "A (2)");
    assert_eq!(names(&world.paths.servers.join("a")), [""; 0]);
}

#[tokio::test]
async fn the_default_build_is_taken_and_a_missing_one_is_an_error() {
    let world = World::new().await;
    let mut fake = world.jar().await;
    fake.builds = vec![build("9", Channel::Test), build("8", Channel::Stable)];
    let (result, _) = world.install(&fake, request("a")).await;
    assert_eq!(result.unwrap().config.build, "8");

    let mut req = request("b");
    req.build = Some("9".to_string());
    let (result, _) = world.install(&fake, req).await;
    assert_eq!(result.unwrap().config.build, "9");

    fake.builds.clear();
    let (result, _) = world.install(&fake, request("c")).await;
    assert!(matches!(result, Err(Error::NoBuild(_))), "{result:?}");
    assert_eq!(names(&world.paths.servers), ["a", "b"]);
}

#[tokio::test]
async fn a_file_without_a_checksum_is_a_warning() {
    let world = World::new().await;
    let mut fake = world.jar().await;
    fake.plan.artifact.hash = None;
    let (result, progress) = world.install(&fake, request("a")).await;
    result.unwrap();
    assert_eq!(warnings(&progress), [InstallWarning::NotVerified]);
}

#[tokio::test]
async fn a_file_name_that_leaves_the_folder_is_refused() {
    let world = World::new().await;
    let mut fake = world.jar().await;
    for name in [
        "../server.jar",
        "C:/server.jar",
        "@server.jar",
        "-server.jar",
    ] {
        fake.plan.artifact.file_name = name.to_string();
        let (result, _) = world.install(&fake, request("a")).await;
        assert!(matches!(result, Err(Error::BadAnswer { .. })), "{name}");
        world.assert_nothing_in(&world.paths.servers);
    }
}

#[tokio::test]
async fn java_of_another_vendor_is_a_warning() {
    let world = World::new().await;
    world.java("adoptium-21-jre");
    let mut fake = world.jar().await;
    fake.plan.java_major = 21;
    // Mojang cannot be asked, so the installed one stands in.
    let (result, progress) = world.install(&fake, request("a")).await;
    result.unwrap();
    assert_eq!(
        warnings(&progress),
        [InstallWarning::JavaFromOtherVendor(JavaVendor::Adoptium)]
    );
}

#[tokio::test]
async fn a_java_of_the_users_own_is_used_as_it_is() {
    let world = World::new().await;
    let own = world.outside("own.exe");
    std::fs::copy(fake_tool(), &own).unwrap();
    let mut fake = world.installer(&[]).await;
    fake.plan.java_major = 21; // not installed, and not to be downloaded
    let mut req = request("a");
    req.java = JavaChoice::Custom { path: own };
    let (result, _) = world.install(&fake, req.clone()).await;
    assert_eq!(result.unwrap().config.java, req.java);

    req.java = JavaChoice::Custom {
        path: world.outside("missing.exe"),
    };
    let (result, _) = world.install(&fake, req).await;
    assert!(result.is_err());
    assert_eq!(names(&world.paths.servers), ["a"]);
}

#[tokio::test]
async fn a_java_of_the_users_own_is_tried_before_any_download() {
    let world = World::new().await;
    java_to_download(&world).await;
    let mut fake = world.build_tools("", None).await;
    fake.plan.java_major = 21; // the JDK to build with is not installed
    let own = world.outside("own.exe");
    std::fs::write(&own, "no program").unwrap();
    let mut req = request("a");
    req.java = JavaChoice::Custom { path: own };
    let before = world.requests().await;

    let (result, _) = world.install(&fake, req).await;

    assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
    assert_eq!(world.requests().await, before);
    world.assert_nothing_in(&world.paths.servers);
}

/// The server would be listed and could not be started. The same for a core that
/// is downloaded and for one that was kept.
#[tokio::test]
async fn a_java_of_the_users_own_that_is_too_old_makes_no_server() {
    let world = World::new().await;
    let own = world.outside("own.exe");
    // It says that it is Java 25.
    std::fs::copy(fake_tool(), &own).unwrap();
    let mut fake = world.jar().await;
    let mut req = request("a");
    req.java = JavaChoice::Custom { path: own };
    let too_old = |result: Result<Server>| {
        assert!(
            matches!(result, Err(Error::JavaTooOld { has: 25, needs: 26 })),
            "{result:?}"
        );
    };

    fake.plan.java_major = 26;
    let before = world.requests().await;
    too_old(world.install(&fake, req.clone()).await.0);
    assert_eq!(world.requests().await, before, "nothing is set up");
    world.assert_nothing_in(&world.paths.servers);

    fake.plan.java_major = 25;
    let made = world.install(&fake, request("kept")).await.0.unwrap();
    fake.plan.java_major = 26;
    too_old(world.install(&fake, req).await.0);
    assert_eq!(world.ctx.store.servers(), [Listed::Ok(made)]);
}

#[tokio::test]
async fn making_a_server_asks_for_java_anew_when_the_one_there_does_not_run() {
    let world = World::new().await;
    let list = world.paths.java.join("mojang-25-jre/mcsm-files");
    std::fs::write(list, "lib/gone\n").unwrap();
    let fake = world.jar().await;

    // No publisher has it here.
    world.install(&fake, request("a")).await.0.ok();

    let asked = world.server.received_requests().await.unwrap();
    assert!(
        asked
            .iter()
            .any(|request| request.url.path() == "/all.json")
    );
}

#[tokio::test]
async fn spigot_hash_difference_is_a_warning() {
    let world = World::new().await;
    let built = format!("result=spigot-{GAME}.jar:built");
    let Hash::Sha256(right) = sha256(b"built") else {
        unreachable!()
    };
    // BuildTools itself has no checksum: what counts is the jar it built.
    for (name, sha, expected) in [
        (
            "a",
            Some("0".repeat(64)),
            vec![InstallWarning::SpigotHashDiffers],
        ),
        ("b", Some(right.to_uppercase()), vec![]),
        ("c", None, vec![InstallWarning::NotVerified]),
    ] {
        let fake = world.build_tools(&built, sha).await;
        // Each is to be built, not copied.
        world.ctx.cores.empty().unwrap();
        let (result, progress) = world.install(&fake, request(name)).await;
        let server = result.unwrap();
        assert_eq!(warnings(&progress), expected);
        let jar = format!("spigot-{GAME}.jar");
        let mut files = names(&server.dir);
        // Those after the first had a port written, which keeps the list as it was.
        files.retain(|file| file != "server.properties.bak");
        assert_eq!(
            files,
            ["eula.txt", "server.json", "server.properties", &jar]
        );
        assert_eq!(server.config.launch, LaunchSpec::Jar { file: jar });
    }
}

/// Where the BuildTools that wrote `args=<file>` ran.
fn ran_in(file: &Path) -> PathBuf {
    let text = std::fs::read_to_string(file).unwrap();
    PathBuf::from(text.lines().next().unwrap())
}

/// Where this world's Spigot is built.
fn builds_of(world: &World) -> PathBuf {
    build_dir(&world.paths.buildtools, Path::new("C:/ProgramData"), GAME)
}

#[tokio::test]
async fn two_builds_of_one_version_have_folders_of_their_own() {
    let world = World::new().await;
    let mut fakes = Vec::new();
    for name in ["one", "two"] {
        let seen = world.outside(name);
        let orders = format!(
            "args={}\nsleep=300\nresult=spigot-{GAME}.jar:built",
            seen.display()
        );
        fakes.push((world.build_tools(&orders, None).await, seen));
    }

    let ((first, _), (second, _)) = tokio::join!(
        world.install(&fakes[0].0, request("a")),
        world.install(&fakes[1].0, request("b"))
    );

    first.unwrap();
    second.unwrap();
    let ran: Vec<PathBuf> = fakes.iter().map(|(_, seen)| ran_in(seen)).collect();
    assert_ne!(ran[0], ran[1]);
    for folder in ran {
        assert_eq!(folder.parent().unwrap(), builds_of(&world));
        assert!(!folder.exists());
    }
}

#[tokio::test]
async fn the_build_folder_is_gone_after_success_failure_and_cancel() {
    let world = World::new().await;
    let seen = world.outside("seen");
    let noted = format!("args={}", seen.display());
    let gone = || {
        let folder = ran_in(&seen);
        assert_eq!(folder.parent().unwrap(), builds_of(&world));
        assert!(!folder.exists(), "{folder:?}");
        assert!(world.installing().is_empty());
    };

    let jar = format!("result=spigot-{GAME}.jar:built");
    let good = world.build_tools(&format!("{noted}\n{jar}"), None).await;
    world.install(&good, request("a")).await.0.unwrap();
    gone();
    // The next ones are to build too.
    world.ctx.cores.empty().unwrap();

    // Git makes files that cannot be changed.
    let orders = format!("{noted}\nwrite=half\nreadonly=pack\nexit=1");
    let failing = world.build_tools(&orders, None).await;
    let (result, _) = world.install(&failing, request("b")).await;
    assert!(result.is_err());
    gone();

    let held = world.outside("held");
    let [child, wait] = hanging(&held);
    let orders = format!("{noted}\n{child}\n{wait}");
    let hangs = world.build_tools(&orders, None).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let installing = install_with(&world.ctx, &hangs, request("c"), tx, cancel.clone());
    let stop = async {
        until(|| held.exists()).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(installing, stop);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    // A large one is removed while the install is over already.
    until(|| world.installing().is_empty()).await;
    gone();
}

#[tokio::test]
async fn a_strangers_folder_in_installing_is_left_alone() {
    let world = World::new().await;
    let holder = world.paths.servers.join(".installing");
    // One looks like a folder of an install.
    let strangers = ["mine", "5f4dcc3b-5aa7-465d-9861-1d8327deb882"];
    for name in strangers {
        std::fs::create_dir_all(holder.join(name).join("world")).unwrap();
    }
    let still_there = || {
        for name in strangers {
            assert!(holder.join(name).join("world").is_dir(), "{name}");
        }
    };

    // Without a record.
    clean_leftovers(&world.paths);
    still_there();

    // With one that is damaged, and one of an earlier form that names them.
    let record = world.paths.state.join("installing.json");
    let paths: Vec<PathBuf> = strangers.iter().map(|name| holder.join(name)).collect();
    for body in [b"[\"C:".to_vec(), serde_json::to_vec(&paths).unwrap()] {
        std::fs::write(&record, body).unwrap();
        clean_leftovers(&world.paths);
        still_there();
    }

    // And with one that names them, but not as they were made.
    let entries: Vec<_> = paths
        .iter()
        .map(|dir| json!({"dir": dir, "volume": 1, "number": 2, "made": 3}))
        .collect();
    std::fs::write(&record, serde_json::to_vec(&entries).unwrap()).unwrap();
    clean_leftovers(&world.paths);
    still_there();

    // An install beside them leaves them too.
    let (result, _) = world.install(&world.jar().await, request("a")).await;
    result.unwrap();
    still_there();
}

#[tokio::test]
async fn a_linked_installing_folder_is_left_alone() {
    let world = World::new().await;
    let precious = world.outside("precious");
    std::fs::create_dir_all(precious.join("world")).unwrap();
    std::fs::create_dir_all(&world.paths.servers).unwrap();
    let link = world.paths.servers.join(".installing");
    junction(&link, &precious);
    let is_link = || std::fs::symlink_metadata(&link).is_ok_and(|found| found.is_symlink());
    clean_leftovers(&world.paths);
    assert_eq!(names(&precious), ["world"]);
    assert!(is_link());
    let (result, _) = world.install(&world.jar().await, request("a")).await;
    assert!(
        matches!(result, Err(Error::FolderNotWritable(_))),
        "{result:?}"
    );
    assert_eq!(names(&precious), ["world"]);
    assert!(is_link(), "refused, and so not ours to remove");

    // Nor does an entry of the record that leads through it.
    let entry = json!({"dir": link.join("world"), "volume": 1, "number": 2, "made": 3});
    let list = serde_json::to_vec(&[entry]).unwrap();
    std::fs::write(world.paths.state.join("installing.json"), list).unwrap();
    clean_leftovers(&world.paths);
    assert!(is_link());
    assert_eq!(names(&precious), ["world"]);
}

#[tokio::test]
async fn cleaning_leaves_an_install_that_is_going_on() {
    let world = World::new().await;
    let fake = world.installer(&["write=started", "sleep=500"]).await;
    let parent = world.paths.servers.join(".installing");
    let clean = async {
        until(|| {
            names(&parent)
                .pop()
                .is_some_and(|dir| parent.join(dir).join("started").exists())
        })
        .await;
        clean_leftovers(&world.paths);
    };
    let ((result, _), ()) = tokio::join!(world.install(&fake, request("a")), clean);
    result.unwrap();
}

#[tokio::test]
async fn custom_parent_dir() {
    let world = World::new().await;
    let parent = world.outside("D").join("mc");
    let fake = world.installer(&["args=args.txt"]).await;
    let mut req = request("a");
    req.parent_dir = Some(parent.clone());
    let (result, _) = world.install(&fake, req.clone()).await;

    let dir = result.unwrap().dir;
    assert_eq!(names(&parent), ["a"]);
    let args = std::fs::read_to_string(dir.join("args.txt")).unwrap();
    let ran_in = Path::new(args.lines().next().unwrap());
    let installing = std::fs::canonicalize(&parent).unwrap().join(".installing");
    assert_eq!(
        ran_in.parent().unwrap(),
        Path::new(installing.to_str().unwrap().trim_start_matches(r"\\?\"))
    );
    assert!(!world.paths.servers.exists());

    // A file is where the folder should be.
    std::fs::write(world.outside("file"), "").unwrap();
    for bad in [world.outside("file"), world.outside("file").join("sub")] {
        req.parent_dir = Some(bad);
        let (result, _) = world.install(&fake, req.clone()).await;
        assert!(
            matches!(result, Err(Error::FolderNotWritable(_))),
            "{result:?}"
        );
    }
    assert!(world.installing().is_empty());

    // Inside another server it would go to the Recycle Bin with that one.
    let before = world.requests().await;
    req.parent_dir = Some(dir.clone());
    let (result, _) = world.install(&fake, req).await;
    assert!(matches!(result, Err(Error::Nested { .. })), "{result:?}");
    assert_eq!(world.requests().await, before);
    assert!(!dir.join(".installing").exists());
}

/// All of these are emptied by the app without asking.
#[tokio::test]
async fn no_server_is_made_in_a_folder_of_the_app() {
    let world = World::new().await;
    let fake = world.jar().await;
    let app = world.paths.state.parent().unwrap().to_path_buf();
    let link = world.outside("link");
    junction(&link, &world.paths.java);
    let around = world.outside("around");
    std::fs::create_dir(&around).unwrap();
    junction(&around.join("app"), &app);
    let upper = |path: &Path| PathBuf::from(path.to_str().unwrap().to_uppercase());
    let parents = [
        app.clone(),
        world.paths.java.clone(),
        world.paths.java.join("mojang-25-jre"),
        world.paths.cache.clone(),
        world.paths.tmp.clone(),
        world.paths.agent.join("new"),
        world.paths.state.clone(),
        world.paths.logs.clone(),
        app.join("buildtools").join(GAME),
        upper(&world.paths.java),
        world.paths.java.join("..").join("java"),
        link.clone(),
        link.join("new"),
        around.join("app").join("tmp"),
        world.paths.servers.join(".installing").join("a"),
        world.outside("D").join(".INSTALLING"),
        world.outside("D").join("x/../.installing/b"),
    ];
    let before: Vec<_> = parents.iter().map(|parent| names(parent)).collect();
    for parent in &parents {
        let mut req = request("a");
        req.parent_dir = Some(parent.clone());
        let (result, _) = world.install(&fake, req).await;
        assert!(
            matches!(result, Err(Error::OwnFolder(_))),
            "{parent:?}: {result:?}"
        );
    }
    let after: Vec<_> = parents.iter().map(|parent| names(parent)).collect();
    assert_eq!(after, before);
    assert!(!world.outside("D").exists());
    assert!(!world.paths.servers.exists());
    assert_eq!(*fake.asked.lock().unwrap(), [""; 0]);
    assert_eq!(world.ctx.store.servers(), []);
}

#[tokio::test]
async fn a_second_job_cannot_put_a_server_into_the_folder_of_the_first() {
    let world = Arc::new(World::new().await);
    let ready = world.outside("ready");
    let orders = hanging(&ready);
    let slow = world.installer(&[&orders[0], &orders[1]]).await;
    let quick = world.jar().await;
    let cancel = CancellationToken::new();
    let (tx, _rx) = mpsc::unbounded_channel();
    let first = tokio::spawn({
        let (world, cancel) = (world.clone(), cancel.clone());
        async move { install_with(&world.ctx, &slow, request("A"), tx, cancel).await }
    });
    until(|| ready.exists()).await;
    let stage = PathBuf::from(world.installing()[0]["dir"].as_str().unwrap());

    let mut req = request("B");
    req.parent_dir = Some(stage.clone());
    let (result, _) = world.install(&quick, req).await;

    assert!(matches!(result, Err(Error::OwnFolder(_))), "{result:?}");
    assert_eq!(world.ctx.store.servers(), []);
    cancel.cancel();
    assert!(matches!(first.await.unwrap(), Err(Error::Cancelled)));
    assert!(!stage.exists());
}

#[tokio::test]
async fn a_refused_parent_leaves_no_new_folders() {
    let world = World::new().await;
    let fake = world.jar().await;
    let (result, _) = world.install(&fake, request("a")).await;
    let listed = result.unwrap().dir;
    let before = names(&listed);
    let mut req = request("b");

    req.parent_dir = Some(listed.join("new").join("deeper"));
    let (result, _) = world.install(&fake, req.clone()).await;
    assert!(matches!(result, Err(Error::Nested { .. })), "{result:?}");
    assert_eq!(names(&listed), before);

    // Nor does an install that fails later.
    let mut failing = fake.clone();
    failing.plan.artifact.hash = Some(sha256(b"something else"));
    req.parent_dir = Some(world.outside("new").join("deeper"));
    let (result, _) = world.install(&failing, req).await;
    assert!(
        matches!(result, Err(Error::HashMismatch { .. })),
        "{result:?}"
    );
    assert!(!world.outside("new").exists());
}

/// A folder below `root` whose path has exactly `length` characters. It is only
/// named, not made.
fn deep(root: &Path, length: usize) -> PathBuf {
    let units = |path: &Path| path.as_os_str().encode_wide().count();
    let root = std::fs::canonicalize(root).unwrap();
    let text = root.to_str().unwrap();
    // Of a share too: with only `\\?\` gone it would be a place in the checkout.
    let mut dir = PathBuf::from(
        text.replacen(r"\\?\UNC\", r"\\", 1)
            .trim_start_matches(r"\\?\"),
    );
    while units(&dir) < length {
        let left = length - units(&dir) - 1;
        // Never one character left over, which a separator alone would take.
        let part = if left > 100 { 90 } else { left };
        dir.push("d".repeat(part));
    }
    assert_eq!(units(&dir), length);
    dir
}

#[test]
fn a_launch_is_found_where_paths_get_long() {
    let root = tempfile::tempdir().unwrap();
    let outside = folder(&[("win_args.txt", "")]);
    for length in [230, 255, 259, 265] {
        let dir = deep(root.path(), length);
        let libraries = dir.join("libraries").join("l".repeat(40));
        std::fs::create_dir_all(&libraries).unwrap();
        std::fs::write(libraries.join("win_args.txt"), "").unwrap();
        let path = format!("libraries/{}/win_args.txt", "l".repeat(40));
        std::fs::write(dir.join("run.bat"), format!("java @{path} %*")).unwrap();

        let launch = detect_launch(&dir, &LaunchDetect::ForgeLike).unwrap();
        assert_eq!(launch, LaunchSpec::ArgFiles { files: vec![path] });

        // The check for links still holds.
        if length < 240 {
            junction(&dir.join("linked"), outside.path());
            std::fs::write(dir.join("run.bat"), "java @linked/win_args.txt %*").unwrap();
            assert!(detect_launch(&dir, &LaunchDetect::ForgeLike).is_err());
        }
    }
}

#[test]
fn a_refused_launch_names_where_it_came_from() {
    let dir = folder(&[("run.bat", "java @../a.txt %*")]);
    for (how, from_script) in [
        (LaunchDetect::ForgeLike, true),
        (LaunchDetect::Jar("../a.jar".to_string()), false),
    ] {
        let Err(Error::BadAnswer { url, .. }) = detect_launch(dir.path(), &how) else {
            panic!()
        };
        assert_eq!(url == "run.bat", from_script, "{url}");
    }
}

#[tokio::test]
async fn an_install_works_as_deep_as_programs_can_be_started() {
    let world = World::new().await;
    // `/.installing/<uuid>/setup.jar` adds 59 characters: 259 in all.
    let lib = format!("libraries/{}/deep.jar", "l".repeat(60));
    let mut fake = world
        .installer(&[
            "write=user_jvm_args.txt",
            &format!("write={lib}"),
            "write=libraries/win_args.txt",
            "write=run.bat:java @user_jvm_args.txt @libraries/win_args.txt %*",
        ])
        .await;
    let Method::Installer { launch, .. } = &mut fake.plan.method else {
        unreachable!()
    };
    *launch = LaunchDetect::ForgeLike;
    let mut req = request("a");
    let parent = deep(world.dir.path(), 200);
    req.parent_dir = Some(parent.clone());
    let (result, _) = world.install(&fake, req.clone()).await;
    let server = result.unwrap();
    assert!(server.dir.join(&lib).is_file());
    assert_eq!(names(&parent), ["a"]);

    // A server that is only downloaded needs no program started in the longer
    // folder it is made in.
    let jar = world.jar().await;
    let parent = deep(world.dir.path(), 240);
    req.parent_dir = Some(parent.clone());
    let (result, _) = world.install(&jar, req).await;
    let server = result.unwrap();
    assert_eq!(server.dir, parent.join("a"));
    let mut config = server.config;
    config.memory_mb = 4096;
    world.ctx.store.update(&config).unwrap();
}

#[tokio::test]
async fn a_folder_too_deep_fails_before_the_download() {
    let world = World::new().await;
    let installer = world.installer(&[]).await;
    let jar = world.jar().await;
    let before = world.requests().await;
    for (fake, length) in [(&installer, 201), (&jar, 247), (&jar, 262)] {
        let parent = deep(world.dir.path(), length);
        let mut req = request("a");
        req.parent_dir = Some(parent.clone());
        let (result, _) = world.install(fake, req).await;
        assert!(
            matches!(result, Err(Error::PathTooLong(_))),
            "{length}: {result:?}"
        );
        assert!(!parent.exists());
    }
    assert_eq!(world.requests().await, before);
    assert!(world.installing().is_empty());
}

/// Forge is started from a file far below the server's folder, which Java has to open.
#[tokio::test]
async fn a_server_that_java_could_not_open_is_not_installed() {
    let world = World::new().await;
    let version = "26.4.1-68.0.2";
    let lib = format!("libraries/net/minecraftforge/forge/{version}/win_args.txt");
    let mut fake = world
        .installer(&[
            "write=user_jvm_args.txt",
            &format!("write={lib}"),
            &format!("write=run.bat:java @user_jvm_args.txt @{lib} %*"),
        ])
        .await;
    let Method::Installer { launch, .. } = &mut fake.plan.method else {
        unreachable!()
    };
    *launch = LaunchDetect::ForgeLike;
    // With a name so long that the installer itself is not what does not fit.
    let name = "a".repeat(30);
    let longest = 259 - format!("/{name} (99)/{lib}").len();
    let mut req = request(&name);
    for (length, known) in [(longest + 1, false), (longest + 1, true), (longest, true)] {
        if known {
            // As Forge calls it: by that it can be told before anything is downloaded.
            fake.plan.artifact.file_name = format!("forge-{version}-installer.jar");
        }
        let parent = deep(world.dir.path(), length);
        req.parent_dir = Some(parent.clone());
        let before = world.requests().await;
        let (result, _) = world.install(&fake, req.clone()).await;
        if length == longest {
            assert!(result.unwrap().dir.join(&lib).is_file());
            continue;
        }
        assert!(matches!(result, Err(Error::PathTooLong(_))), "{result:?}");
        assert!(!parent.exists());
        assert_eq!(world.requests().await == before, known);
    }
}

#[tokio::test]
async fn two_installs_at_once() {
    let world = World::new().await;
    let one = world.installer(&["say=one", "sleep=200", "say=one"]).await;
    let two = world.installer(&["say=two", "sleep=200", "say=two"]).await;
    let held = world.outside("held");
    let orders = hanging(&held);
    let three = world.installer(&[&orders[0], &orders[1]]).await;
    let cancel = CancellationToken::new();
    let (tx, _rx) = mpsc::unbounded_channel();
    let cancelled = install_with(&world.ctx, &three, request("a"), tx, cancel.clone());
    let stop = async {
        until(|| held.exists()).await;
        cancel.cancel();
    };

    let ((first, first_progress), (second, second_progress), third, ()) = tokio::join!(
        world.install(&one, request("a")),
        world.install(&two, request("a")),
        cancelled,
        stop
    );

    assert_ne!(first.unwrap().dir, second.unwrap().dir);
    assert!(matches!(third, Err(Error::Cancelled)), "{third:?}");
    assert_eq!(logs(&first_progress), ["one", "one"]);
    assert_eq!(logs(&second_progress), ["two", "two"]);
    assert_eq!(names(&world.paths.servers), ["a", "a (2)"]);
    assert!(world.installing().is_empty());
}

/// A Java of Adoptium's to download, several network reads large.
async fn java_to_download(world: &World) -> u64 {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("jdk/bin/java.exe", stored).unwrap();
    zip.write_all(&vec![7; 1 << 20]).unwrap();
    let zip = zip.finish().unwrap().into_inner();
    let Hash::Sha256(checksum) = sha256(&zip) else {
        unreachable!()
    };
    let answer = json!([{"binary": {"package": {
        "name": "jre.zip",
        "link": format!("{}/jre.zip", world.server.uri()),
        "checksum": checksum,
        "size": zip.len(),
    }}}]);
    world
        .serve(
            "/adoptium/v3/assets/latest/21/hotspot",
            ResponseTemplate::new(200).set_body_json(answer),
        )
        .await;
    let size = zip.len() as u64;
    world
        .serve("/jre.zip", ResponseTemplate::new(200).set_body_bytes(zip))
        .await;
    size
}

/// A download of Java 21 and then of a server of `size` bytes.
async fn java_then_server(world: &World, size: usize) -> (Fake, InstallRequest, u64) {
    let java = java_to_download(world).await;
    let mut fake = world
        .provider("server.jar", &vec![1; size], Method::RunJar)
        .await;
    fake.plan.java_major = 21;
    let mut req = request("a");
    req.java = JavaChoice::Vendor(JavaVendor::Adoptium);
    (fake, req, java + size as u64)
}

#[tokio::test]
async fn progress_counts_java_and_the_server_together() {
    let world = World::new().await;
    let (fake, req, total) = java_then_server(&world, 500_000).await;
    let (result, progress) = world.install(&fake, req).await;
    result.unwrap();
    let bytes: Vec<(u64, Option<u64>)> = progress
        .iter()
        .filter_map(|p| match p {
            Progress::Bytes { done, total } => Some((*done, *total)),
            _ => None,
        })
        .collect();
    assert!(bytes.is_sorted_by_key(|b| b.0), "{bytes:?}");
    let (last, downloads) = bytes.split_last().unwrap();
    assert_eq!(*last, (total, None), "settings have no full size");
    assert!(downloads.len() > 3, "{downloads:?}");
    assert!(
        downloads.iter().all(|b| b.1 == Some(total)),
        "{downloads:?}"
    );
    assert_eq!(downloads.last().unwrap().0, total);
}

fn job(done: u64, total: Option<u64>, state: JobState) -> JobView {
    JobView {
        id: 1,
        title: "a".to_string(),
        step: Step::Download,
        done,
        total,
        state,
        server_id: None,
        warnings: Vec::new(),
    }
}

#[test]
fn overall_ring() {
    use JobState::{Active, Cancelled, Done, Failed};
    let ended = [
        job(1, None, Done),
        job(1, None, Cancelled),
        job(1, None, Failed(Arc::new(Error::Offline))),
    ];
    assert_eq!(overall(&[]), Ring::Idle);
    assert_eq!(overall(&ended), Ring::Idle);
    let mut jobs = vec![job(50, Some(100), Active), job(0, Some(100), Active)];
    jobs.extend(ended);
    assert_eq!(overall(&jobs), Ring::Fraction(0.25));
    jobs.push(job(5, None, Active));
    assert_eq!(overall(&jobs), Ring::Unknown);
    assert_eq!(overall(&[job(0, Some(0), Active)]), Ring::Unknown);
}

/// Jobs that all install what `fake` offers.
fn jobs_of(fake: &Fake) -> Arc<Jobs> {
    let fake = fake.clone();
    Arc::new(Jobs::new().with_providers(move |_, _| Box::new(fake.clone())))
}

fn state_of(jobs: &Jobs, id: u64) -> JobState {
    let views = jobs.watch().borrow().clone();
    views.into_iter().find(|job| job.id == id).unwrap().state
}

async fn ended(jobs: &Jobs, id: u64) -> JobState {
    until(|| !matches!(state_of(jobs, id), JobState::Active)).await;
    state_of(jobs, id)
}

#[tokio::test]
async fn job_progress_never_goes_back() {
    let world = World::new().await;
    let (mut fake, req, total) = java_then_server(&world, 500_000).await;
    // Long enough for the state after the Java to be seen.
    world
        .serve(
            "/late",
            ResponseTemplate::new(200)
                .set_body_bytes(vec![1; 500_000])
                .set_delay(Duration::from_millis(300)),
        )
        .await;
    fake.plan.artifact.url = format!("{}/late", world.server.uri());
    let jobs = jobs_of(&fake);
    let mut views = jobs.watch();
    let id = jobs.start_install(world.ctx.clone(), req);
    let mut seen = Vec::new();
    loop {
        let job = views.borrow_and_update()[0].clone();
        if let Some(total) = job.total {
            seen.push(job.done as f64 / total as f64);
        }
        if !matches!(job.state, JobState::Active) {
            assert!(matches!(job.state, JobState::Done), "{job:?}");
            let listed = world.ctx.store.servers();
            let Listed::Ok(server) = &listed[0] else {
                panic!("{listed:?}")
            };
            assert_eq!(job.server_id.as_ref(), Some(&server.config.id));
            break;
        }
        views.changed().await.unwrap();
    }
    let after_java = (total - 500_000) as f64 / total as f64;
    assert!(seen.contains(&after_java), "{seen:?}");
    assert!(seen.is_sorted(), "{seen:?}");
    assert!(matches!(ended(&jobs, id).await, JobState::Done));
}

#[tokio::test]
async fn retry_uses_the_same_request() {
    let world = World::new().await;
    // Fails as long as the file is held.
    let file = world.outside("held");
    let holder = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(&file)
        .unwrap();
    let fake = world
        .installer(&[&format!("hold={}", file.display())])
        .await;
    let jobs = jobs_of(&fake);
    let mut req = request("참나무");
    req.memory_mb = 3000;
    req.parent_dir = Some(world.outside("D"));
    let first = jobs.start_install(world.ctx.clone(), req);
    assert_eq!(jobs.retry(first), None, "it is not over yet");
    let state = ended(&jobs, first).await;
    let JobState::Failed(error) = &state else {
        panic!("{state:?}")
    };
    assert!(matches!(**error, Error::InstallerFailed { code: 7, .. }));
    drop(holder);

    let second = jobs.retry(first).unwrap();

    assert_ne!(first, second);
    assert!(matches!(ended(&jobs, second).await, JobState::Done));
    let views = jobs.watch().borrow().clone();
    assert_eq!(views.len(), 2, "the failed one stays");
    assert_eq!(views[1].title, "참나무");
    let Listed::Ok(server) = world.ctx.store.servers().remove(0) else {
        panic!()
    };
    assert_eq!(server.config.memory_mb, 3000);
    assert_eq!(names(&world.outside("D")), ["참나무"]);
    assert_eq!(jobs.retry(second), None, "it is done");
    assert_eq!(jobs.retry(99), None);

    jobs.clear_finished();
    assert!(jobs.watch().borrow().is_empty());
    assert_eq!(jobs.retry(first), None);
}

#[tokio::test]
async fn a_cancelled_job_stops_alone() {
    let world = World::new().await;
    let held = world.outside("held");
    let orders = hanging(&held);
    let hangs = world.installer(&[&orders[0], &orders[1]]).await;
    let works = world.installer(&["sleep=100"]).await;
    let jobs = Arc::new(Jobs::new().with_providers(move |kind, _| {
        Box::new(if kind == ServerKind::Forge {
            hangs.clone()
        } else {
            works.clone()
        })
    }));
    let mut req = request("a");
    req.kind = ServerKind::Forge;
    let hanging = jobs.start_install(world.ctx.clone(), req);
    until(|| held.exists()).await;
    let working = jobs.start_install(world.ctx.clone(), request("b"));
    assert_eq!(jobs.active(), 2);

    jobs.cancel(hanging);

    assert!(matches!(ended(&jobs, hanging).await, JobState::Cancelled));
    assert!(matches!(ended(&jobs, working).await, JobState::Done));
    assert_eq!(jobs.active(), 0);
    assert_eq!(names(&world.paths.servers), ["b"]);
}

#[tokio::test]
async fn jobs_that_are_dropped_stop() {
    let world = World::new().await;
    let held = world.outside("held");
    let orders = hanging(&held);
    let jobs = jobs_of(&world.installer(&[&orders[0], &orders[1]]).await);
    let mut ctx = world.ctx.clone();
    // As in the app: the context a job gets holds the jobs themselves.
    ctx.jobs = jobs.clone();
    jobs.start_install(ctx, request("a"));
    until(|| held.exists()).await;

    drop(jobs);

    until(|| !is_held(&held)).await;
    until(|| world.installing().is_empty()).await;
    world.assert_nothing_in(&world.paths.servers);
}

#[tokio::test]
async fn a_job_keeps_its_warnings() {
    let world = World::new().await;
    world.java("adoptium-21-jre");
    let mut fake = world.jar().await;
    // Mojang cannot be asked, and the file has no checksum.
    fake.plan.java_major = 21;
    fake.plan.artifact.hash = None;
    let jobs = jobs_of(&fake);
    let id = jobs.start_install(world.ctx.clone(), request("a"));
    assert!(matches!(ended(&jobs, id).await, JobState::Done));
    assert_eq!(
        jobs.watch().borrow()[0].warnings,
        [
            InstallWarning::JavaFromOtherVendor(JavaVendor::Adoptium),
            InstallWarning::NotVerified
        ]
    );
}

#[tokio::test]
async fn a_job_keeps_the_last_lines_of_its_tool() {
    let world = World::new().await;
    let long = format!("say={}", "x".repeat(5000));
    let fake = world.installer(&["print=300", &long, "exit=1"]).await;
    let jobs = jobs_of(&fake);
    let log = Log::default();
    let id = {
        let _guard = log.capture();
        let id = jobs.start_install(world.ctx.clone(), request("a"));
        assert!(matches!(ended(&jobs, id).await, JobState::Failed(_)));
        id
    };

    let output = jobs.output(id);
    assert_eq!(output.len(), 200);
    assert_eq!(output[0], "line 102");
    assert_eq!(output[198], "line 300");
    assert_eq!(output[199], "x".repeat(4096));
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(!log.contains("line 3") && !log.contains("xxx"), "{log}");

    // Every job has its own.
    let other = jobs.start_install(world.ctx.clone(), request("b"));
    assert_eq!(jobs.output(other), [""; 0]);
    ended(&jobs, other).await;
    assert_eq!(jobs.output(99), [""; 0]);
    jobs.clear_finished();
    assert_eq!(jobs.output(id), [""; 0]);
}

/// What the app would write to its log on this thread.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        let writer = self.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::set_default(subscriber)
    }
}

/// Waits, only by watching, until a job printed `line`. Returns how often the
/// watcher was woken meanwhile, and for how long it waited.
async fn watch_for(jobs: &Jobs, id: u64, line: &str) -> (u32, Duration) {
    let mut views = jobs.watch();
    let start = std::time::Instant::now();
    let mut woken = 0;
    let waiting = async {
        while jobs.output(id).last().map(String::as_str) != Some(line) {
            views.changed().await.unwrap();
            woken += 1;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .expect("never told of the line");
    (woken, start.elapsed())
}

#[tokio::test]
async fn new_lines_wake_watchers_now_and_then() {
    let world = World::new().await;
    let mut orders = vec!["say=begin", "sleep=600"];
    for _ in 0..60 {
        orders.extend(["say=more", "sleep=15"]);
    }
    // Right behind one another, and then nothing: the last one is told of too.
    orders.extend(["say=almost", "say=last", "wait"]);
    let fake = world.installer(&orders).await;
    let jobs = jobs_of(&fake);
    let id = jobs.start_install(world.ctx.clone(), request("a"));
    watch_for(&jobs, id, "begin").await;

    let (woken, took) = watch_for(&jobs, id, "last").await;

    let most = took.as_millis() / 250 + 1;
    assert!(u128::from(woken) <= most, "{woken} times in {took:?}");
    assert!(woken >= 3, "{woken} times in {took:?}");
    jobs.cancel(id);
    ended(&jobs, id).await;
}

/// The port a server's settings name.
fn port_of(server: &Server) -> String {
    let settings = config::load(&server.dir).unwrap();
    settings.get("server-port").unwrap().to_string()
}

fn set_port(server: &Server, port: &str) {
    let change = BTreeMap::from([("server-port".to_string(), port.to_string())]);
    config::save_changes(&server.dir, &change).unwrap();
}

impl World {
    async fn made(&self, p: &Fake, name: &str) -> Server {
        self.install(p, request(name)).await.0.unwrap()
    }
}

/// A server that lists these lines as its settings.
async fn listing(world: &World, lines: &[&str]) -> Fake {
    let orders = format!("write=server.properties:{}", lines.join("|"));
    world
        .provider("server.jar", orders.as_bytes(), Method::RunJar)
        .await
}

/// Enough lines to be taken for a server's own list.
const LISTED: [&str; 11] = [
    "#Minecraft server properties",
    "motd=a server",
    "server-port=25565",
    "query.port=25565",
    "max-players=20",
    "difficulty=easy",
    "gamemode=survival",
    "level-name=world",
    "online-mode=true",
    "view-distance=10",
    "pvp=true",
];

#[tokio::test]
async fn the_first_server_keeps_the_usual_port() {
    let world = World::new().await;

    let server = world.made(&world.jar().await, "a").await;

    assert_eq!(port_of(&server), "25565");
    assert!(!server.dir.join("server.properties.bak").exists());
}

#[tokio::test]
async fn a_new_server_gets_the_lowest_port_no_listed_one_has() {
    let world = World::new().await;
    let fake = world.jar().await;
    world.made(&fake, "a").await;
    set_port(&world.made(&fake, "b").await, "25567");

    assert_eq!(port_of(&world.made(&fake, "c").await), "25566");
    assert_eq!(port_of(&world.made(&fake, "d").await), "25568");
}

#[tokio::test]
async fn two_installs_at_once_get_two_ports() {
    let world = World::new().await;
    let fake = world.jar().await;

    let (first, second) = tokio::join!(world.made(&fake, "a"), world.made(&fake, "b"));

    let mut ports = [port_of(&first), port_of(&second)];
    ports.sort();
    assert_eq!(ports, ["25565", "25566"]);
}

#[tokio::test]
async fn the_rest_of_the_settings_stays_as_the_server_made_it() {
    let world = World::new().await;
    let fake = listing(&world, &LISTED).await;
    let first = world.made(&fake, "a").await;
    let made = std::fs::read_to_string(first.dir.join("server.properties")).unwrap();

    let second = world.made(&fake, "b").await;

    let written = std::fs::read_to_string(second.dir.join("server.properties")).unwrap();
    assert_eq!(
        written,
        made.replace("server-port=25565", "server-port=25566")
    );
    assert!(second.config.settings_ready);
}

#[tokio::test]
async fn a_folder_that_is_added_keeps_its_port() {
    let world = World::new().await;
    let fake = world.jar().await;
    world.made(&fake, "a").await;
    let dir = world.outside("added");
    std::fs::create_dir(&dir).unwrap();
    let mut jar = ZipWriter::new(Cursor::new(Vec::new()));
    jar.start_file("version.json", SimpleFileOptions::default())
        .unwrap();
    jar.write_all(br#"{"java_version":25}"#).unwrap();
    std::fs::write(dir.join("server.jar"), jar.finish().unwrap().into_inner()).unwrap();
    // A port of its own, which is the one the next new server would get.
    std::fs::write(dir.join("server.properties"), "server-port=25566\n").unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let add = ImportRequest {
        seen: Seen::of(&dir).unwrap(),
        dir: dir.clone(),
        name: "added".to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: GAME.to_string(),
        build: None,
        memory_mb: 2048,
        java: JavaChoice::Auto,
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        eula_accepted: true,
    };

    let added = import(&world.ctx, add, tx, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(added.dir.join("server.properties")).unwrap(),
        "server-port=25566\n"
    );
    // And the next new one passes it over.
    assert_eq!(port_of(&world.made(&fake, "b").await), "25567");
}

#[tokio::test]
async fn a_server_whose_folder_is_away_counts_with_the_usual_port() {
    let world = World::new().await;
    let fake = world.jar().await;
    let away = world.made(&fake, "a").await;
    set_port(&away, "25600");
    std::fs::rename(&away.dir, world.outside("away")).unwrap();

    assert_eq!(port_of(&world.made(&fake, "b").await), "25566");
}

/// Listed it would keep the usual port, which another server has, and could not
/// be started beside that one.
#[tokio::test]
async fn a_port_that_cannot_be_written_ends_the_install() {
    let world = World::new().await;
    let first = world.made(&world.jar().await, "a").await;
    // It leaves an empty list that cannot be changed.
    let orders = b"readonly=server.properties";
    let fake = world.provider("server.jar", orders, Method::RunJar).await;

    let (result, _) = world.install(&fake, request("b")).await;

    assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
    assert_eq!(names(&world.paths.servers), ["a"]);
    assert_eq!(world.ctx.store.servers(), [Listed::Ok(first)]);
    assert!(world.installing().is_empty());
}

// The cores that are kept

fn steps(progress: &[Progress]) -> Vec<Step> {
    progress
        .iter()
        .filter_map(|p| match p {
            Progress::Step(step) => Some(*step),
            _ => None,
        })
        .collect()
}

/// What was counted: how much was done, of how much.
fn counted(progress: &[Progress]) -> Vec<(u64, Option<u64>)> {
    progress
        .iter()
        .filter_map(|p| match p {
            Progress::Bytes { done, total } => Some((*done, *total)),
            _ => None,
        })
        .collect()
}

/// What lies in a server's folder, without what writing its port left of the
/// settings.
fn files_of(server: &Server) -> Vec<String> {
    let mut files = names(&server.dir);
    files.retain(|file| file != "server.properties.bak");
    files
}

/// The paths of the files that were noted as the core of a server.
fn noted_files(world: &World, server: &Server) -> Vec<String> {
    let file = format!("cores/{}.json", server.config.id);
    let body = std::fs::read(world.paths.state.join(file)).unwrap();
    let list: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let files = list["files"].as_array().unwrap();
    files
        .iter()
        .map(|file| file["path"].as_str().unwrap().to_string())
        .collect()
}

/// The file at `path` of the one core that is kept.
fn kept_file(world: &World, path: &str) -> PathBuf {
    let store = world.paths.cache.join("cores");
    let [core] = names(&store).try_into().expect("one core");
    store.join(core).join("files").join(path)
}

#[tokio::test]
async fn the_second_server_of_a_core_downloads_nothing() {
    let world = World::new().await;
    let fake = world.jar().await;
    world.made(&fake, "a").await;
    let before = world.requests().await;

    let (result, progress) = world.install(&fake, request("b")).await;

    let server = result.unwrap();
    assert_eq!(world.requests().await, before);
    assert_eq!(
        steps(&progress),
        [Step::Java, Step::Kept, Step::Settings, Step::Finish]
    );
    // What is not downloaded is not counted.
    let counted = counted(&progress);
    assert!(
        counted
            .iter()
            .all(|(done, total)| *done == 0 && total.unwrap_or(0) == 0),
        "{counted:?}"
    );
    assert_eq!(warnings(&progress), []);
    assert_eq!(server.config.build, "7");
    assert_eq!(server.config.java_major, 25);
    assert!(server.dir.join("eula.txt").is_file());
}

#[tokio::test]
async fn both_servers_start_the_same_files() {
    let world = World::new().await;
    let fake = world.installer(&["write=libraries/a/b.jar:library"]).await;
    let first = world.made(&fake, "a").await;

    let second = world.made(&fake, "b").await;

    assert_eq!(first.config.launch, second.config.launch);
    for file in ["run.jar", "libraries/a/b.jar"] {
        assert_eq!(
            std::fs::read(first.dir.join(file)).unwrap(),
            std::fs::read(second.dir.join(file)).unwrap(),
            "{file}"
        );
    }
    assert_eq!(files_of(&first), files_of(&second));
    for server in [&first, &second] {
        assert_eq!(
            noted_files(&world, server),
            ["libraries/a/b.jar", "run.jar"]
        );
    }
}

#[tokio::test]
async fn a_damaged_core_is_downloaded_anew() {
    let world = World::new().await;
    let fake = world.installer(&["write=libraries/a/b.jar:library"]).await;
    world.made(&fake, "a").await;
    // Read after the library, which is copied out by then.
    std::fs::write(kept_file(&world, "run.jar"), "MADE").unwrap();
    // It makes no library, so none may be in the folder.
    let fake = world.installer(&[]).await;
    let before = world.requests().await;

    let (result, progress) = world.install(&fake, request("b")).await;

    let server = result.unwrap();
    assert_eq!(world.requests().await, before + 1);
    assert_eq!(
        std::fs::read_to_string(server.dir.join("run.jar")).unwrap(),
        "made"
    );
    assert_eq!(
        files_of(&server),
        ["eula.txt", "run.jar", "server.json", "server.properties"]
    );
    // The screen does not speak of the kept core while the new one is fetched.
    assert_eq!(
        steps(&progress),
        [
            Step::Java,
            Step::Kept,
            Step::Java,
            Step::Download,
            Step::Setup,
            Step::Settings,
            Step::Finish
        ]
    );
    assert_eq!(warnings(&progress), []);
    // And the new one is kept in its place.
    let before = world.requests().await;
    world.made(&fake, "c").await;
    assert_eq!(world.requests().await, before);
}

#[tokio::test]
async fn a_new_checksum_of_the_publisher_downloads_anew() {
    let world = World::new().await;
    world.made(&world.jar().await, "a").await;
    // The same build, but another file.
    let fake = world
        .provider("server.jar", b"a newer server", Method::RunJar)
        .await;
    let before = world.requests().await;

    let server = world.made(&fake, "b").await;

    assert_eq!(world.requests().await, before + 1);
    let jar = std::fs::read(server.dir.join("server.jar")).unwrap();
    assert_eq!(jar, b"a newer server");
    world.made(&fake, "c").await;
    assert_eq!(world.requests().await, before + 1);
}

/// A publisher that says the build is not one it has.
struct Gone;

#[async_trait]
impl Provider for Gone {
    async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
        unreachable!("installing asks for no versions")
    }

    async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
        unreachable!("the build is named")
    }

    async fn plan(&self, _: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        Err(Error::UnknownBuild {
            game: game.to_string(),
            build: build.to_string(),
        })
    }
}

#[tokio::test]
async fn without_the_internet_a_kept_build_installs() {
    let world = World::new().await;
    world.made(&world.jar().await, "a").await;
    let install = async |p: &dyn Provider, name: &str, build: Option<&str>| {
        let mut req = request(name);
        req.build = build.map(str::to_string);
        let (tx, rx) = mpsc::unbounded_channel();
        let result = install_with(&world.ctx, p, req, tx, CancellationToken::new()).await;
        (result, all(rx))
    };

    let (result, progress) = install(&Unreachable, "b", Some("7")).await;

    let server = result.unwrap();
    assert_eq!(server.config.build, "7");
    assert_eq!(server.config.java_major, 25);
    let jar = std::fs::read(server.dir.join("server.jar")).unwrap();
    assert_eq!(jar, b"a server");
    assert_eq!(warnings(&progress), []);

    // Which build is the newest cannot be asked, and one that is not kept
    // cannot be had.
    for build in [None, Some("8")] {
        let (result, _) = install(&Unreachable, "c", build).await;
        assert!(matches!(result, Err(Error::Offline)), "{result:?}");
    }
    // Anything but the network that fails is told of.
    let (result, _) = install(&Gone, "c", Some("7")).await;
    assert!(
        matches!(result, Err(Error::UnknownBuild { .. })),
        "{result:?}"
    );
    assert_eq!(names(&world.paths.servers), ["a", "b"]);
}

#[tokio::test]
async fn an_install_goes_on_when_its_core_cannot_be_kept() {
    let world = World::new().await;
    // A file where the folder of the store would be.
    std::fs::create_dir_all(&world.paths.cache).unwrap();
    std::fs::write(world.paths.cache.join("cores"), "").unwrap();
    let fake = world.jar().await;

    for name in ["a", "b"] {
        let before = world.requests().await;
        let (result, progress) = world.install(&fake, request(name)).await;

        let server = result.unwrap();
        assert_eq!(world.requests().await, before + 1, "{name}");
        assert_eq!(warnings(&progress), []);
        // What the app put in is known all the same.
        assert_eq!(noted_files(&world, &server), ["server.jar"]);
    }
}

#[tokio::test]
async fn two_installs_that_take_in_one_core_at_once_keep_one() {
    let world = World::new().await;
    let fake = world.jar().await;

    let (first, second) = tokio::join!(world.made(&fake, "a"), world.made(&fake, "b"));

    assert_eq!(world.ctx.cores.totals(), (1, "a server".len() as u64));
    for server in [first, second] {
        assert_eq!(noted_files(&world, &server), ["server.jar"]);
    }
}

#[tokio::test]
async fn of_a_first_run_that_broke_off_only_what_was_there_before_it_is_kept() {
    let unpack = "write=libraries/a.jar:half";
    let list = "write=server.properties:a=1|b=1|c=1|d=1|e=1|f=1|g=1|h=1|i=1|j=1|k=1";
    let failed = format!("{unpack}\nexit=1");
    let listed_and_failed = format!("{list}\n{unpack}\nexit=1");
    for (kind, orders, kept) in [
        (ServerKind::Paper, failed.as_str(), &["server.jar"][..]),
        // Vanilla unpacks on its first run too, and so do others.
        (ServerKind::Vanilla, &failed, &["server.jar"]),
        // Its settings are its own, and the run still ended badly.
        (ServerKind::Paper, &listed_and_failed, &["server.jar"]),
        // One that ended well has unpacked all of it.
        (ServerKind::Paper, unpack, &["libraries", "server.jar"]),
    ] {
        let world = World::new().await;
        let fake = world
            .provider("server.jar", orders.as_bytes(), Method::RunJar)
            .await;
        let mut req = request("a");
        req.kind = kind;

        let (result, _) = world.install(&fake, req.clone()).await;

        let server = result.unwrap();
        // What a run that did not end with 0 unpacked may be half there: it
        // goes neither into the store nor into the server, which unpacks it
        // anew at its first start. What is in the folder is noted as its core.
        let whole = orders == unpack;
        let noted: &[&str] = match whole {
            true => &["libraries/a.jar", "server.jar"],
            false => &["server.jar"],
        };
        assert_eq!(noted_files(&world, &server), noted, "{orders}");
        assert_eq!(
            server.dir.join("libraries/a.jar").exists(),
            whole,
            "{orders}"
        );
        // The list it made is its own all the same.
        let listed = orders.contains("server.properties");
        let settings = std::fs::read_to_string(server.dir.join("server.properties"));
        assert_eq!(
            settings.unwrap_or_default().contains("a=1"),
            listed,
            "{orders}"
        );
        assert_eq!(names(&kept_file(&world, "")), kept, "{orders}");
        // The next one takes what is kept, and unpacks the rest itself.
        let before = world.requests().await;
        world.install(&fake, req).await.0.unwrap();
        assert_eq!(world.requests().await, before, "{orders}");
    }
}

#[tokio::test]
async fn a_kept_core_is_run_with_the_java_the_publisher_names_now() {
    let world = World::new().await;
    let mut fake = world.jar().await;
    world.made(&fake, "a").await;
    world.java("mojang-21-jre");
    // Set right since the core was kept.
    fake.plan.java_major = 21;
    let before = world.requests().await;

    let server = world.made(&fake, "b").await;

    assert_eq!(world.requests().await, before);
    assert_eq!(server.config.java_major, 21);
}

#[tokio::test]
async fn a_folder_that_is_added_keeps_no_core() {
    let world = World::new().await;
    let dir = world.outside("added");
    std::fs::create_dir(&dir).unwrap();
    let mut jar = ZipWriter::new(Cursor::new(Vec::new()));
    jar.start_file("version.json", SimpleFileOptions::default())
        .unwrap();
    jar.write_all(br#"{"java_version":25}"#).unwrap();
    std::fs::write(dir.join("server.jar"), jar.finish().unwrap().into_inner()).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let add = ImportRequest {
        seen: Seen::of(&dir).unwrap(),
        dir: dir.clone(),
        name: "added".to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: GAME.to_string(),
        build: Some("7".to_string()),
        memory_mb: 2048,
        java: JavaChoice::Auto,
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        eula_accepted: true,
    };

    import(&world.ctx, add, tx, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(world.ctx.cores.totals(), (0, 0));
    assert!(!world.paths.cache.join("cores").exists());
    assert!(!world.paths.state.join("cores").exists());
}

#[tokio::test]
async fn the_note_of_a_core_goes_with_its_server() {
    let world = World::new().await;
    let server = world.made(&world.jar().await, "a").await;
    let note = world
        .paths
        .state
        .join(format!("cores/{}.json", server.config.id));
    assert!(note.is_file());

    world.ctx.store.forget(&server.config.id).unwrap();

    assert!(!note.exists());
    // The core itself is for the next server.
    assert_eq!(world.ctx.cores.totals().0, 1);
}

#[tokio::test]
async fn the_java_a_kept_core_needs_is_downloaded_and_only_that_is_counted() {
    let world = World::new().await;
    let (fake, req, total) = java_then_server(&world, 500_000).await;
    world.install(&fake, req.clone()).await.0.unwrap();
    std::fs::remove_dir_all(world.paths.java.join("adoptium-21-jre")).unwrap();

    let (result, progress) = world.install(&fake, req).await;

    result.unwrap();
    assert_eq!(
        steps(&progress),
        [
            Step::Java,
            Step::Kept,
            Step::Java,
            Step::Settings,
            Step::Finish
        ]
    );
    let java = total - 500_000;
    let counted = counted(&progress);
    let (last, downloads) = counted.split_last().unwrap();
    assert_eq!(*last, (java, None));
    assert!(
        downloads.iter().all(|(_, total)| *total == Some(java)),
        "{counted:?}"
    );
}

#[tokio::test]
async fn a_kept_spigot_needs_no_java_to_build_with() {
    let world = World::new().await;
    let built = format!("result=spigot-{GAME}.jar:built");
    let Hash::Sha256(right) = sha256(b"built") else {
        unreachable!()
    };
    let fake = world.build_tools(&built, Some(right)).await;
    world.made(&fake, "a").await;
    // The build takes Adoptium's JDK, which is not there any more.
    std::fs::remove_dir_all(world.paths.java.join("adoptium-25-jdk")).unwrap();
    let before = world.requests().await;

    let (result, progress) = world.install(&fake, request("b")).await;

    let server = result.unwrap();
    assert_eq!(world.requests().await, before);
    assert_eq!(warnings(&progress), []);
    assert!(!steps(&progress).contains(&Step::Setup), "{progress:?}");
    let jar = format!("spigot-{GAME}.jar");
    assert_eq!(server.config.launch, LaunchSpec::Jar { file: jar });

    // Spigot has mended it since: it is built again. What differs from what
    // Spigot built says so every time it is used.
    let fake = world.build_tools(&built, Some("0".repeat(64))).await;
    for name in ["c", "d"] {
        let (result, progress) = world.install(&fake, request(name)).await;
        result.unwrap();
        assert_eq!(warnings(&progress), [InstallWarning::SpigotHashDiffers]);
        assert_eq!(steps(&progress).contains(&Step::Setup), name == "c");
    }
}

#[tokio::test]
async fn a_kept_file_without_a_checksum_is_still_a_warning() {
    let world = World::new().await;
    let mut fake = world.jar().await;
    fake.plan.artifact.hash = None;
    world.made(&fake, "a").await;
    let before = world.requests().await;

    let (result, progress) = world.install(&fake, request("b")).await;

    result.unwrap();
    assert_eq!(world.requests().await, before);
    assert_eq!(warnings(&progress), [InstallWarning::NotVerified]);
}

#[tokio::test]
async fn cancel_while_a_kept_core_is_taken_leaves_nothing() {
    let world = World::new().await;
    let fake = world.jar().await;
    let first = world.made(&fake, "a").await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let installing = install_with(&world.ctx, &fake, request("b"), tx, cancel.clone());
    let stop = async {
        while let Some(progress) = rx.recv().await {
            if progress == Progress::Step(Step::Kept) {
                cancel.cancel();
            }
        }
    };

    let (result, ()) = tokio::join!(installing, stop);

    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    until(|| world.installing().is_empty()).await;
    assert_eq!(names(&world.paths.servers), ["a"]);
    assert_eq!(world.ctx.store.servers(), [Listed::Ok(first)]);
}
