//! Adding a server folder that is already there. Every jar here is a small zip
//! with the names that the publishers' files have; nothing is ever started.

// Only the program is wanted of it.
#[allow(dead_code)]
mod fake;

use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use mcsm_core::catalog::Catalog;
use mcsm_core::http::{Artifact, Fetch, Http};
use mcsm_core::import::{Folder, Found, ImportRequest, Seen, import, inspect};
use mcsm_core::install::{InstallWarning, Progress};
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::{JobState, Jobs};
use mcsm_core::model::{ArclightLoader, JavaChoice, LaunchSpec, Server, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::plans::{PlanStore, Plans, Schedule, Step as PlanStep, When};
use mcsm_core::provider::{Build, GameVersion, InstallPlan, Method, Provider};
use mcsm_core::run::command_line;
use mcsm_core::store::{Listed, Store};
use mcsm_core::{CoreCtx, Error, Result};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

const GAME: &str = "26.4.1";

/// What Mojang says of the versions it has: the Java each needs.
struct Versions(HashMap<String, u32>);

#[async_trait]
impl Provider for Versions {
    async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
        unreachable!("adding asks for no versions")
    }

    async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
        unreachable!("adding asks for no builds")
    }

    async fn plan(&self, _: &dyn Fetch, game: &str, _: &str) -> Result<InstallPlan> {
        let java_major = *self
            .0
            .get(game)
            .ok_or_else(|| Error::UnknownVersion(game.to_string()))?;
        Ok(InstallPlan {
            java_major,
            artifact: Artifact {
                url: "http://127.0.0.1:1/unused".to_string(),
                file_name: "server.jar".to_string(),
                hash: None,
                size: None,
            },
            method: Method::RunJar,
        })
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
        World::with(&[(GAME, 25), ("1.16.5", 8), ("1.20.4", 17)]).await
    }

    async fn with(versions: &[(&str, u32)]) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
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
        let versions: HashMap<String, u32> = versions
            .iter()
            .map(|(game, java)| (game.to_string(), *java))
            .collect();
        let jobs = Jobs::new().with_providers(move |kind, _| {
            assert_eq!(kind, ServerKind::Vanilla);
            Box::new(Versions(versions.clone()))
        });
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
        let world = World {
            server,
            ctx,
            paths,
            dir,
        };
        for java in ["mojang-25-jre", "mojang-17-jre", "adoptium-8-jre"] {
            world.java(java);
        }
        world
    }

    /// Puts a Java that runs where an installed one would be.
    fn java(&self, folder: &str) {
        let exe = self.paths.java.join(folder).join("bin").join("java.exe");
        fake::stand_in(&exe, fake::fake_server());
    }

    /// The temporary folder spelled the way the store spells folders.
    fn root(&self) -> PathBuf {
        let full = std::fs::canonicalize(self.dir.path()).unwrap();
        let text = full.to_str().unwrap();
        // Of a share too: with only `\\?\` gone it would be a place in the checkout.
        PathBuf::from(
            text.replacen(r"\\?\UNC\", r"\\", 1)
                .trim_start_matches(r"\\?\"),
        )
    }

    /// A folder of its own with these files.
    fn folder(&self, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let dir = self.root().join("srv").join(name);
        put(&dir, files);
        dir
    }

    fn inspect(&self, dir: &Path) -> Result<Folder> {
        inspect(&self.paths, &self.ctx.store, dir).map(|(_, folder)| folder)
    }

    fn found(&self, dir: &Path) -> Found {
        match self.inspect(dir) {
            Ok(Folder::Server(found)) => found,
            other => panic!("{other:?}"),
        }
    }

    async fn import(&self, req: ImportRequest) -> (Result<Server>, Vec<Progress>) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let result = import(&self.ctx, req, tx, CancellationToken::new()).await;
        let progress = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        (result, progress)
    }

    /// Makes every write of the server list fail until the folder is removed.
    fn block_list(&self) -> PathBuf {
        let list = self.paths.state.join("servers.json");
        let _ = std::fs::remove_file(&list);
        std::fs::create_dir(&list).unwrap();
        list
    }

    fn listed(&self) -> Vec<Server> {
        let servers = self.ctx.store.servers().into_iter();
        servers
            .map(|listed| match listed {
                Listed::Ok(server) => server,
                broken => panic!("{broken:?}"),
            })
            .collect()
    }
}

fn put(dir: &Path, files: &[(&str, &[u8])]) {
    std::fs::create_dir_all(dir).unwrap();
    for (name, bytes) in files {
        let file = dir.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, bytes).unwrap();
    }
}

fn zip(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// A manifest as Java writes it, its long lines folded.
fn manifest(attributes: &[(&str, &str)]) -> String {
    let mut text = "Manifest-Version: 1.0\r\n".to_string();
    for (key, value) in attributes {
        let line = format!("{key}: {value}");
        let chunks: Vec<String> = line
            .as_bytes()
            .chunks(70)
            .map(|chunk| String::from_utf8(chunk.to_vec()).unwrap())
            .collect();
        text.push_str(&chunks.join("\r\n "));
        text.push_str("\r\n");
    }
    text + "\r\n"
}

fn jar(main: &str, attributes: &[(&str, &str)], entries: &[(&str, &str)]) -> Vec<u8> {
    let mut all = vec![("Main-Class", main)];
    all.extend_from_slice(attributes);
    let manifest = manifest(&all);
    let mut files = vec![("META-INF/MANIFEST.MF", manifest.as_str())];
    files.extend_from_slice(entries);
    zip(&files)
}

fn version_json(game: &str, java: u32) -> String {
    format!(r#"{{"id":"{game}","name":"{game}","java_version":{java},"stable":true}}"#)
}

/// Mojang's server since 1.18.
fn vanilla(game: &str, java: u32) -> Vec<u8> {
    let list = format!("0a1b\t{game}\t{game}/server-{game}.jar");
    jar(
        "net.minecraft.bundler.Main",
        &[("Bundler-Format", "1.0")],
        &[
            ("version.json", &version_json(game, java)),
            ("META-INF/versions.list", &list),
        ],
    )
}

/// Paperclip since 1.18, which Paper and Purpur come as.
fn paperclip(fork: &str, game: &str, java: u32) -> Vec<u8> {
    let list = format!("0a1b\t{game}\t{game}/{fork}-{game}.jar");
    jar(
        "io.papermc.paperclip.Main",
        &[],
        &[
            ("version.json", &version_json(game, java)),
            ("META-INF/versions.list", &list),
            ("META-INF/main-class", "org.bukkit.craftbukkit.Main"),
        ],
    )
}

/// Paperclip up to 1.17, whose forks look alike.
fn old_paperclip(game: &str) -> Vec<u8> {
    let patch = format!("#Default Paperclip launch values\nversion={game}\npatch=paperMC.patch\n");
    jar(
        "io.papermc.paperclip.Paperclip",
        &[],
        &[("patch.properties", &patch), ("paperMC.patch", "BSDIFF40")],
    )
}

fn arclight(service: &str, game: &str, build: &str) -> Vec<u8> {
    let version = format!("arclight-{game}-{build}");
    let installer = format!(r#"{{"installer":{{"minecraft":"{game}","forge":"49.1.0"}}}}"#);
    jar(
        "io.izzel.arclight.server.Launcher",
        &[("Implementation-Version", &version)],
        &[
            ("META-INF/installer.json", &installer),
            (&format!("META-INF/services/{service}"), "x"),
            ("io/izzel/arclight/server/Launcher.class", ""),
        ],
    )
}

fn fabric_launch(loader: &str) -> Vec<u8> {
    let classpath = format!(
        "libraries/org/ow2/asm/asm/9.10.1/asm-9.10.1.jar \
         libraries/net/fabricmc/fabric-loader/{loader}/fabric-loader-{loader}.jar"
    );
    jar(
        "net.fabricmc.loader.launch.server.FabricServerLauncher",
        &[("Class-Path", &classpath)],
        &[(
            "fabric-server-launch.properties",
            "launch.mainClass=net.fabricmc.loader.impl.launch.knot.KnotServer\n",
        )],
    )
}

/// The launcher that fabricmc.net hands out as one file.
fn fabric_launcher(game: &str, loader: &str) -> Vec<u8> {
    let install = format!("fabric-loader-version={loader}\ngame-version={game}\n");
    jar(
        "net.fabricmc.installer.ServerLauncher",
        &[],
        &[("install.properties", &install)],
    )
}

fn quilt_launch(loader: &str, game: &str) -> Vec<u8> {
    let classpath = format!(
        "libraries/org/quiltmc/quilt-loader/{loader}/quilt-loader-{loader}.jar \
         libraries/net/fabricmc/intermediary/{game}/intermediary-{game}.jar"
    );
    jar(
        "org.quiltmc.loader.impl.launch.server.QuiltServerLauncher",
        &[("Class-Path", &classpath)],
        &[],
    )
}

/// What the Forge installer of 1.7.10 to 1.12.2 leaves as its server.
fn old_forge() -> Vec<u8> {
    jar(
        "net.minecraftforge.fml.relauncher.ServerLaunchWrapper",
        &[(
            "Tweak-Class",
            "net.minecraftforge.fml.common.launcher.FMLTweaker",
        )],
        &[],
    )
}

/// The one of 1.13 to 1.16.5.
fn forge_server_main(game: &str, build: &str) -> Vec<u8> {
    let args = format!(
        "--gameDir . --launchTarget fmlserver --fml.forgeVersion {build} \
         --fml.mcpVersion 20210115.111550 --fml.mcVersion {game} --fml.forgeGroup net.minecraftforge"
    );
    jar(
        "net.minecraftforge.server.ServerMain",
        &[("ServerLaunchArgs", &args)],
        &[],
    )
}

fn forge_shim() -> Vec<u8> {
    jar(
        "net.minecraftforge.bootstrap.shim.Main",
        &[],
        &[("bootstrap-shim.list", "x")],
    )
}

/// The jar of a server from before 1.14: no `version.json`.
fn old_vanilla() -> Vec<u8> {
    jar("net.minecraft.server.MinecraftServer", &[], &[])
}

fn arg_launch(args: &str) -> LaunchSpec {
    LaunchSpec::ArgFiles {
        files: vec!["user_jvm_args.txt".to_string(), args.to_string()],
    }
}

fn jar_launch(file: &str) -> LaunchSpec {
    LaunchSpec::Jar {
        file: file.to_string(),
    }
}

/// The files an installer of Forge or NeoForge leaves, after its `run.bat`.
fn forge_like(world: &World, name: &str, libraries: &str, content: &str) -> (PathBuf, String) {
    let args = format!("libraries/{libraries}/win_args.txt");
    let script = format!("@echo off\r\njava @user_jvm_args.txt @{args} %*\r\npause\r\n");
    let dir = world.folder(
        name,
        &[
            ("run.bat", script.as_bytes()),
            ("user_jvm_args.txt", b"# -Xmx4G\n"),
            (&args, content.as_bytes()),
        ],
    );
    (dir, args)
}

fn request(dir: &Path, launch: LaunchSpec) -> ImportRequest {
    ImportRequest {
        dir: dir.to_path_buf(),
        name: "참나무 마을".to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: GAME.to_string(),
        build: Some("91".to_string()),
        memory_mb: 4096,
        java: JavaChoice::Auto,
        launch,
        eula_accepted: true,
        seen: seen(dir),
    }
}

/// The folder at `dir` as it is now, or none at all.
fn seen(dir: &Path) -> Seen {
    Seen::of(dir).unwrap_or_else(|_| Seen::stand_in(0))
}

/// A folder with a Paper jar that can be added as it is.
fn paper_folder(world: &World, name: &str) -> (PathBuf, ImportRequest) {
    let jar = paperclip("paper", GAME, 25);
    let dir = world.folder(
        name,
        &[
            ("paper.jar", &jar),
            ("server.properties", b"server-port=25565\n"),
            ("eula.txt", b"eula=true\n"),
            ("world/level.dat", b"world"),
        ],
    );
    let req = request(&dir, jar_launch("paper.jar"));
    (dir, req)
}

type Snapshot = BTreeMap<PathBuf, (u64, SystemTime, Vec<u8>)>;

/// Every file below `dir`, and every folder with no bytes.
fn snapshot(dir: &Path) -> Snapshot {
    let mut found = Snapshot::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            let metadata = std::fs::symlink_metadata(entry.path()).unwrap();
            let bytes = if metadata.is_dir() {
                folders.push(entry.path());
                Vec::new()
            } else if metadata.is_symlink() {
                Vec::new()
            } else {
                std::fs::read(entry.path()).unwrap()
            };
            let written = metadata.modified().unwrap();
            let size = if metadata.is_dir() { 0 } else { metadata.len() };
            found.insert(entry.path(), (size, written, bytes));
        }
    }
    found
}

/// Each file and folder by what is in it.
fn contents(snapshot: Snapshot) -> BTreeMap<PathBuf, Vec<u8>> {
    let files = snapshot.into_iter();
    files.map(|(file, (_, _, bytes))| (file, bytes)).collect()
}

/// The files of `before` are as they were, and these are all that are new.
fn assert_only_new(dir: &Path, before: &Snapshot, new: &[&str]) {
    let after = snapshot(dir);
    for (file, (size, written, bytes)) in before {
        let now = after
            .get(file)
            .unwrap_or_else(|| panic!("{file:?} is gone"));
        // A folder's time changes when something is made in it.
        if !file.is_dir() {
            assert_eq!((&now.0, &now.1, &now.2), (size, written, bytes), "{file:?}");
        }
    }
    let added: Vec<_> = after
        .keys()
        .filter(|file| !before.contains_key(*file))
        .map(|file| file.strip_prefix(dir).unwrap().to_path_buf())
        .collect();
    let new: Vec<PathBuf> = new.iter().map(PathBuf::from).collect();
    assert_eq!(added, new);
}

/// The folder as a share of this PC names it, where Windows lets a test read it
/// so.
fn share(dir: &Path) -> Option<PathBuf> {
    let text = dir.to_str().unwrap();
    let share = PathBuf::from(format!(r"\\localhost\{}${}", &text[..1], &text[2..]));
    share.is_dir().then_some(share)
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

/// How often the server was asked for `wanted`.
async fn asked_for(server: &MockServer, wanted: &str) -> usize {
    let requests = server.received_requests().await.unwrap();
    requests.iter().filter(|r| r.url.path() == wanted).count()
}

/// Waits, for a while, until the server is asked for `wanted` once more.
async fn asked_again(server: &MockServer, wanted: &str, before: usize) {
    for _ in 0..2000 {
        if asked_for(server, wanted).await > before {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("no request for {wanted} came");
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

#[tokio::test]
async fn forgotten_server_comes_back() {
    let world = World::new().await;
    let (dir, mut req) = paper_folder(&world, "a");
    req.java = JavaChoice::Vendor(mcsm_core::model::JavaVendor::Mojang);
    let (other, other_req) = paper_folder(&world, "b");
    world.import(other_req).await.0.unwrap();
    let added = world.import(req).await.0.unwrap();
    assert_eq!(added.config.color, 1);
    world.ctx.store.forget(&added.config.id).unwrap();
    let written = std::fs::read(dir.join("server.json")).unwrap();

    let saved = world.inspect(&dir).unwrap();
    assert_eq!(saved, Folder::Saved(added.config.clone()));
    let back = world.ctx.store.relist(&dir, &seen(&dir)).unwrap();

    assert_eq!(back, added);
    assert_eq!(std::fs::read(dir.join("server.json")).unwrap(), written);
    assert!(world.listed().contains(&added));
    assert_eq!(world.listed()[0].dir, other);
}

#[tokio::test]
async fn an_added_folder_is_given_no_plans() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let added = world.import(req).await.0.unwrap();
    let plans = || world.ctx.plans.get(&added.config.id).unwrap();
    assert_eq!(plans(), Plans::default());

    // Nor is one that is listed again.
    world.ctx.store.forget(&added.config.id).unwrap();
    world.ctx.store.relist(&dir, &seen(&dir)).unwrap();
    assert_eq!(plans(), Plans::default());
    assert!(!world.paths.state.join("plans").exists());
}

#[tokio::test]
async fn plans_that_lie_in_an_added_folder_are_never_read() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    // Someone else's, in a file as this app once wrote one into a copy: its
    // schedule would type into the console of the server.
    let mut theirs = Plans::for_new_server();
    theirs.schedules.push(Schedule {
        id: "theirs".to_string(),
        name: "theirs".to_string(),
        on: true,
        when: When::Every { minutes: 60 },
        steps: vec![PlanStep::Command {
            text: "op someone".to_string(),
        }],
        only_running: false,
        last: None,
    });
    let theirs = serde_json::to_vec(&theirs).unwrap();
    let file = dir.join(".mcsm-plans.json");
    std::fs::write(&file, &theirs).unwrap();

    let added = world.import(req).await.0.unwrap();
    assert_eq!(
        world.ctx.plans.get(&added.config.id).unwrap(),
        Plans::default()
    );
    assert_eq!(std::fs::read(&file).unwrap(), theirs);

    // Nor when the app is opened anew.
    let (store, plans) = (
        Store::open(&world.paths).unwrap(),
        PlanStore::open(&world.paths),
    );
    assert!(store.ids().contains(&added.config.id));
    assert_eq!(plans.get(&added.config.id).unwrap(), Plans::default());
    assert_eq!(std::fs::read(&file).unwrap(), theirs);
    assert!(!world.paths.state.join("plans").exists());
}

#[tokio::test]
async fn an_id_that_is_a_text_of_others_is_not_taken() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let added = world.import(req).await.0.unwrap();
    let long = "x".repeat(65);
    let kept = "Ab-9".repeat(16);
    for (id, stays) in [
        (r"C:\Users\someone", false),
        ("../a", false),
        ("a b", false),
        ("a\nb", false),
        ("서버", false),
        ("", false),
        (&long, false),
        (&kept, true),
    ] {
        world
            .ctx
            .store
            .forget(&world.listed()[0].config.id)
            .unwrap();
        let mut config = added.config.clone();
        config.id = id.to_string();
        let text = serde_json::to_vec(&config).unwrap();
        std::fs::write(dir.join("server.json"), text).unwrap();

        let back = world.ctx.store.relist(&dir, &seen(&dir)).unwrap();

        assert_eq!(back.config.id == id, stays, "{id:?}");
        if !stays {
            assert_eq!(back.config.id.len(), 36, "{id:?}");
        }
        assert_eq!(world.listed(), [back]);
    }
}

/// Nothing is written or asked for against the hole in Log4j: that is for the start.
#[tokio::test]
async fn an_old_server_is_added_with_its_own_log4j_files() {
    let world = World::new().await;
    for (name, kind, game) in [
        ("a", ServerKind::Forge, "1.7.10"),
        ("b", ServerKind::Vanilla, "1.12.2"),
    ] {
        let (dir, mut req) = paper_folder(&world, name);
        for theirs in ["log4j2_17-111.xml", "log4j2_112-116.xml"] {
            std::fs::write(dir.join(theirs), "<theirs/>").unwrap();
        }
        let before = snapshot(&dir);
        req.kind = kind;
        req.game = game.to_string();
        world.import(req).await.0.unwrap();
        assert_only_new(&dir, &before, &["server.json"]);
    }
}

#[tokio::test]
async fn copied_folder_gets_its_own_id() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let original = world.import(req).await.0.unwrap();
    let copy = world.folder("copy", &[]);
    for name in ["server.json", "paper.jar", "eula.txt"] {
        std::fs::copy(dir.join(name), copy.join(name)).unwrap();
    }
    // What a later version of the app wrote there stays.
    let mut written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(copy.join("server.json")).unwrap()).unwrap();
    written["later"] = "kept".into();
    std::fs::write(copy.join("server.json"), written.to_string()).unwrap();
    let before = std::fs::read(dir.join("server.json")).unwrap();

    let added = world.ctx.store.relist(&copy, &seen(&copy)).unwrap();

    assert_ne!(added.config.id, original.config.id);
    assert_eq!(added.config.name, original.config.name);
    assert_eq!(std::fs::read(dir.join("server.json")).unwrap(), before);
    assert_eq!(world.listed(), [original, added.clone()]);
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(copy.join("server.json")).unwrap()).unwrap();
    assert_eq!(written["id"], added.config.id.as_str());
    assert_eq!(written["later"], "kept");
}

#[tokio::test]
async fn a_backup_that_was_unpacked_beside_its_zip_is_added_once_it_is_moved_away() {
    let world = World::new().await;
    let backups = world.root().join("backups").join("oak");
    let planned = world.ctx.plans.change("a", |plans| {
        plans.backup.dir = Some(backups.clone());
        Ok(())
    });
    planned.unwrap();
    let jar = paperclip("paper", GAME, 25);
    let unpacked = backups.join("manual").join("2026-12-27 13.20.05");
    let files: [(&str, &[u8]); 3] = [
        ("paper.jar", &jar),
        ("server.properties", b"server-port=25565\n"),
        ("world/level.dat", b"world"),
    ];
    put(&unpacked, &files);
    let before = snapshot(&unpacked);
    let refused = world.inspect(&unpacked);
    assert!(
        matches!(&refused, Err(Error::BackupFolder { dir, holds: false }) if *dir == unpacked),
        "{refused:?}"
    );
    let (refused, _) = world
        .import(request(&unpacked, jar_launch("paper.jar")))
        .await;
    assert!(
        matches!(refused, Err(Error::BackupFolder { holds: false, .. })),
        "{refused:?}"
    );
    assert_eq!(snapshot(&unpacked), before);
    // And a folder around the backups: they would go to the bin with it.
    let around = world.inspect(&world.root().join("backups"));
    assert!(
        matches!(around, Err(Error::BackupFolder { holds: true, .. })),
        "{around:?}"
    );

    let moved = world.root().join("srv").join("oak");
    std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
    std::fs::rename(&unpacked, &moved).unwrap();
    assert!(matches!(world.inspect(&moved), Ok(Folder::Server(_))));
}

#[tokio::test]
async fn a_folder_with_a_listed_id_in_other_letters_gets_an_id_of_its_own() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let listed = world.import(req).await.0.unwrap().config.id;
    // As somebody could give it back who has had the folder of the server.
    let copy = world.folder("copy", &[]);
    let text = std::fs::read_to_string(dir.join("server.json")).unwrap();
    let other = listed.to_uppercase();
    assert_ne!(other, listed);
    std::fs::write(copy.join("server.json"), text.replace(&listed, &other)).unwrap();

    let added = world.ctx.store.relist(&copy, &seen(&copy)).unwrap();
    // Or both would share the plans and the records that are named after it.
    assert!(!added.config.id.eq_ignore_ascii_case(&listed), "{added:?}");
    assert_eq!(world.ctx.store.servers().len(), 2);
}

/// Of which folder the exchange is that is noted there cannot be told while the note
/// cannot be read: the folder is not taken in then, and nothing is changed. Once the
/// note is broken for good, only a folder with a rest of an exchange can be the one.
#[tokio::test]
async fn a_folder_is_not_taken_in_while_a_note_of_an_exchange_cannot_be_read() {
    use std::os::windows::fs::OpenOptionsExt;
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let id = world.import(req).await.0.unwrap().config.id;
    world.ctx.store.forget(&id).unwrap();
    let notes = world.paths.state.join("restoring");
    std::fs::create_dir_all(&notes).unwrap();
    let note = notes.join(format!("{id}.json"));
    std::fs::write(&note, "broken").unwrap();
    let file = dir.join("server.json");
    let before = std::fs::read(&file).unwrap();
    let rest = dir.join(".mcsm-restore");
    for has_rest in [false, true] {
        if has_rest {
            std::fs::create_dir(&rest).unwrap();
        }
        let mut held = std::fs::OpenOptions::new();
        let held = held.read(true).share_mode(0).open(&note).unwrap();
        let refused = world.ctx.store.relist(&dir, &seen(&dir));
        assert!(
            matches!(&refused, Err(Error::InUse { name }) if *name == format!("{id}.json")),
            "{has_rest}: {refused:?}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert!(world.ctx.store.ids().is_empty());
        drop(held);
        let added = world.ctx.store.relist(&dir, &seen(&dir)).unwrap();
        assert_eq!(added.config.id == id, has_rest);
        if !has_rest {
            world.ctx.store.forget(&added.config.id).unwrap();
            std::fs::write(&file, &before).unwrap();
        }
    }
}

#[tokio::test]
async fn relist_writes_nothing_when_it_is_refused() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    world.import(req).await.0.unwrap();
    let inner = dir.join("inner");
    put(&inner, &[]);
    std::fs::copy(dir.join("server.json"), inner.join("server.json")).unwrap();
    let before = std::fs::read(inner.join("server.json")).unwrap();

    let nested = world.ctx.store.relist(&inner, &seen(&inner));
    assert!(matches!(nested, Err(Error::Nested { .. })), "{nested:?}");
    let again = world.ctx.store.relist(&dir, &seen(&dir));
    assert!(matches!(again, Err(Error::AlreadyListed(_))), "{again:?}");
    assert_eq!(std::fs::read(inner.join("server.json")).unwrap(), before);

    // One that cannot be listed is put back as it was.
    let copy = world.folder("copy", &[]);
    std::fs::copy(dir.join("server.json"), copy.join("server.json")).unwrap();
    let list = world.block_list();
    assert!(world.ctx.store.relist(&copy, &seen(&copy)).is_err());
    std::fs::remove_dir(list).unwrap();
    assert_eq!(std::fs::read(copy.join("server.json")).unwrap(), before);

    // A desktop with a `server.json` on it is no server.
    let desktop = world.root().join("home").join("Desktop");
    put(&desktop, &[("server.json", &before)]);
    let refused = world.ctx.store.relist(&desktop, &seen(&desktop));
    assert!(
        matches!(refused, Err(Error::UnsuitableFolder(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn broken_saved_config_is_not_trusted() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    std::fs::write(dir.join("server.json"), "{ half").unwrap();
    std::fs::write(dir.join("server.json.bak"), "older").unwrap();
    std::fs::create_dir(dir.join("server.json.bak.2")).unwrap();

    let found = world.found(&dir);
    assert_eq!(found.kind, Some(ServerKind::Paper));
    let added = world.import(req).await.0.unwrap();

    assert_eq!(
        std::fs::read(dir.join("server.json.bak")).unwrap(),
        b"older"
    );
    let kept = std::fs::read(dir.join("server.json.bak.3")).unwrap();
    assert_eq!(kept, b"{ half");
    assert_eq!(world.listed(), [added]);
}

#[tokio::test]
async fn each_kind_is_recognised() {
    let world = World::new().await;
    let check = |dir: &Path,
                 kind: ServerKind,
                 loader: Option<ArclightLoader>,
                 game: &str,
                 build: &str,
                 java: Option<u32>,
                 first: LaunchSpec| {
        let found = world.found(dir);
        let told = (
            found.kind,
            found.loader,
            found.game.as_deref(),
            found.build.as_deref(),
            found.java_major,
            found.launch.first(),
        );
        let expected = (
            Some(kind),
            loader,
            Some(game),
            Some(build),
            java,
            Some(&first),
        );
        assert_eq!(told, expected, "{dir:?}: {found:?}");
    };

    let dir = world.folder("vanilla", &[("server.jar", &vanilla(GAME, 25))]);
    let launch = jar_launch("server.jar");
    check(
        &dir,
        ServerKind::Vanilla,
        None,
        GAME,
        GAME,
        Some(25),
        launch,
    );

    // Before 1.14 only the name can tell the version.
    let dir = world.folder("old", &[("minecraft_server.1.12.2.jar", &old_vanilla())]);
    let launch = jar_launch("minecraft_server.1.12.2.jar");
    check(
        &dir,
        ServerKind::Vanilla,
        None,
        "1.12.2",
        "1.12.2",
        None,
        launch,
    );

    for (fork, kind) in [("paper", ServerKind::Paper), ("purpur", ServerKind::Purpur)] {
        let name = format!("{fork}-{GAME}-91.jar");
        let dir = world.folder(fork, &[(&name, &paperclip(fork, GAME, 25))]);
        check(&dir, kind, None, GAME, "91", Some(25), jar_launch(&name));
    }

    // Old ones are told apart by their name, or else by what they wrote.
    let dir = world.folder(
        "old-paper",
        &[("paper-1.16.5-794.jar", &old_paperclip("1.16.5"))],
    );
    let launch = jar_launch("paper-1.16.5-794.jar");
    check(&dir, ServerKind::Paper, None, "1.16.5", "794", None, launch);
    for (config, kind) in [
        ("paper.yml", ServerKind::Paper),
        ("purpur.yml", ServerKind::Purpur),
    ] {
        let jar = old_paperclip("1.16.5");
        let dir = world.folder(config, &[("server.jar", &jar), (config, b"")]);
        let found = world.found(&dir);
        assert_eq!(found.kind, Some(kind), "{config}: {found:?}");
        assert_eq!(found.game.as_deref(), Some("1.16.5"));
        assert_eq!(found.build, None);
    }
    // A name alone says nothing of a jar that is not Paperclip.
    let dir = world.folder("named", &[("paper-1.16.5-794.jar", &zip(&[("a", "")]))]);
    assert_eq!(world.found(&dir).kind, None);
    // Nor does it of a fork this app does not have.
    let dir = world.folder("folia", &[("paper.jar", &paperclip("folia", GAME, 25))]);
    let found = world.found(&dir);
    assert_eq!((found.kind, found.game.as_deref()), (None, Some(GAME)));

    let list = "0a1b *spigot-26.4.1-R0.1-SNAPSHOT.jar";
    let spigot = jar(
        "org.bukkit.craftbukkit.bootstrap.Main",
        &[],
        &[("META-INF/versions.list", list)],
    );
    let dir = world.folder("spigot", &[("spigot-26.4.1.jar", &spigot)]);
    let launch = jar_launch("spigot-26.4.1.jar");
    check(&dir, ServerKind::Spigot, None, GAME, GAME, None, launch);

    let spigot = jar(
        "org.bukkit.craftbukkit.Main",
        &[],
        &[
            ("org/spigotmc/SpigotConfig.class", ""),
            (
                "META-INF/maven/org.spigotmc/spigot/pom.properties",
                "version=1.12.2-R0.1-SNAPSHOT\n",
            ),
        ],
    );
    let dir = world.folder("old-spigot", &[("server.jar", &spigot)]);
    let launch = jar_launch("server.jar");
    check(
        &dir,
        ServerKind::Spigot,
        None,
        "1.12.2",
        "1.12.2",
        None,
        launch,
    );

    for (name, service, loader) in [
        (
            "arclight-forge",
            "net.minecraftforge.forgespi.locating.IModLocator",
            ArclightLoader::Forge,
        ),
        (
            "arclight-neoforge",
            "net.neoforged.neoforgespi.locating.IModLocator",
            ArclightLoader::NeoForge,
        ),
        (
            "arclight-fabric",
            "net.fabricmc.loader.impl.game.GameProvider",
            ArclightLoader::Fabric,
        ),
    ] {
        let jar = arclight(service, "1.20.4", "1.0.4-80ec5df");
        let dir = world.folder(name, &[("server.jar", &jar)]);
        check(
            &dir,
            ServerKind::Arclight,
            Some(loader),
            "1.20.4",
            "1.0.4-80ec5df",
            None,
            jar_launch("server.jar"),
        );
    }

    // What the installer leaves: the launch jar beside Mojang's.
    let dir = world.folder(
        "fabric",
        &[
            ("fabric-server-launch.jar", &fabric_launch("0.20.1")),
            ("server.jar", &vanilla(GAME, 25)),
        ],
    );
    let launch = jar_launch("fabric-server-launch.jar");
    check(
        &dir,
        ServerKind::Fabric,
        None,
        GAME,
        "0.20.1",
        Some(25),
        launch,
    );
    assert_eq!(
        world.found(&dir).launch[1..],
        [jar_launch("server.jar")],
        "Mojang's jar is offered too"
    );

    let dir = world.folder(
        "fabric-launcher",
        &[("fabric.jar", &fabric_launcher("1.20.4", "0.20.1"))],
    );
    let launch = jar_launch("fabric.jar");
    check(
        &dir,
        ServerKind::Fabric,
        None,
        "1.20.4",
        "0.20.1",
        None,
        launch,
    );

    let dir = world.folder(
        "quilt",
        &[
            ("quilt-server-launch.jar", &quilt_launch("0.30.2", "1.20.4")),
            ("server.jar", &vanilla("1.20.4", 17)),
        ],
    );
    let launch = jar_launch("quilt-server-launch.jar");
    check(
        &dir,
        ServerKind::Quilt,
        None,
        "1.20.4",
        "0.30.2",
        Some(17),
        launch,
    );

    // Forge since 1.17, whose libraries hold Mojang's jar.
    let (dir, args) = forge_like(
        &world,
        "forge",
        "net/minecraftforge/forge/26.4.1-68.0.2",
        "-XX:StackShadowPages=32 -jar forge-26.4.1-68.0.2-shim.jar",
    );
    put(
        &dir,
        &[
            ("forge-26.4.1-68.0.2-shim.jar", &forge_shim()),
            (
                "libraries/net/minecraft/server/26.4.1/server-26.4.1-bundled.jar",
                &vanilla(GAME, 25),
            ),
        ],
    );
    let launch = arg_launch(&args);
    check(
        &dir,
        ServerKind::Forge,
        None,
        GAME,
        "68.0.2",
        Some(25),
        launch,
    );
    let shim = jar_launch("forge-26.4.1-68.0.2-shim.jar");
    assert_eq!(world.found(&dir).launch[1..], [shim]);

    let (dir, args) = forge_like(
        &world,
        "neoforge",
        "net/neoforged/neoforge/21.1.268",
        "-p libraries/net/neoforged/JarJarFileSystems/0.4.1/JarJarFileSystems-0.4.1.jar",
    );
    let launch = arg_launch(&args);
    check(
        &dir,
        ServerKind::NeoForge,
        None,
        "1.21.1",
        "21.1.268",
        None,
        launch.clone(),
    );
    // Without its script the libraries still tell.
    std::fs::remove_file(dir.join("run.bat")).unwrap();
    check(
        &dir,
        ServerKind::NeoForge,
        None,
        "1.21.1",
        "21.1.268",
        None,
        launch,
    );

    let dir = world.folder(
        "forge-1.12.2",
        &[
            ("forge-1.12.2-14.23.5.2859.jar", &old_forge()),
            (
                "forge-1.12.2-14.23.5.2859-installer.jar",
                &zip(&[("install_profile.json", "{}")]),
            ),
            ("minecraft_server.1.12.2.jar", &old_vanilla()),
        ],
    );
    let launch = jar_launch("forge-1.12.2-14.23.5.2859.jar");
    check(
        &dir,
        ServerKind::Forge,
        None,
        "1.12.2",
        "14.23.5.2859",
        None,
        launch,
    );
    let offered = world.found(&dir).launch;
    assert_eq!(
        offered[1..],
        [jar_launch("minecraft_server.1.12.2.jar")],
        "an installer is not a server: {offered:?}"
    );

    let jar_name = "forge-1.7.10-10.13.4.1614-1.7.10-universal.jar";
    let universal = jar(
        "cpw.mods.fml.relauncher.ServerLaunchWrapper",
        &[("TweakClass", "cpw.mods.fml.common.launcher.FMLTweaker")],
        &[(
            "version.json",
            r#"{"id":"1.7.10-Forge10.13.4.1614-1.7.10"}"#,
        )],
    );
    let dir = world.folder("forge-1.7.10", &[(jar_name, &universal)]);
    let launch = jar_launch(jar_name);
    check(
        &dir,
        ServerKind::Forge,
        None,
        "1.7.10",
        "10.13.4.1614",
        None,
        launch,
    );

    let dir = world.folder(
        "forge-1.16.5",
        &[("server.jar", &forge_server_main("1.16.5", "36.2.34"))],
    );
    let launch = jar_launch("server.jar");
    check(
        &dir,
        ServerKind::Forge,
        None,
        "1.16.5",
        "36.2.34",
        None,
        launch,
    );
}

#[tokio::test]
async fn more_than_one_is_offered_newest_first() {
    let world = World::new().await;
    let dir = world.folder(
        "a",
        &[
            ("paper-1.20.4-499.jar", &paperclip("paper", "1.20.4", 17)),
            ("paper-26.4.1-91.jar", &paperclip("paper", GAME, 25)),
            ("zz.jar", &zip(&[("a", "")])),
        ],
    );

    let found = world.found(&dir);

    assert_eq!(
        found.launch,
        [
            jar_launch("paper-26.4.1-91.jar"),
            jar_launch("paper-1.20.4-499.jar"),
            jar_launch("zz.jar"),
        ]
    );
    assert_eq!(found.game.as_deref(), Some(GAME));
}

#[tokio::test]
async fn unknown_jar_is_offered_not_guessed() {
    let world = World::new().await;
    let good = zip(&[("META-INF/MANIFEST.MF", "Manifest-Version: 1.0\n")]);
    // One jar is damaged.
    let dir = world.folder(
        "a",
        &[("forge-1.jar", &good), ("paper.jar", b"PK\x03\x04 cut")],
    );

    let found = world.found(&dir);

    assert_eq!(found.kind, None);
    assert_eq!(found.game, None);
    assert_eq!(found.build, None);
    assert_eq!(found.java_major, None);
    assert_eq!(
        found.launch,
        [jar_launch("forge-1.jar"), jar_launch("paper.jar")]
    );
}

#[tokio::test]
async fn whatever_the_bytes_are_nothing_breaks() {
    let world = World::new().await;
    let good = paperclip("paper", GAME, 25);
    let dir = world.folder("a", &[]);
    // Every kind of damage a byte can do, and cuts.
    for at in (0..good.len()).step_by(7) {
        for byte in [0x00, 0xff] {
            let mut bytes = good.clone();
            bytes[at] = byte;
            std::fs::write(dir.join("a.jar"), bytes).unwrap();
            world.found(&dir);
        }
        std::fs::write(dir.join("a.jar"), &good[at..]).unwrap();
        world.found(&dir);
    }
    // A zip64 end that claims more entries than a jar has, which would make room
    // for them all.
    let mut huge = vec![0u8; 3_000_000];
    let end = huge.len() - 22 - 20 - 56;
    huge[end..end + 4].copy_from_slice(b"PK\x06\x06");
    huge[end + 4..end + 12].copy_from_slice(&44u64.to_le_bytes());
    huge[end + 24..end + 32].copy_from_slice(&2_000_000u64.to_le_bytes());
    huge[end + 32..end + 40].copy_from_slice(&2_000_000u64.to_le_bytes());
    let locator = end + 56;
    huge[locator..locator + 4].copy_from_slice(b"PK\x06\x07");
    huge[locator + 8..locator + 16].copy_from_slice(&(end as u64).to_le_bytes());
    let last = locator + 20;
    huge[last..last + 4].copy_from_slice(b"PK\x05\x06");
    huge[last + 8..last + 20].copy_from_slice(&[0xff; 12]);
    std::fs::write(dir.join("a.jar"), huge).unwrap();
    assert_eq!(world.found(&dir).kind, None);

    // Too much text is as good as none.
    let long = "a".repeat(2 << 20);
    let big = jar(
        "io.papermc.paperclip.Main",
        &[],
        &[("version.json", &long), ("META-INF/versions.list", &long)],
    );
    std::fs::write(dir.join("a.jar"), big).unwrap();
    assert_eq!(world.found(&dir).game, None);
    std::fs::write(dir.join("run.bat"), format!("java @{long}")).unwrap();
    std::fs::write(dir.join("eula.txt"), &long).unwrap();
    assert!(!world.found(&dir).eula_accepted);
}

#[tokio::test]
async fn folder_without_a_server() {
    let world = World::new().await;
    let dir = world.folder("a", &[("notes.txt", b""), ("sub/server.jar", b"")]);
    let installer = world.folder(
        "b",
        &[(
            "forge-installer.jar",
            &zip(&[("install_profile.json", "{}")]),
        )],
    );
    for dir in [&dir, &installer] {
        let found = world.inspect(dir);
        assert!(matches!(found, Err(Error::NotAServer(_))), "{found:?}");
    }
    let file = world.inspect(&dir.join("notes.txt"));
    assert!(matches!(file, Err(Error::NotAServer(_))), "{file:?}");

    put(&dir, &[("server.properties", b"")]);
    let found = world.found(&dir);
    assert_eq!((found.kind, found.launch.len()), (None, 0));
}

#[tokio::test]
async fn unsuitable_folders_are_refused() {
    let world = World::new().await;
    let root = world.root();
    let home = root.join("home");
    let servers = home.join("MinecraftServers");
    let programs = root.join("programs");
    let mut paths = world.paths.clone();
    paths.protected.trees.push(programs.clone());
    for dir in [&home, &servers, &programs] {
        put(dir, &[]);
    }
    let chosen = root.join("chosen");
    let mut settings = world.ctx.store.settings();
    settings.servers_dir = chosen.join("servers");
    world.ctx.store.save_settings(&settings).unwrap();
    put(&settings.servers_dir, &[]);

    let drive: PathBuf = root.components().take(2).collect();
    let refused = [
        drive,
        home.clone(),
        home.join("Desktop"),
        home.join("Documents"),
        home.join("Downloads"),
        // Spelled another way.
        PathBuf::from(home.to_str().unwrap().to_uppercase()).join("DOCUMENTS"),
        home.join("Documents").join("..").join("Desktop"),
        servers.clone(),
        settings.servers_dir.clone(),
        chosen.clone(),
        root.join("local"),
        root.clone(),
        programs.clone(),
        programs.join("a"),
        // Where the backups of the servers beside it go.
        root.join("elsewhere").join("_Backups"),
    ];
    for dir in &refused {
        // A drive is not to be written to.
        if dir.parent().is_some() {
            put(dir, &[("server.properties", b"")]);
        }
        let found = inspect(&paths, &world.ctx.store, dir);
        assert!(
            matches!(found, Err(Error::UnsuitableFolder(_))),
            "{dir:?}: {found:?}"
        );
    }

    // Through a link it is the same folder.
    let link = root.join("linked");
    junction(&link, &home.join("Desktop"));
    let found = inspect(&paths, &world.ctx.store, &link);
    assert!(
        matches!(found, Err(Error::UnsuitableFolder(_))),
        "{found:?}"
    );

    // As a share of this PC, where Windows lets the test read it so.
    let desktop = home.join("Desktop");
    if let Some(share) = share(&desktop) {
        let found = inspect(&paths, &world.ctx.store, &share);
        assert!(
            matches!(found, Err(Error::UnsuitableFolder(_))),
            "{share:?}: {found:?}"
        );
    }

    // What is in them is as good as any folder.
    for dir in [
        home.join("Desktop").join("a"),
        servers.join("a"),
        settings.servers_dir.join("a"),
    ] {
        put(&dir, &[("server.properties", b"")]);
        let found = inspect(&paths, &world.ctx.store, &dir);
        assert!(found.is_ok(), "{dir:?}: {found:?}");
    }

    // A server that is listed, and whatever is in it or holds it.
    let (dir, req) = paper_folder(&world, "outer/server");
    world.import(req).await.0.unwrap();
    put(&dir.join("inner"), &[("server.properties", b"")]);
    let found = world.inspect(&dir);
    assert!(matches!(found, Err(Error::AlreadyListed(_))), "{found:?}");
    for near in [dir.join("inner"), dir.parent().unwrap().to_path_buf()] {
        put(&near, &[("server.properties", b"")]);
        let found = world.inspect(&near);
        assert!(matches!(found, Err(Error::Nested { .. })), "{found:?}");
        let mut req = request(&near, jar_launch("a.jar"));
        put(&near, &[("a.jar", b"")]);
        req.name = "b".to_string();
        let added = world.import(req).await.0;
        assert!(matches!(added, Err(Error::Nested { .. })), "{added:?}");
        assert!(!near.join("server.json").exists());
    }

    // Adding checks the same.
    let desktop = home.join("Desktop");
    put(&desktop, &[("a.jar", b"")]);
    let added = world.import(request(&desktop, jar_launch("a.jar"))).await.0;
    assert!(
        matches!(added, Err(Error::UnsuitableFolder(_))),
        "{added:?}"
    );
    assert!(!desktop.join("server.json").exists());
}

/// What is in them is emptied by the app without asking.
#[tokio::test]
async fn a_folder_of_the_app_is_neither_added_nor_listed_again() {
    let world = World::new().await;
    let (listed, req) = paper_folder(&world, "listed");
    world.import(req).await.0.unwrap();
    world
        .ctx
        .store
        .forget(&world.listed()[0].config.id)
        .unwrap();
    let saved = std::fs::read(listed.join("server.json")).unwrap();
    let app = world.root().join("local").join("mc-server-manager");
    let link = world.root().join("link");
    std::fs::create_dir_all(app.join("tmp")).unwrap();
    junction(&link, &app.join("tmp"));
    for dir in [
        app.clone(),
        app.join("java").join("mojang-21-jre"),
        app.join("state"),
        link.join("a"),
        world.root().join("srv").join(".Installing").join("a"),
    ] {
        put(&dir, &[("a.jar", b""), ("server.properties", b"")]);
        let refused = |what: &str, result: Result<()>| {
            assert!(
                matches!(result, Err(Error::OwnFolder(_))),
                "{what} {dir:?}: {result:?}"
            );
        };
        refused("inspect", world.inspect(&dir).map(drop));
        let added = world.import(request(&dir, jar_launch("a.jar"))).await.0;
        refused("import", added.map(drop));
        assert!(!dir.join("server.json").exists());
        put(&dir, &[("server.json", &saved)]);
        refused(
            "relist",
            world.ctx.store.relist(&dir, &seen(&dir)).map(drop),
        );
        assert_eq!(std::fs::read(dir.join("server.json")).unwrap(), saved);
    }
    assert_eq!(world.listed(), []);
}

#[tokio::test]
async fn inspect_changes_nothing() {
    let world = World::new().await;
    let (dir, _) = forge_like(
        &world,
        "a",
        "net/minecraftforge/forge/1.20.4-49.2.13",
        "-jar forge-1.20.4-49.2.13-shim.jar",
    );
    put(
        &dir,
        &[
            ("server.jar", &vanilla(GAME, 25)),
            ("eula.txt", b"eula=false\n"),
            ("server.json", b"not one"),
            ("server.properties", b"a=1\n"),
        ],
    );
    let before = snapshot(&dir);

    world.found(&dir);

    assert_eq!(snapshot(&dir), before);
    assert_eq!(world.ctx.store.servers(), []);
    assert_eq!(world.server.received_requests().await.unwrap().len(), 0);
}

#[tokio::test]
async fn an_old_server_that_may_have_the_hole_in_log4j_is_added_with_a_warning() {
    let world = World::new().await;
    for (name, game, warned) in [("a", "1.16.5", true), ("b", GAME, false)] {
        let (_, mut req) = paper_folder(&world, name);
        req.game = game.to_string();
        let (added, progress) = world.import(req).await;
        added.unwrap();
        let warning = Progress::Warning(InstallWarning::OldLog4j);
        assert_eq!(progress.contains(&warning), warned, "{game}");
    }
}

#[tokio::test]
async fn import_keeps_every_file() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let before = snapshot(&dir);

    let (added, progress) = world.import(req).await;
    let added = added.unwrap();

    assert_only_new(&dir, &before, &["server.json"]);
    assert_eq!(added.dir, dir);
    let config = ServerConfig {
        schema: 1,
        id: added.config.id.clone(),
        name: "참나무 마을".to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: GAME.to_string(),
        build: "91".to_string(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 4096,
        jvm_args: String::new(),
        launch: jar_launch("paper.jar"),
        color: 0,
        settings_ready: false,
    };
    assert_eq!(added.config, config);
    assert_eq!(world.listed(), [added]);
    assert!(progress.contains(&Progress::Step(mcsm_core::install::Step::Java)));
    assert!(progress.contains(&Progress::Step(mcsm_core::install::Step::Finish)));
}

#[tokio::test]
async fn an_unknown_build_is_empty_and_a_loader_is_only_arclights() {
    let world = World::new().await;
    let (_, mut req) = paper_folder(&world, "a");
    req.build = None;
    req.loader = Some(ArclightLoader::Forge);

    let added = world.import(req).await.0.unwrap();

    assert_eq!(added.config.build, "");
    assert_eq!(added.config.loader, None);
    assert!(command_line(&added.config, None).is_ok());
    assert_eq!(world.listed(), [added]);
}

#[tokio::test]
async fn settings_are_ready_with_a_list_a_server_wrote() {
    let world = World::new().await;
    for (name, entries, ready) in [("few", 9, false), ("full", 10, true)] {
        let (dir, req) = paper_folder(&world, name);
        let list: String = (0..entries).map(|n| format!("key{n}=1\n")).collect();
        std::fs::write(dir.join("server.properties"), &list).unwrap();

        let added = world.import(req).await.0.unwrap();

        assert_eq!(added.config.settings_ready, ready, "{name}");
    }
}

#[tokio::test]
async fn failed_import_leaves_the_folder_alone() {
    let world = World::new().await;
    let (dir, mut req) = paper_folder(&world, "a");
    std::fs::write(dir.join("eula.txt"), "#By Mojang\neula=false\n").unwrap();
    std::fs::write(dir.join("server.json"), "broken").unwrap();
    let before = snapshot(&dir);
    let unchanged = || {
        assert_only_new(&dir, &before, &[]);
        assert_eq!(world.ctx.store.servers(), []);
    };

    // No Java 21 is installed, and none can be had.
    req.java = JavaChoice::Auto;
    let jar = paperclip("paper", "1.21.1", 21);
    let mut other = req.clone();
    other.launch = jar_launch("java21.jar");
    std::fs::write(dir.join("java21.jar"), &jar).unwrap();
    let failed = world.import(other).await.0;
    assert!(matches!(failed, Err(Error::HttpStatus(404))), "{failed:?}");
    std::fs::remove_file(dir.join("java21.jar")).unwrap();
    unchanged();

    // Cancelled while the list of Java is asked for.
    Mock::given(path("/all.json"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&world.server)
        .await;
    let other_java = world.paths.java.join("mojang-25-jre");
    std::fs::rename(&other_java, world.paths.java.join("aside")).unwrap();
    let cancel = CancellationToken::new();
    let (tx, _rx) = mpsc::unbounded_channel();
    let before_asked = asked_for(&world.server, "/all.json").await;
    let asked = async {
        asked_again(&world.server, "/all.json", before_asked).await;
        cancel.cancel();
    };
    let running = import(&world.ctx, req.clone(), tx, cancel.clone());
    let (cancelled, ()) = tokio::join!(running, asked);
    assert!(matches!(cancelled, Err(Error::Cancelled)), "{cancelled:?}");
    unchanged();
    std::fs::rename(world.paths.java.join("aside"), &other_java).unwrap();

    // Everything is written, and then the list cannot be.
    let list = world.block_list();
    let unlisted = world.import(req.clone()).await.0;
    assert!(unlisted.is_err(), "{unlisted:?}");
    std::fs::remove_dir(list).unwrap();
    // `eula.txt` was written and put back, so only its time is new.
    assert_eq!(contents(snapshot(&dir)), contents(before.clone()));
    assert_eq!(world.ctx.store.servers(), []);

    // And without an `eula.txt` none is left.
    std::fs::remove_file(dir.join("eula.txt")).unwrap();
    let without = snapshot(&dir);
    let list = world.block_list();
    assert!(world.import(req).await.0.is_err());
    std::fs::remove_dir(list).unwrap();
    assert_only_new(&dir, &without, &[]);
}

#[tokio::test]
async fn eula_is_asked_only_when_missing() {
    let world = World::new().await;

    let (dir, mut req) = paper_folder(&world, "agreed");
    req.eula_accepted = false;
    let before = snapshot(&dir);
    assert!(world.found(&dir).eula_accepted);
    world.import(req).await.0.unwrap();
    assert_only_new(&dir, &before, &["server.json"]);

    for (name, eula) in [
        ("missing", None),
        ("false", Some("#a\neula=false\nmine=1\n")),
    ] {
        let (dir, mut req) = paper_folder(&world, name);
        match eula {
            Some(text) => std::fs::write(dir.join("eula.txt"), text).unwrap(),
            None => std::fs::remove_file(dir.join("eula.txt")).unwrap(),
        }
        req.eula_accepted = false;
        let before = snapshot(&dir);
        assert!(!world.found(&dir).eula_accepted);
        let refused = world.import(req.clone()).await.0;
        assert!(
            matches!(refused, Err(Error::EulaNotAccepted)),
            "{refused:?}"
        );
        assert_eq!(snapshot(&dir), before);

        req.eula_accepted = true;
        world.import(req).await.0.unwrap();
        let written = std::fs::read_to_string(dir.join("eula.txt")).unwrap();
        match eula {
            Some(_) => assert_eq!(written, "#a\neula=true\nmine=1\n"),
            None => assert_eq!(written, "eula=true\n"),
        }
    }
}

#[tokio::test]
async fn java_comes_from_the_jar_or_the_version() {
    let world = World::with(&[(GAME, 25), ("1.20.4", 17)]).await;
    for (name, jar, game, java) in [
        // The jar says so, whatever Mojang says.
        ("jar", paperclip("paper", GAME, 17), GAME, 17),
        ("version", old_paperclip("1.20.4"), "1.20.4", 17),
        ("neither", old_paperclip("1.2.3"), "1.2.3", 8),
    ] {
        let dir = world.folder(name, &[("server.jar", &jar)]);
        let mut req = request(&dir, jar_launch("server.jar"));
        req.game = game.to_string();

        let added = world.import(req).await.0.unwrap();

        assert_eq!(added.config.java_major, java, "{name}");
    }

    // A launch jar has none, so the one of Mojang's jar beside it counts.
    let dir = world.folder(
        "beside",
        &[
            ("fabric-server-launch.jar", &fabric_launch("0.20.1")),
            ("server.jar", &vanilla(GAME, 17)),
        ],
    );
    let mut req = request(&dir, jar_launch("fabric-server-launch.jar"));
    req.kind = ServerKind::Fabric;
    let added = world.import(req).await.0.unwrap();
    assert_eq!(added.config.java_major, 17);
}

/// What a folder needs is only inferred, and it may have run so for years.
#[tokio::test]
async fn a_java_of_the_users_own_that_seems_too_old_is_added_all_the_same() {
    let world = World::new().await;
    let own = world.root().join("own.exe");
    // It says that it is Java 25.
    std::fs::write(&own, fake::fake_server()).unwrap();
    let dir = world.folder("a", &[("server.jar", &paperclip("paper", GAME, 26))]);
    let mut req = request(&dir, jar_launch("server.jar"));
    req.java = JavaChoice::Custom { path: own };

    let (result, _) = world.import(req.clone()).await;

    let added = result.unwrap();
    assert_eq!((added.config.java, added.config.java_major), (req.java, 26));
}

#[tokio::test]
async fn adding_a_server_asks_for_java_anew_when_the_one_there_does_not_run() {
    let world = World::new().await;
    let list = world.paths.java.join("mojang-25-jre/mcsm-files");
    std::fs::write(list, "lib/gone\n").unwrap();
    let (_dir, req) = paper_folder(&world, "a");

    // No publisher has it here.
    world.import(req).await.0.ok();

    let asked = world.server.received_requests().await.unwrap();
    assert!(
        asked
            .iter()
            .any(|request| request.url.path() == "/all.json")
    );
}

/// A jar in a folder below is not one that is offered, and is still read.
#[tokio::test]
async fn java_comes_from_the_launch_jar_wherever_it_is() {
    let world = World::new().await;
    let jar = paperclip("paper", GAME, 17);
    let dir = world.folder("below", &[("bin/server.jar", &jar)]);

    let added = world
        .import(request(&dir, jar_launch("bin/server.jar")))
        .await
        .0
        .unwrap();

    assert_eq!(added.config.java_major, 17);
}

#[tokio::test]
async fn arclight_keeps_the_java_of_its_jar() {
    let world = World::new().await;
    let arclight = jar(
        "io.izzel.arclight.server.Launcher",
        &[("Implementation-Version", "arclight-26.4.1-1.0.0")],
        &[("version.json", &version_json(GAME, 17))],
    );
    let dir = world.folder("a", &[("arclight.jar", &arclight)]);

    assert_eq!(world.found(&dir).java_major, Some(17));
    let mut req = request(&dir, jar_launch("arclight.jar"));
    req.kind = ServerKind::Arclight;
    let added = world.import(req).await.0.unwrap();
    assert_eq!(added.config.java_major, 17);
}

#[tokio::test]
async fn manager_memory_wins() {
    let world = World::new().await;
    let (dir, args) = forge_like(
        &world,
        "a",
        "net/neoforged/neoforge/26.4.1.7-beta",
        "-classpath libraries/net/neoforged/a.jar",
    );
    std::fs::write(dir.join("user_jvm_args.txt"), "-Xmx10G\n").unwrap();
    let mut req = request(&dir, arg_launch(&args));
    req.kind = ServerKind::NeoForge;
    req.memory_mb = 3072;

    let added = world.import(req).await.0.unwrap();
    let line = command_line(&added.config, None).unwrap();

    let at = |wanted: &str| line.iter().rposition(|arg| arg == wanted).unwrap();
    assert!(at("@user_jvm_args.txt") < at("-Xmx3072M"), "{line:?}");
    assert!(at("@user_jvm_args.txt") < at("-Xms3072M"), "{line:?}");
    // What comes after the arguments with the program in them is for the server.
    assert!(at("-Xmx3072M") < at(&format!("@{args}")), "{line:?}");
}

#[tokio::test]
async fn links_are_not_followed_out() {
    let world = World::new().await;
    let outside = world.folder(
        "outside",
        &[
            ("win_args.txt", b"-jar forge-1.20.4-49.2.13-shim.jar"),
            ("run.bat", b""),
            ("paper.yml", b""),
            ("server.jar", &vanilla(GAME, 25)),
        ],
    );
    let dir = world.folder("a", &[("server.properties", b"")]);
    let script =
        "java @user_jvm_args.txt @libraries/net/minecraftforge/forge/1.20.4-49.2.13/win_args.txt";
    std::fs::write(dir.join("run.bat"), script).unwrap();
    let forge = dir.join("libraries/net/minecraftforge/forge");
    std::fs::create_dir_all(&forge).unwrap();
    junction(&forge.join("1.20.4-49.2.13"), &outside);
    // Also where Mojang's jar of a version is looked for.
    let server = dir.join("libraries/net/minecraft");
    std::fs::create_dir_all(&server).unwrap();
    junction(&server.join("server"), &outside);
    junction(&dir.join("config"), &outside);
    junction(&dir.join("jars.jar"), &outside);

    let found = world.found(&dir);

    assert_eq!(found.launch, [], "{found:?}");
    assert_eq!(found.kind, None);
    let mut req = request(
        &dir,
        arg_launch("libraries/net/minecraftforge/forge/1.20.4-49.2.13/win_args.txt"),
    );
    req.kind = ServerKind::Forge;
    std::fs::write(dir.join("user_jvm_args.txt"), "").unwrap();
    let added = world.import(req).await.0;
    assert!(matches!(added, Err(Error::Link { .. })), "{added:?}");
    assert!(!dir.join("server.json").exists());

    // Files that are links, where Windows lets a test make them.
    let secret = outside.join("secret.txt");
    std::fs::write(&secret, "eula=true\n").unwrap();
    let made = std::os::windows::fs::symlink_file(&secret, dir.join("eula.txt"));
    if made.is_ok() {
        std::os::windows::fs::symlink_file(outside.join("server.jar"), dir.join("s.jar")).unwrap();
        let found = world.found(&dir);
        assert!(!found.eula_accepted);
        assert_eq!(found.launch, []);
    }
}

#[tokio::test]
async fn a_launch_lies_in_the_folder() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let outside = world.folder("outside", &[("a.jar", b"")]);
    junction(&dir.join("linked"), &outside);
    let before = snapshot(&dir);
    let try_with = async |launch: LaunchSpec| {
        let mut req = req.clone();
        req.launch = launch;
        world.import(req).await.0
    };

    for file in ["../outside/a.jar", "C:/a.jar", "-a.jar", "@a.jar", ""] {
        let added = try_with(jar_launch(file)).await;
        assert!(matches!(added, Err(Error::BadName(_))), "{file}: {added:?}");
    }
    let added = try_with(jar_launch("linked/a.jar")).await;
    assert!(matches!(added, Err(Error::Link { .. })), "{added:?}");
    for missing in ["no.jar", "world"] {
        let added = try_with(jar_launch(missing)).await;
        assert!(
            matches!(added, Err(Error::NothingToStart)),
            "{missing}: {added:?}"
        );
    }
    let added = try_with(LaunchSpec::ArgFiles { files: Vec::new() }).await;
    assert!(matches!(added, Err(Error::NothingToStart)), "{added:?}");
    assert_eq!(world.ctx.store.servers(), []);
    assert!(!dir.join("server.json").exists());
    assert_eq!(snapshot(&dir).len(), before.len());
}

#[tokio::test]
async fn a_folder_too_long_to_start_in_is_refused() {
    let world = World::new().await;
    let mut dir = world.root();
    while dir.as_os_str().len() < 260 {
        dir.push("d".repeat(60));
    }
    let jar = paperclip("paper", GAME, 25);
    let long = PathBuf::from(format!(r"\\?\{}", dir.display()));
    put(&long, &[("paper.jar", &jar)]);

    let added = world
        .import(request(&long, jar_launch("paper.jar")))
        .await
        .0;

    assert!(matches!(added, Err(Error::PathTooLong(_))), "{added:?}");
    assert!(!long.join("server.json").exists());
}

#[tokio::test]
async fn a_saved_server_is_not_added_anew() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let added = world.import(req.clone()).await.0.unwrap();
    world.ctx.store.forget(&added.config.id).unwrap();
    let written = std::fs::read(dir.join("server.json")).unwrap();

    let again = world.import(req).await.0;

    assert!(matches!(again, Err(Error::ConfigExists(_))), "{again:?}");
    assert_eq!(std::fs::read(dir.join("server.json")).unwrap(), written);
}

#[tokio::test]
async fn an_import_is_a_job() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let jobs = world.ctx.jobs.clone();

    // One that fails is tried again as it was.
    std::fs::write(dir.join("eula.txt"), "eula=false\n").unwrap();
    let mut refused = req.clone();
    refused.eula_accepted = false;
    let id = jobs.start_import(world.ctx.clone(), refused);
    until(|| jobs.active() == 0).await;
    let view = jobs.watch().borrow()[0].clone();
    assert_eq!(view.title, "참나무 마을");
    assert!(
        matches!(&view.state, JobState::Failed(error) if matches!(**error, Error::EulaNotAccepted)),
        "{view:?}"
    );
    std::fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
    let again = jobs.retry(id).unwrap();
    until(|| jobs.active() == 0).await;
    let view = jobs.watch().borrow()[1].clone();
    assert_eq!(view.id, again);
    assert!(matches!(view.state, JobState::Done), "{view:?}");
    assert_eq!(view.server_id, Some(world.listed()[0].config.id.clone()));

    // One that is cancelled.
    let (other, req) = paper_folder(&world, "b");
    let id = jobs.start_import(world.ctx.clone(), req);
    jobs.cancel(id);
    until(|| jobs.active() == 0).await;
    let view = jobs.watch().borrow()[2].clone();
    assert!(matches!(view.state, JobState::Cancelled), "{view:?}");
    assert!(!other.join("server.json").exists());
    assert_eq!(world.listed().len(), 1);
}

#[tokio::test]
async fn a_share_of_a_listed_folder_is_that_folder() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "outer/server");
    let Some(shared) = share(&dir) else { return };

    // Listed by one spelling and asked for by the other, and the other way round.
    for (listed, other) in [(&dir, &shared), (&shared, &dir)] {
        let mut first = req.clone();
        first.dir = listed.clone();
        let added = world.import(first).await.0.unwrap();
        let written = std::fs::read(dir.join("server.json")).unwrap();

        let found = world.inspect(other);
        assert!(matches!(found, Err(Error::AlreadyListed(_))), "{found:?}");
        let mut again = req.clone();
        again.dir = other.clone();
        let refused = world.import(again).await.0;
        assert!(
            matches!(refused, Err(Error::AlreadyListed(_))),
            "{refused:?}"
        );
        let refused = world.ctx.store.relist(other, &seen(other));
        assert!(
            matches!(refused, Err(Error::AlreadyListed(_))),
            "{refused:?}"
        );
        let refused = world.ctx.store.add(other, &added.config);
        assert!(
            matches!(refused, Err(Error::AlreadyListed(_))),
            "{refused:?}"
        );
        assert_eq!(std::fs::read(dir.join("server.json")).unwrap(), written);

        // What is in it, and what holds it.
        for near in [other.join("inner"), other.parent().unwrap().to_path_buf()] {
            put(&near, &[("server.properties", b"")]);
            let found = world.inspect(&near);
            assert!(
                matches!(found, Err(Error::Nested { .. })),
                "{near:?}: {found:?}"
            );
            std::fs::remove_file(near.join("server.properties")).unwrap();
        }
        assert_eq!(world.listed().len(), 1);
        world.ctx.store.forget(&added.config.id).unwrap();
        std::fs::remove_file(dir.join("server.json")).unwrap();
    }
}

/// Nothing is known of what such a `server.json` says, so it is neither taken for
/// ours nor put aside as broken.
#[tokio::test]
async fn a_saved_config_that_cannot_be_read_is_left_alone() {
    let world = World::new().await;
    let outside = world.folder("outside", &[]);
    for case in ["large", "held", "folder", "link"] {
        let (dir, req) = paper_folder(&world, case);
        // Would be written before the list.
        std::fs::write(dir.join("eula.txt"), "eula=false\n").unwrap();
        let file = dir.join("server.json");
        let mut held = None;
        match case {
            "large" | "held" => {
                let mut saved = serde_json::to_value(ServerConfig {
                    schema: 1,
                    id: "saved".to_string(),
                    name: "a".to_string(),
                    kind: ServerKind::Paper,
                    loader: None,
                    game: GAME.to_string(),
                    build: "91".to_string(),
                    java: JavaChoice::Auto,
                    java_major: 25,
                    memory_mb: 4096,
                    jvm_args: String::new(),
                    launch: jar_launch("paper.jar"),
                    color: 0,
                    settings_ready: false,
                })
                .unwrap();
                if case == "large" {
                    saved["later"] = "a".repeat(2 << 20).into();
                }
                std::fs::write(&file, saved.to_string()).unwrap();
            }
            "folder" => std::fs::create_dir(&file).unwrap(),
            _ => junction(&file, &outside),
        }
        let before = snapshot(&dir);
        if case == "held" {
            use std::os::windows::fs::OpenOptionsExt;
            let options = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&file);
            held = Some(options.unwrap());
        }

        let found = world.inspect(&dir);
        assert!(found.is_err(), "{case}: {found:?}");
        let added = world.import(req).await.0;
        assert!(added.is_err(), "{case}: {added:?}");
        let relisted = world.ctx.store.relist(&dir, &seen(&dir));
        assert!(relisted.is_err(), "{case}: {relisted:?}");

        drop(held);
        assert_eq!(snapshot(&dir), before, "{case}");
        assert_eq!(world.listed(), [], "{case}");
    }
}

/// The libraries of a build that was taken out, or a script of someone's own,
/// must not come before a server that is there.
#[tokio::test]
async fn an_argument_file_that_says_nothing_comes_last() {
    let world = World::new().await;
    let long = "-p libraries/net/neoforged/a.jar\n".repeat(40_000);
    for (name, content) in [
        ("empty", ""),
        ("other", "-jar app.jar"),
        ("note", "-Dnotes=notneoforged"),
        (
            "quoted",
            "-Dnotes=\"backup net.neoforged.fml.startup.Server marker\"",
        ),
        (
            "quoted jar",
            "-Dnotes=\"libraries/net/neoforged/archived file.jar\"",
        ),
        ("long", &long),
    ] {
        let library = "net/neoforged/neoforge/21.1.268";
        let (dir, args) = forge_like(&world, name, library, content);
        put(&dir, &[("server.jar", &vanilla(GAME, 25))]);

        let found = world.found(&dir);

        assert_eq!(found.kind, Some(ServerKind::Vanilla), "{name}: {found:?}");
        assert_eq!(
            found.launch,
            [jar_launch("server.jar"), arg_launch(&args)],
            "{name}"
        );
    }
}

#[tokio::test]
async fn relist_refuses_a_folder_too_long_to_start_in() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    world.import(req).await.0.unwrap();
    let saved = std::fs::read(dir.join("server.json")).unwrap();
    let mut long = world.root();
    while long.as_os_str().len() < 260 {
        long.push("d".repeat(60));
    }
    let long = PathBuf::from(format!(r"\\?\{}", long.display()));
    put(&long, &[("server.json", &saved)]);

    // A copy, whose id would be written anew.
    let copied = world.ctx.store.relist(&long, &seen(&long));
    assert!(matches!(copied, Err(Error::PathTooLong(_))), "{copied:?}");
    // And one that would only be listed.
    world
        .ctx
        .store
        .forget(&world.listed()[0].config.id)
        .unwrap();
    let listed = world.ctx.store.relist(&long, &seen(&long));
    assert!(matches!(listed, Err(Error::PathTooLong(_))), "{listed:?}");
    assert_eq!(std::fs::read(long.join("server.json")).unwrap(), saved);
    assert_eq!(world.listed(), []);
}

/// A compact `server.json` grows when it is written anew.
#[tokio::test]
async fn relist_writes_nothing_it_could_not_read_again() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let original = world.import(req).await.0.unwrap();
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("server.json")).unwrap()).unwrap();
    saved["later"] = vec![0; 200_000].into();
    let compact = saved.to_string().into_bytes();
    let copy = world.folder("copy", &[("server.json", &compact)]);

    let refused = world.ctx.store.relist(&copy, &seen(&copy));

    assert!(
        matches!(&refused, Err(Error::Io { source, .. }) if source.kind() == ErrorKind::FileTooLarge),
        "{:?}",
        refused.map(|server| server.config.id)
    );
    assert!(std::fs::read(copy.join("server.json")).unwrap() == compact);
    assert_eq!(world.listed(), std::slice::from_ref(&original));
    // As it is, with nothing to write, it can be listed.
    world.ctx.store.forget(&original.config.id).unwrap();
    world.ctx.store.relist(&copy, &seen(&copy)).unwrap();
}

#[tokio::test]
async fn an_import_writes_nothing_when_its_config_would_be_too_large() {
    let world = World::new().await;
    let (dir, mut req) = paper_folder(&world, "a");
    std::fs::write(dir.join("eula.txt"), "eula=false\n").unwrap();
    req.name = "a".repeat(2 << 20);
    let before = snapshot(&dir);

    let added = world.import(req).await.0;

    assert!(
        matches!(&added, Err(Error::Io { source, .. }) if source.kind() == ErrorKind::FileTooLarge),
        "{:?}",
        added.map(|server| server.config.id)
    );
    assert_eq!(snapshot(&dir), before);
}

#[tokio::test]
async fn another_folder_at_the_path_is_not_written_to() {
    let world = World::new().await;
    let (dir, mut req) = paper_folder(&world, "a");
    std::fs::write(dir.join("eula.txt"), "eula=false\n").unwrap();
    req.seen = inspect(&world.paths, &world.ctx.store, &dir).unwrap().0;
    // A first try fails, and another folder takes the place of the one the
    // user was asked about.
    req.eula_accepted = false;
    let jobs = world.ctx.jobs.clone();
    let first = jobs.start_import(world.ctx.clone(), req.clone());
    until(|| jobs.active() == 0).await;
    std::fs::rename(&dir, dir.with_file_name("moved")).unwrap();
    let (again, _) = paper_folder(&world, "a");
    assert_eq!(again, dir);
    std::fs::write(dir.join("eula.txt"), "eula=false\n").unwrap();
    let before = snapshot(&dir);

    req.eula_accepted = true;
    let (refused, progress) = world.import(req).await;
    assert!(matches!(refused, Err(Error::Changed { .. })), "{refused:?}");
    assert!(progress.is_empty(), "nothing is prepared: {progress:?}");

    // Nor when the job is tried again.
    let retried = jobs.retry(first).unwrap();
    until(|| jobs.active() == 0).await;
    let view = jobs.watch().borrow()[1].clone();
    assert_eq!(view.id, retried);
    assert!(
        matches!(&view.state, JobState::Failed(error) if matches!(**error, Error::Changed { .. })),
        "{view:?}"
    );
    assert_eq!(snapshot(&dir), before);
    assert_eq!(world.listed(), []);
}

#[tokio::test]
async fn relist_refuses_what_was_not_shown() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let added = world.import(req).await.0.unwrap();
    world.ctx.store.forget(&added.config.id).unwrap();
    let file = dir.join("server.json");
    let written = std::fs::read(&file).unwrap();
    let shown = inspect(&world.paths, &world.ctx.store, &dir).unwrap().0;

    // The file is another one than was shown.
    let mut changed: serde_json::Value = serde_json::from_slice(&written).unwrap();
    changed["name"] = "other".into();
    std::fs::write(&file, changed.to_string()).unwrap();
    let refused = world.ctx.store.relist(&dir, &shown);
    assert!(
        matches!(refused, Err(Error::ChangedOnDisk(_))),
        "{refused:?}"
    );

    // Another folder, with the same file.
    std::fs::rename(&dir, dir.with_file_name("moved")).unwrap();
    put(&dir, &[("server.json", &written), ("paper.jar", b"other")]);
    let refused = world.ctx.store.relist(&dir, &shown);
    assert!(matches!(refused, Err(Error::Changed { .. })), "{refused:?}");
    assert_eq!(world.listed(), []);
    assert_eq!(std::fs::read(&file).unwrap(), written);

    let shown = inspect(&world.paths, &world.ctx.store, &dir).unwrap().0;
    world.ctx.store.relist(&dir, &shown).unwrap();
}

#[tokio::test]
async fn the_eula_of_a_listed_server_is_accepted_when_asked_for() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let id = world.import(req).await.0.unwrap().config.id;
    let eula = dir.join("eula.txt");
    let accepted = |before: Option<&str>| {
        match before {
            Some(text) => std::fs::write(&eula, text).unwrap(),
            None => std::fs::remove_file(&eula).unwrap(),
        }
        world.ctx.store.accept_eula(&id).unwrap();
        std::fs::read_to_string(&eula).unwrap()
    };

    // What else is in the file stays.
    assert_eq!(
        accepted(Some("#mine\neula=false\nother=1\n")),
        "#mine\neula=true\nother=1\n"
    );
    assert_eq!(accepted(None), "eula=true\n");
    // One that says so already is left as it is.
    assert_eq!(accepted(Some("eula=TRUE\n")), "eula=TRUE\n");

    let unknown = world.ctx.store.accept_eula("none");
    assert!(
        matches!(unknown, Err(Error::UnknownServer(_))),
        "{unknown:?}"
    );
}

#[tokio::test]
async fn the_eula_is_written_only_into_the_server_that_was_asked_about() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let id = world.import(req).await.0.unwrap().config.id;
    let ours = std::fs::read(dir.join("server.json")).unwrap();
    let moved = dir.with_file_name("moved");
    std::fs::rename(&dir, &moved).unwrap();
    let refused = |name: &str| {
        let refused = world.ctx.store.accept_eula(&id);
        assert!(
            matches!(refused, Err(Error::Changed { .. } | Error::OtherServer(_))),
            "{name}: {refused:?}"
        );
    };

    // Another folder at the path: without a `server.json`, with that of another
    // server, and with one that cannot be read.
    let mut another: serde_json::Value = serde_json::from_slice(&ours).unwrap();
    another["id"] = "another".into();
    let another = another.to_string();
    for (name, config) in [
        ("none", None),
        ("another", Some(another.as_bytes())),
        ("broken", Some(&b"{"[..])),
    ] {
        put(&dir, &[("paper.jar", b"other")]);
        if let Some(config) = config {
            put(&dir, &[("server.json", config)]);
        }
        refused(name);
        assert!(!dir.join("eula.txt").exists(), "{name}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
    put(&dir.join("server.json"), &[]);
    refused("a folder for a file");
    assert!(!dir.join("eula.txt").exists());
    std::fs::remove_dir_all(&dir).unwrap();

    // A link stands there, also to the server itself.
    std::fs::write(moved.join("eula.txt"), "eula=false\n").unwrap();
    junction(&dir, &moved);
    refused("a link");
    assert_eq!(
        std::fs::read(moved.join("eula.txt")).unwrap(),
        b"eula=false\n"
    );
    std::fs::remove_dir(&dir).unwrap();

    // A copy of the same server, put back, is that server.
    put(&dir, &[("server.json", &ours)]);
    world.ctx.store.accept_eula(&id).unwrap();
    assert_eq!(std::fs::read(dir.join("eula.txt")).unwrap(), b"eula=true\n");
}

#[tokio::test]
async fn a_server_json_that_is_gone_or_unreadable_counts_as_changed() {
    let world = World::new().await;
    let (dir, req) = paper_folder(&world, "a");
    let added = world.import(req).await.0.unwrap();
    world.ctx.store.forget(&added.config.id).unwrap();
    let file = dir.join("server.json");
    let written = std::fs::read(&file).unwrap();
    let refused = |shown: &Seen, name: &str| {
        let refused = world.ctx.store.relist(&dir, shown);
        assert!(
            matches!(refused, Err(Error::ChangedOnDisk(_))),
            "{name}: {refused:?}"
        );
    };
    let shown = inspect(&world.paths, &world.ctx.store, &dir).unwrap().0;

    std::fs::remove_file(&file).unwrap();
    refused(&shown, "gone");
    std::fs::create_dir(&file).unwrap();
    refused(&shown, "a folder in its place");
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, &written).unwrap();
    std::fs::rename(&dir, dir.with_file_name("moved")).unwrap();
    refused(&shown, "the whole folder gone");
    assert_eq!(world.listed(), []);
}
