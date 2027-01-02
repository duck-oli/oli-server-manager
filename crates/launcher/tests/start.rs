//! The game is fetched and started, from publishers that are only told of and with a
//! program that stands in for Java.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use mcsm_core::http::{Artifact, Fetch, Hash, Http};
use mcsm_core::install::Progress;
use mcsm_core::java::JavaStore;
use mcsm_launcher::Error;
use mcsm_launcher::account::{Player, Session};
use mcsm_launcher::game::{Home, Launch, Need, Options, Ready, need, ready};
use mcsm_launcher::hands::{Runs as _, Started};
use mcsm_launcher::loaders::{Job, LoaderVersion, OnBytes, Outside, Web};
use mcsm_launcher::logs::{self, Ran};
use mcsm_launcher::paths::Paths;
use mcsm_launcher::play::{Play, Wish};
use mcsm_launcher::start::{Direct, Ended, Start};
use mcsm_link::{Kind, Loader, LoaderKind, Pack, ServerCard, State};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tempfile::TempDir;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const LIBRARIES: &str = "https://libraries.minecraft.net/";
const OBJECTS: &str = "https://resources.download.minecraft.net/";
const DATA: &str = "https://piston-data.mojang.com/";
const TOKEN: &str = "eyJhbGciOi.SECRET-secret_0123456789.sig";

/// The stand-in for Java, built once.
static JAVA: LazyLock<PathBuf> = LazyLock::new(|| {
    let java = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fake_java.exe");
    let made = Command::new(Path::new(env!("CARGO")).with_file_name("rustc.exe"))
        .args(["--edition", "2024", "-o"])
        .arg(&java)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/start/fake_java.rs"))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    java
});

/// The publishers, as far as a test tells them.
#[derive(Default)]
struct Fake {
    pages: Mutex<HashMap<String, Vec<u8>>>,
    asked: Mutex<Vec<String>>,
    majors: Mutex<Vec<u32>>,
    /// Is stopped once Java is asked for.
    stops_at_java: Mutex<Option<CancellationToken>>,
    /// The file that never comes to its end.
    hangs: Mutex<Option<String>>,
}

impl Fake {
    fn page(&self, url: &str, body: impl Into<Vec<u8>>) {
        let mut pages = self.pages.lock().unwrap();
        pages.insert(url.to_owned(), body.into());
    }

    /// What was asked for since this was called last, sorted.
    fn asked(&self) -> Vec<String> {
        let mut asked = std::mem::take(&mut *self.asked.lock().unwrap());
        asked.sort();
        asked
    }

    fn answer(&self, url: &str) -> mcsm_core::Result<Vec<u8>> {
        self.asked.lock().unwrap().push(url.to_owned());
        let pages = self.pages.lock().unwrap();
        pages
            .get(url)
            .cloned()
            .ok_or(mcsm_core::Error::HttpStatus(404))
    }
}

#[async_trait]
impl Fetch for Fake {
    async fn get(&self, url: &str) -> mcsm_core::Result<Vec<u8>> {
        self.answer(url)
    }

    async fn post_json(&self, _: &str, _: &Value) -> mcsm_core::Result<Vec<u8>> {
        unreachable!("nothing is posted")
    }
}

#[async_trait]
impl Outside for Fake {
    async fn download(
        &self,
        file: &Artifact,
        dest: &Path,
        on: OnBytes<'_>,
        cancel: &CancellationToken,
    ) -> mcsm_core::Result<()> {
        let bytes = self.answer(&file.url)?;
        if self.hangs.lock().unwrap().as_ref() == Some(&file.url) {
            cancel.cancelled().await;
            return Err(mcsm_core::Error::Cancelled);
        }
        let fits = file.size.is_none_or(|size| size == bytes.len() as u64)
            && file.hash.as_ref().unwrap().matches(&bytes[..]).unwrap();
        if !fits {
            let file = file.file_name.clone();
            return Err(mcsm_core::Error::HashMismatch { file });
        }
        // Twice, as when a broken download is begun anew.
        on(bytes.len() as u64, file.size);
        on(1, file.size);
        on(bytes.len() as u64, file.size);
        fs::write(dest, bytes).unwrap();
        Ok(())
    }

    async fn java(
        &self,
        major: u32,
        _: OnBytes<'_>,
        _: &CancellationToken,
    ) -> mcsm_core::Result<PathBuf> {
        self.majors.lock().unwrap().push(major);
        if let Some(cancel) = self.stops_at_java.lock().unwrap().as_ref() {
            cancel.cancel();
        }
        Ok(JAVA.clone())
    }
}

/// The folders of a friend, and what the publishers have.
struct World {
    _temp: TempDir,
    root: PathBuf,
    fake: Arc<Fake>,
    cancel: CancellationToken,
    progress: Vec<UnboundedReceiver<Progress>>,
}

impl World {
    fn new() -> World {
        World::named("pc")
    }

    fn named(name: &str) -> World {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(name);
        fs::create_dir_all(root.join("game")).unwrap();
        World {
            _temp: temp,
            root,
            fake: Arc::default(),
            cancel: CancellationToken::new(),
            progress: Vec::new(),
        }
    }

    /// One with these versions of the game.
    fn with(games: &[&str]) -> World {
        let world = World::new();
        world.publish(games.iter().map(|game| vanilla(game)).collect());
        world
    }

    fn minecraft(&self) -> PathBuf {
        self.root.join("minecraft")
    }

    fn theirs(&self) -> PathBuf {
        self.root.join(".minecraft")
    }

    fn game(&self) -> PathBuf {
        self.root.join("game")
    }

    fn home(&self) -> Home {
        Home {
            theirs: Some(self.theirs()),
        }
    }

    fn start(&self) -> Direct {
        Direct::new(&self.root.join("state"))
    }

    /// The files with what games have printed.
    fn outputs(&self) -> Vec<PathBuf> {
        let logs = fs::read_dir(self.game().join("logs")).unwrap();
        let logs = logs.map(|entry| entry.unwrap().path());
        let is_one = |path: &PathBuf| {
            let name = path.file_name().unwrap().to_str().unwrap();
            name.starts_with("oli-launcher")
        };
        logs.filter(is_one).collect()
    }

    fn job(&mut self) -> Job {
        let (tx, rx) = unbounded_channel();
        self.progress.push(rx);
        Job {
            minecraft: self.minecraft(),
            tmp: self.root.join("tmp"),
            notes: self.root.join("notes"),
            outside: self.fake.clone(),
            tx,
            cancel: self.cancel.clone(),
            seen: Arc::default(),
        }
    }

    fn launch(&self, game: &str) -> Launch {
        Launch {
            game: game.to_owned(),
            loader: None,
            game_dir: self.game(),
            address: Some("127.0.0.1:25570".parse().unwrap()),
            memory_mb: 1024,
            jvm: Options::OfFriend(Vec::new()),
        }
    }

    async fn ready(&mut self, launch: &Launch) -> Result<Ready, Error> {
        let job = self.job();
        ready(launch, &self.home(), &job).await
    }

    async fn need(&mut self, launch: &Launch) -> Result<Need, Error> {
        let job = self.job();
        need(launch, &self.home(), &job).await
    }

    fn orders(&self, orders: &str) {
        fs::write(self.game().join("orders"), orders).unwrap();
    }

    /// Makes the game ready, starts it and waits for its end.
    async fn play(&mut self, launch: &Launch, orders: &str) -> Ended {
        self.orders(orders);
        let ready = self.ready(launch).await.unwrap();
        let mut running = self.start().start(&ready, &session()).await.unwrap();
        running.ended().await
    }

    /// The arguments the game is started with, with the folders by short names.
    async fn args(&mut self, launch: &Launch) -> String {
        assert_eq!(self.play(launch, "args").await, Ended::Fine);
        let args = fs::read_to_string(self.game().join("args.txt")).unwrap();
        args.replace(self.minecraft().to_str().unwrap(), "{mc}")
            .replace(self.game().to_str().unwrap(), "{game}")
    }

    /// Publishes these version files, with all their files, whose contents are their
    /// addresses unless they are told already.
    fn publish(&self, versions: Vec<Value>) {
        let mut list = Vec::new();
        for file in versions {
            let id = file["id"].as_str().unwrap();
            let url = format!("https://piston-meta.mojang.com/v1/{id}.json");
            let text = file.to_string();
            list.push(json!({"id": id, "type": "release", "url": url, "sha1": sha1(&text)}));
            self.fake.page(&url, text);
        }
        self.fake
            .page(MANIFEST, json!({"versions": list}).to_string());
        for (url, bytes) in FILES.lock().unwrap().iter() {
            self.fake.page(url, bytes.clone());
        }
    }

    fn put(&self, file: PathBuf, bytes: impl AsRef<[u8]>) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    }

    /// Lays the file of a loader, as `loaders::ready` does, with the libraries that
    /// its installer brings.
    fn lay(&self, version: &Value, brought: &[&str]) -> LoaderVersion {
        let id = version["id"].as_str().unwrap().to_owned();
        let file = self.minecraft().join(format!("versions/{id}/{id}.json"));
        self.put(file, version.to_string());
        for path in brought {
            self.put(self.minecraft().join("libraries").join(path), *path);
        }
        LoaderVersion {
            id,
            version: "1".to_owned(),
        }
    }
}

/// Every file that a version of the tests names, by its address.
static FILES: LazyLock<Mutex<BTreeMap<String, Vec<u8>>>> = LazyLock::new(Mutex::default);

/// Tells of a file at an address, and what a version file says of it.
fn file(url: &str, bytes: &[u8]) -> Value {
    let mut files = FILES.lock().unwrap();
    files.insert(url.to_owned(), bytes.to_vec());
    json!({"url": url, "sha1": sha1(bytes), "size": bytes.len()})
}

fn session() -> Session {
    Session {
        player: Player {
            name: "Friend".to_owned(),
            id: "0123456789abcdef0123456789abcdef".parse().unwrap(),
        },
        token: serde_json::from_value(TOKEN.into()).unwrap(),
        unsaved: false,
    }
}

fn sha1(bytes: impl AsRef<[u8]>) -> String {
    let digest = Sha1::digest(bytes.as_ref());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A library whose contents are its way from `libraries`.
fn library(name: &str, path: &str) -> Value {
    let mut artifact = file(&format!("{LIBRARIES}{path}"), path.as_bytes());
    artifact["path"] = path.into();
    json!({"name": name, "downloads": {"artifact": artifact}})
}

fn only_on(mut library: Value, system: &str) -> Value {
    library["rules"] = json!([{"action": "allow", "os": {"name": system}}]);
    library
}

fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, contents) in entries {
        let stored = SimpleFileOptions::default();
        zip.start_file(*name, stored).unwrap();
        zip.write_all(contents.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// A library of old that brings code of its own for Windows.
fn natives(name: &str, path: &str, entries: &[(&str, &str)]) -> Value {
    let mut windows = file(&format!("{LIBRARIES}{path}"), &zip_of(entries));
    windows["path"] = path.into();
    json!({
        "name": name,
        "downloads": {"classifiers": {"natives-windows": windows}},
        "extract": {"exclude": ["META-INF/"]},
        "natives": {"linux": "natives-linux", "windows": "natives-windows"},
    })
}

/// The index of the assets `id`, with these objects and flags.
fn index(id: &str, objects: &[(&str, &str)], flags: Value) -> Value {
    let mut listed = serde_json::Map::new();
    for (name, contents) in objects {
        let hash = sha1(contents);
        file(
            &format!("{OBJECTS}{}/{hash}", &hash[..2]),
            contents.as_bytes(),
        );
        listed.insert(
            (*name).to_owned(),
            json!({"hash": hash, "size": contents.len()}),
        );
    }
    let mut index = flags;
    index["objects"] = listed.into();
    let text = index.to_string();
    let url = format!(
        "https://piston-meta.mojang.com/v1/packages/{}/{id}.json",
        sha1(&text)
    );
    let mut index = file(&url, text.as_bytes());
    index["id"] = id.into();
    index
}

const OLD_LINE: &str = "--username ${auth_player_name} --version ${version_name} --gameDir ${game_directory} --assetsDir ${assets_root} --assetIndex ${assets_index_name} --uuid ${auth_uuid} --accessToken ${auth_access_token}";

/// The file of a version of the game: its arguments as Mojang writes them, and a few of
/// its libraries.
fn vanilla(game: &str) -> Value {
    let lwjgl = library(
        "org.lwjgl.lwjgl:lwjgl:2.9.4",
        "org/lwjgl/lwjgl/lwjgl/2.9.4/lwjgl-2.9.4.jar",
    );
    let mut on_all_but_mac = lwjgl.clone();
    on_all_but_mac["rules"] =
        json!([{"action": "allow"}, {"action": "disallow", "os": {"name": "osx"}}]);
    let old_natives = natives(
        "org.lwjgl.lwjgl:lwjgl-platform:2.9.4",
        "org/lwjgl/lwjgl/lwjgl-platform/2.9.4/lwjgl-platform-2.9.4-natives-windows.jar",
        &[
            ("META-INF/MANIFEST.MF", "no"),
            ("lwjgl64.dll", "native code"),
        ],
    );
    let mac = only_on(
        library(
            "ca.weblite:java-objc-bridge:1.0.0",
            "ca/weblite/java-objc-bridge/1.0.0/java-objc-bridge-1.0.0.jar",
        ),
        "osx",
    );
    let log4j = library(
        "org.apache.logging.log4j:log4j-core:2.8.1",
        "org/apache/logging/log4j/log4j-core/2.8.1/log4j-core-2.8.1.jar",
    );
    let new_natives = only_on(
        library(
            "org.lwjgl:lwjgl:3.4.3:natives-windows",
            "org/lwjgl/lwjgl/3.4.3/lwjgl-3.4.3-natives-windows.jar",
        ),
        "windows",
    );
    let quick = |feature: &str, option: &str, value: &str| json!({"rules": [{"action": "allow", "features": {feature: true}}], "value": [option, value]});
    let mut game_args: Vec<Value> = OLD_LINE.split(' ').map(Value::from).collect();
    let more: &[&str] = match game {
        "1.16.5" => &[
            "--userType",
            "${user_type}",
            "--versionType",
            "${version_type}",
        ],
        "1.20.1" => &[
            "--clientId",
            "${clientid}",
            "--xuid",
            "${auth_xuid}",
            "--userType",
            "${user_type}",
            "--versionType",
            "${version_type}",
        ],
        _ => &[
            "--clientId",
            "${clientid}",
            "--xuid",
            "${auth_xuid}",
            "--versionType",
            "${version_type}",
        ],
    };
    game_args.extend(more.iter().map(|it| Value::from(*it)));
    game_args.push(json!({"rules": [{"action": "allow", "features": {"is_demo_user": true}}], "value": "--demo"}));
    game_args.push(json!({"rules": [{"action": "allow", "features": {"has_custom_resolution": true}}], "value": ["--width", "${resolution_width}"]}));
    if game != "1.16.5" {
        game_args.extend([
            quick(
                "has_quick_plays_support",
                "--quickPlayPath",
                "${quickPlayPath}",
            ),
            quick(
                "is_quick_play_singleplayer",
                "--quickPlaySingleplayer",
                "${quickPlaySingleplayer}",
            ),
            quick(
                "is_quick_play_multiplayer",
                "--quickPlayMultiplayer",
                "${quickPlayMultiplayer}",
            ),
        ]);
    }
    let on =
        |os: Value, value: Value| json!({"rules": [{"action": "allow", "os": os}], "value": value});
    let mut jvm = vec![
        on(json!({"name": "osx"}), json!(["-XstartOnFirstThread"])),
        on(
            json!({"name": "windows"}),
            json!("-XX:HeapDumpPath=MojangTricks.heapdump"),
        ),
        on(json!({"arch": "x86"}), json!("-Xss1M")),
    ];
    let folder = if game == "26.4.1" {
        "${natives_directory}/java"
    } else {
        "${natives_directory}"
    };
    if game == "1.16.5" {
        jvm.push(on(
            json!({"name": "windows", "version": "^10\\."}),
            json!(["-Dos.name=Windows 10", "-Dos.version=10.0"]),
        ));
    }
    jvm.extend([
        json!(format!("-Djava.library.path={folder}")),
        json!("-Dminecraft.launcher.brand=${launcher_name}"),
        json!("-Dnobody.knows=[${nobody_knows}]"),
        json!("-cp"),
        json!("${classpath}"),
    ]);

    let (java, libraries, assets) = match game {
        "1.7.10" => (8, vec![on_all_but_mac, old_natives, mac], "1.7.10"),
        "1.12.2" => (8, vec![log4j, on_all_but_mac, old_natives, mac], "1.12"),
        "1.16.5" => (8, vec![log4j, mac], "1.16"),
        "1.20.1" => (17, vec![log4j, new_natives, mac], "5"),
        _ => (25, vec![log4j, new_natives, mac], "36"),
    };
    let mut version = json!({
        "id": game,
        "type": "release",
        "mainClass": "net.minecraft.client.main.Main",
        "javaVersion": {"majorVersion": java},
        "downloads": {"client": file(&format!("{DATA}{game}/client.jar"), game.as_bytes())},
        "assetIndex": index(
            assets,
            &[("a/sound.ogg", "a sound"), ("a/same.ogg", "a sound"), ("a/text.json", "a text")],
            json!({}),
        ),
        "libraries": libraries,
    });
    match game {
        "1.7.10" => {
            version["minecraftArguments"] = format!(
                "{OLD_LINE} --userProperties ${{user_properties}} --userType ${{user_type}}"
            )
            .into();
        }
        "1.12.2" => {
            version["minecraftArguments"] =
                format!("{OLD_LINE} --userType ${{user_type}} --versionType ${{version_type}}")
                    .into();
        }
        _ => version["arguments"] = json!({"game": game_args, "jvm": jvm}),
    }
    if game != "1.7.10" {
        let mut config = file(&format!("{DATA}log/client.xml"), b"<Configuration/>");
        config["id"] = "client-1.12.xml".into();
        version["logging"] = json!({"client": {
            "argument": "-Dlog4j.configurationFile=${path}", "file": config, "type": "log4j2-xml",
        }});
    }
    version
}

const LWJGL: &str = r"{mc}\libraries\org\lwjgl\lwjgl\lwjgl\2.9.4\lwjgl-2.9.4.jar";
const LOG4J: &str =
    r"{mc}\libraries\org\apache\logging\log4j\log4j-core\2.8.1\log4j-core-2.8.1.jar";
const NATIVES: &str = r"{mc}\libraries\org\lwjgl\lwjgl\3.4.3\lwjgl-3.4.3-natives-windows.jar";

/// What Java is told before 1.13, whose files do not say it.
fn old_jvm(id: &str, classpath: &str) -> String {
    format!(
        r"-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump
-Djava.library.path={{mc}}\natives\{id}
-Dminecraft.launcher.brand=oli-launcher
-Dminecraft.launcher.version={}
-Dminecraft.client.jar={{mc}}\versions\{id}\{id}.jar
-cp
{classpath};{{mc}}\versions\{id}\{id}.jar",
        env!("CARGO_PKG_VERSION")
    )
}

fn new_jvm(id: &str, between: &str, library_path: &str, classpath: &str) -> String {
    format!(
        r"-XX:HeapDumpPath=MojangTricks.heapdump{between}
-Djava.library.path={{mc}}\natives\{id}{library_path}
-Dminecraft.launcher.brand=oli-launcher
-Dnobody.knows=[]
-cp
{classpath};{{mc}}\versions\{id}\{id}.jar"
    )
}

const LOGGING: &str = r"-Dlog4j.configurationFile={mc}\assets\log_configs\client-1.12.xml
-Xmx1024M";

fn who(id: &str, assets: &str) -> String {
    format!(
        r"--username
Friend
--version
{id}
--gameDir
{{game}}
--assetsDir
{{mc}}\assets
--assetIndex
{assets}
--uuid
0123456789abcdef0123456789abcdef
--accessToken
{TOKEN}"
    )
}

const TO_SERVER: &str = "--server\n127.0.0.1\n--port\n25570";
const QUICKLY: &str = "--quickPlayMultiplayer\n127.0.0.1:25570";
const NOBODY: &str = "--clientId\n\n--xuid\n";
const MAIN: &str = "net.minecraft.client.main.Main";

#[tokio::test]
async fn each_version_gets_all_the_arguments_its_file_asks_for() {
    let expected = [
        (
            "1.7.10",
            8,
            [
                &old_jvm("1.7.10", LWJGL),
                "-Xmx1024M",
                MAIN,
                &who("1.7.10", "1.7.10"),
                "--userProperties\n{}\n--userType\nmsa",
                TO_SERVER,
            ]
            .join("\n"),
        ),
        (
            "1.12.2",
            8,
            [
                &old_jvm("1.12.2", &format!("{LOG4J};{LWJGL}")),
                LOGGING,
                MAIN,
                &who("1.12.2", "1.12"),
                "--userType\nmsa\n--versionType\nrelease",
                TO_SERVER,
            ]
            .join("\n"),
        ),
        (
            "1.16.5",
            8,
            [
                &new_jvm(
                    "1.16.5",
                    "\n-Dos.name=Windows 10\n-Dos.version=10.0",
                    "",
                    LOG4J,
                ),
                LOGGING,
                MAIN,
                &who("1.16.5", "1.16"),
                "--userType\nmsa\n--versionType\nrelease",
                TO_SERVER,
            ]
            .join("\n"),
        ),
        (
            "1.20.1",
            17,
            [
                &new_jvm("1.20.1", "", "", &format!("{LOG4J};{NATIVES}")),
                LOGGING,
                MAIN,
                &who("1.20.1", "5"),
                NOBODY,
                "--userType\nmsa\n--versionType\nrelease",
                QUICKLY,
            ]
            .join("\n"),
        ),
        (
            "26.4.1",
            25,
            [
                &new_jvm("26.4.1", "", "/java", &format!("{LOG4J};{NATIVES}")),
                LOGGING,
                MAIN,
                &who("26.4.1", "36"),
                NOBODY,
                "--versionType\nrelease",
                QUICKLY,
            ]
            .join("\n"),
        ),
    ];
    for (game, java, expected) in expected {
        let mut world = World::with(&[game]);
        let args = world.args(&world.launch(game)).await;
        assert_eq!(args, expected, "{game}");
        assert_eq!(*world.fake.majors.lock().unwrap(), [java], "{game}");
    }
}

/// The version files of the loaders, as their makers write them, with few libraries.
fn fabric(game: &str) -> Value {
    let asm = "org/ow2/asm/asm/9.10.1/asm-9.10.1.jar";
    let loader = "net/fabricmc/fabric-loader/0.20.1/fabric-loader-0.20.1.jar";
    for path in [asm, loader] {
        let url = format!("https://maven.fabricmc.net/{path}");
        file(&url, path.as_bytes());
        file(&format!("{url}.sha1"), sha1(path).as_bytes());
    }
    json!({
        "id": format!("fabric-loader-0.20.1-{game}"),
        "inheritsFrom": game,
        "type": "release",
        "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
        "arguments": {"game": [], "jvm": ["-DFabricMcEmu= net.minecraft.client.main.Main "]},
        "libraries": [
            {"name": "org.ow2.asm:asm:9.10.1", "url": "https://maven.fabricmc.net/",
             "sha1": sha1(asm), "size": asm.len()},
            {"name": "net.fabricmc:fabric-loader:0.20.1", "url": "https://maven.fabricmc.net/"},
        ],
    })
}

fn quilt(game: &str) -> Value {
    let loader = "org/quiltmc/quilt-loader/0.30.2/quilt-loader-0.30.2.jar";
    let url = format!("https://maven.quiltmc.org/repository/release/{loader}");
    file(&url, loader.as_bytes());
    file(&format!("{url}.sha1"), sha1(loader).as_bytes());
    json!({
        "id": format!("quilt-loader-0.30.2-{game}"),
        "inheritsFrom": game,
        "type": "release",
        "mainClass": "org.quiltmc.loader.impl.launch.knot.KnotClient",
        "arguments": {"game": [], "jvm": ["-XX:-UseBASE64Intrinsics"]},
        "libraries": [{"name": "org.quiltmc:quilt-loader:0.30.2",
                       "url": "https://maven.quiltmc.org/repository/release/"}],
    })
}

/// A library an installer has laid, some without an address.
fn brought(name: &str, path: &str) -> Value {
    json!({"name": name, "downloads": {"artifact": {
        "path": path, "url": "", "sha1": sha1(path), "size": path.len(),
    }}})
}

const FORGE_OLD: &str =
    "net/minecraftforge/forge/1.12.2-14.23.5.2864/forge-1.12.2-14.23.5.2864.jar";
const LOG4J_NEW: &str = "org/apache/logging/log4j/log4j-core/2.15.0/log4j-core-2.15.0.jar";
const BOOT: &str = "cpw/mods/bootstraplauncher/1.1.2/bootstraplauncher-1.1.2.jar";

fn forge_old() -> Value {
    json!({
        "id": "1.12.2-forge-14.23.5.2864",
        "inheritsFrom": "1.12.2",
        "type": "release",
        "logging": {},
        "mainClass": "net.minecraft.launchwrapper.Launch",
        "minecraftArguments": format!("{OLD_LINE} --userType ${{user_type}} --tweakClass net.minecraftforge.fml.common.launcher.FMLTweaker --versionType Forge"),
        "libraries": [
            brought("net.minecraftforge:forge:1.12.2-14.23.5.2864", FORGE_OLD),
            brought("org.apache.logging.log4j:log4j-core:2.15.0", LOG4J_NEW),
        ],
    })
}

fn boot_args(ignored: &str) -> Value {
    json!([
        format!("-DignoreList=asm,{ignored},${{version_name}}.jar"),
        "-DlibraryDirectory=${library_directory}",
        "-p",
        "${library_directory}/a.jar${classpath_separator}${library_directory}/b.jar",
        "--add-modules",
        "ALL-MODULE-PATH",
    ])
}

fn forge() -> Value {
    json!({
        "id": "1.20.1-forge-47.4.32",
        "inheritsFrom": "1.20.1",
        "type": "release",
        "logging": {},
        "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher",
        "arguments": {
            "game": ["--launchTarget", "forgeclient", "--fml.forgeVersion", "47.4.32"],
            "jvm": boot_args("forge-"),
        },
        "libraries": [brought("cpw.mods:bootstraplauncher:1.1.2", BOOT)],
    })
}

fn neoforge() -> Value {
    json!({
        "id": "neoforge-26.4.1.7-beta",
        "inheritsFrom": "26.4.1",
        "type": "release",
        "mainClass": "net.neoforged.fml.startup.Client",
        "arguments": {
            "game": ["--fml.neoForgeVersion", "26.4.1.7-beta"],
            "jvm": boot_args("neoforge-"),
        },
        // As NeoForge writes some of its names.
        "libraries": [brought("cpw.mods:bootstraplauncher:1.1.2@jar", BOOT)],
    })
}

fn boot_line(id: &str, ignored: &str) -> String {
    format!(
        r"-DignoreList=asm,{ignored},{id}.jar
-DlibraryDirectory={{mc}}\libraries
-p
{{mc}}\libraries/a.jar;{{mc}}\libraries/b.jar
--add-modules
ALL-MODULE-PATH"
    )
}

#[tokio::test]
async fn each_loader_is_put_before_the_game_it_is_built_on() {
    let lib = |path: &str| format!(r"{{mc}}\libraries\{}", path.replace('/', r"\"));
    let mojang = format!("{LOG4J};{NATIVES}");
    let fabric_path = format!(
        "{};{};{mojang}",
        lib("org/ow2/asm/asm/9.10.1/asm-9.10.1.jar"),
        lib("net/fabricmc/fabric-loader/0.20.1/fabric-loader-0.20.1.jar"),
    );
    let quilt_path = format!(
        "{};{mojang}",
        lib("org/quiltmc/quilt-loader/0.30.2/quilt-loader-0.30.2.jar")
    );
    let boot_path = format!("{};{mojang}", lib(BOOT));
    let cases = [
        (
            "26.4.1",
            fabric("26.4.1"),
            vec![],
            [
                &new_jvm("fabric-loader-0.20.1-26.4.1", "", "/java", &fabric_path),
                "-DFabricMcEmu= net.minecraft.client.main.Main ",
                LOGGING,
                "net.fabricmc.loader.impl.launch.knot.KnotClient",
                &who("fabric-loader-0.20.1-26.4.1", "36"),
                NOBODY,
                "--versionType\nrelease",
                QUICKLY,
            ]
            .join("\n"),
        ),
        (
            "1.20.1",
            quilt("1.20.1"),
            vec![],
            [
                &new_jvm("quilt-loader-0.30.2-1.20.1", "", "", &quilt_path),
                "-XX:-UseBASE64Intrinsics",
                LOGGING,
                "org.quiltmc.loader.impl.launch.knot.KnotClient",
                &who("quilt-loader-0.30.2-1.20.1", "5"),
                NOBODY,
                "--userType\nmsa\n--versionType\nrelease",
                QUICKLY,
            ]
            .join("\n"),
        ),
        (
            "1.12.2",
            forge_old(),
            vec![FORGE_OLD, LOG4J_NEW],
            [
                // Of the two of one library, the loader's.
                &old_jvm(
                    "1.12.2-forge-14.23.5.2864",
                    &format!("{};{};{LWJGL}", lib(FORGE_OLD), lib(LOG4J_NEW)),
                ),
                LOGGING,
                "net.minecraft.launchwrapper.Launch",
                &who("1.12.2-forge-14.23.5.2864", "1.12"),
                "--userType\nmsa\n--tweakClass\nnet.minecraftforge.fml.common.launcher.FMLTweaker\n--versionType\nForge",
                TO_SERVER,
            ]
            .join("\n"),
        ),
        (
            "1.20.1",
            forge(),
            vec![BOOT],
            [
                &new_jvm("1.20.1-forge-47.4.32", "", "", &boot_path),
                &boot_line("1.20.1-forge-47.4.32", "forge-"),
                LOGGING,
                "cpw.mods.bootstraplauncher.BootstrapLauncher",
                &who("1.20.1-forge-47.4.32", "5"),
                NOBODY,
                "--userType\nmsa\n--versionType\nrelease",
                QUICKLY,
                "--launchTarget\nforgeclient\n--fml.forgeVersion\n47.4.32",
            ]
            .join("\n"),
        ),
        (
            "26.4.1",
            neoforge(),
            vec![BOOT],
            [
                &new_jvm("neoforge-26.4.1.7-beta", "", "/java", &boot_path),
                &boot_line("neoforge-26.4.1.7-beta", "neoforge-"),
                LOGGING,
                "net.neoforged.fml.startup.Client",
                &who("neoforge-26.4.1.7-beta", "36"),
                NOBODY,
                "--versionType\nrelease",
                QUICKLY,
                "--fml.neoForgeVersion\n26.4.1.7-beta",
            ]
            .join("\n"),
        ),
    ];
    for (game, loader, laid, expected) in cases {
        let mut world = World::with(&[game]);
        let mut launch = world.launch(game);
        launch.loader = Some(world.lay(&loader, &laid));
        let args = world.args(&launch).await;
        let id = loader["id"].as_str().unwrap();
        assert_eq!(args, expected, "{id}");
        // The loaders know the game by the name of the version.
        let jar = world.minecraft().join(format!("versions/{id}/{id}.jar"));
        assert_eq!(fs::read_to_string(jar).unwrap(), game);
    }
}

#[tokio::test]
async fn an_old_game_keeps_its_own_words_for_java_beside_those_of_a_loader() {
    let mut loader = forge_old();
    // Also one that brings a class path of its own, which would take the place of ours.
    loader["arguments"] = json!({"jvm": [
        "-Dof.the.loader=1", "-cp", "a.jar", "--class-path=b.jar", "-classpath", "${classpath}",
    ]});
    let mut world = World::with(&["1.12.2"]);
    let mut launch = world.launch("1.12.2");
    launch.loader = Some(world.lay(&loader, &[FORGE_OLD, LOG4J_NEW]));
    let args = world.args(&launch).await;
    let lib = |path: &str| format!(r"{{mc}}\libraries\{}", path.replace('/', r"\"));
    let expected = [
        &old_jvm(
            "1.12.2-forge-14.23.5.2864",
            &format!("{};{};{LWJGL}", lib(FORGE_OLD), lib(LOG4J_NEW)),
        ),
        "-Dof.the.loader=1",
        LOGGING,
        "net.minecraft.launchwrapper.Launch\n",
    ]
    .join("\n");
    assert!(args.starts_with(&expected), "{args}");
}

#[tokio::test]
async fn a_library_can_bring_a_file_and_code_of_its_own() {
    let mut version = vanilla("1.12.2");
    let mut both = natives(
        "com.mojang:text2speech:1.10.3",
        "com/mojang/text2speech/1.10.3/text2speech-1.10.3-natives-windows.jar",
        &[("speech.dll", "speaks")],
    );
    let plain = library(
        "com.mojang:text2speech:1.10.3",
        "com/mojang/text2speech/1.10.3/text2speech-1.10.3.jar",
    );
    both["downloads"]["artifact"] = plain["downloads"]["artifact"].clone();
    version["libraries"].as_array_mut().unwrap().push(both);
    let mut world = World::new();
    world.publish(vec![version]);
    let args = world.args(&world.launch("1.12.2")).await;
    let jar = r"{mc}\libraries\com\mojang\text2speech\1.10.3\text2speech-1.10.3.jar;";
    assert!(args.contains(jar), "{args}");
    let natives = world.minecraft().join("natives/1.12.2");
    assert_eq!(
        fs::read_to_string(natives.join("speech.dll")).unwrap(),
        "speaks"
    );
}

#[tokio::test]
async fn a_loader_takes_the_place_of_a_library_only_with_a_file_of_its_own() {
    let mut loader = forge_old();
    let libraries = loader["libraries"].as_array_mut().unwrap();
    // Nothing for this PC, and only the file of one that also has code.
    libraries.push(json!({
        "name": "org.lwjgl.lwjgl:lwjgl:9",
        "downloads": {},
        "natives": {"osx": "natives-osx"},
    }));
    libraries.push(brought(
        "org.lwjgl.lwjgl:lwjgl-platform:9",
        "org/lwjgl/lwjgl/lwjgl-platform/9/lwjgl-platform-9.jar",
    ));
    let mut world = World::with(&["1.12.2"]);
    let mut launch = world.launch("1.12.2");
    let laid = [
        FORGE_OLD,
        LOG4J_NEW,
        "org/lwjgl/lwjgl/lwjgl-platform/9/lwjgl-platform-9.jar",
    ];
    launch.loader = Some(world.lay(&loader, &laid));
    let args = world.args(&launch).await;
    assert!(args.contains(LWJGL), "{args}");
    assert!(args.contains(r"\lwjgl-platform-9.jar"), "{args}");
    let natives = world
        .minecraft()
        .join("natives")
        .join("1.12.2-forge-14.23.5.2864");
    assert!(natives.join("lwjgl64.dll").exists());
}

#[tokio::test]
async fn code_for_other_processors_stays_out() {
    let mut version = vanilla("26.4.1");
    for kind in ["natives-windows-arm64", "natives-windows-x86"] {
        let path = format!("org/lwjgl/lwjgl/3.4.3/lwjgl-3.4.3-{kind}.jar");
        let other = library(&format!("org.lwjgl:lwjgl:3.4.3:{kind}"), &path);
        let libraries = version["libraries"].as_array_mut().unwrap();
        libraries.push(only_on(other, "windows"));
    }
    let mut world = World::new();
    world.publish(vec![version]);
    let launch = world.launch("26.4.1");
    let args = world.args(&launch).await;
    assert!(args.contains(NATIVES), "{args}");
    assert!(!args.contains("arm64") && !args.contains("x86"), "{args}");
}

#[tokio::test]
async fn a_loader_that_is_not_there_or_not_of_this_game_is_not_started() {
    let mut world = World::with(&["1.20.1", "26.4.1"]);
    let mut launch = world.launch("26.4.1");
    for id in ["nobody", r"..\..\x", "../x", "a/b", ""] {
        let version = "1".to_owned();
        launch.loader = Some(LoaderVersion {
            id: id.to_owned(),
            version,
        });
        let refused = world.ready(&launch).await.err();
        assert!(matches!(refused, Some(Error::NoVersion)), "{id}");
    }
    launch.loader = Some(world.lay(&fabric("1.20.1"), &[]));
    let refused = world.ready(&launch).await.err();
    assert!(matches!(refused, Some(Error::NoVersion)), "{refused:?}");
    // One an installer should have brought.
    launch.loader = Some(world.lay(&neoforge(), &[]));
    let refused = world.ready(&launch).await.err();
    assert!(matches!(refused, Some(Error::BadVersion(_))), "{refused:?}");
    for game in ["1.99", "..", "a/b"] {
        let refused = world.ready(&world.launch(game)).await.err();
        assert!(
            matches!(
                refused,
                Some(Error::Core(mcsm_core::Error::UnknownVersion(_)))
            ),
            "{game}"
        );
    }
}

/// All files under a folder, with their contents and when they were written.
fn all(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let written = path.metadata().unwrap().modified().unwrap();
                found.insert(path.clone(), (fs::read(&path).unwrap(), written));
            }
        }
    }
    found
}

#[tokio::test]
async fn what_the_friend_has_is_copied_if_it_fits_and_stays_as_it_was() {
    let mut world = World::with(&["26.4.1"]);
    let theirs = world.theirs();
    let version = vanilla("26.4.1").to_string();
    world.put(theirs.join("versions/26.4.1/26.4.1.json"), version);
    world.put(theirs.join("versions/26.4.1/26.4.1.jar"), "26.4.1");
    let natives = "org/lwjgl/lwjgl/3.4.3/lwjgl-3.4.3-natives-windows.jar";
    world.put(theirs.join("libraries").join(natives), natives);
    // As long as the right one.
    let log4j = "org/apache/logging/log4j/log4j-core/2.8.1/log4j-core-2.8.1.jar";
    let changed = "x".repeat(log4j.len());
    world.put(theirs.join("libraries").join(log4j), changed);
    let sound = sha1("a sound");
    let object = format!("assets/objects/{}/{sound}", &sound[..2]);
    world.put(theirs.join(object), "a sound");
    world.put(theirs.join("launcher_accounts.json"), "never opened");
    let before = all(&theirs);

    let launch = world.launch("26.4.1");
    let told = world.need(&launch).await.unwrap();
    world.fake.asked();
    let args = world.args(&launch).await;

    assert!(args.contains("--quickPlayMultiplayer"));
    assert_eq!(all(&theirs), before);
    let text = sha1("a text");
    let mut fetched = vec![
        MANIFEST.to_owned(),
        format!("{LIBRARIES}{log4j}"),
        format!("{OBJECTS}{}/{text}", &text[..2]),
        format!("{DATA}log/client.xml"),
    ];
    fetched.sort();
    assert_eq!(world.fake.asked(), fetched);
    // The one that is as long as the right one is only found when it is read.
    let bytes = ("a text".len() + "<Configuration/>".len()) as u64;
    assert_eq!(
        told,
        Need {
            bytes,
            files: 2,
            java: 0
        }
    );
    let ours = world.minecraft().join("libraries").join(log4j);
    assert_eq!(fs::read_to_string(ours).unwrap(), log4j);
}

#[tokio::test]
async fn what_is_there_is_not_fetched_again_and_what_broke_is() {
    let mut world = World::with(&["1.20.1"]);
    let mut launch = world.launch("1.20.1");
    launch.loader = Some(world.lay(&quilt("1.20.1"), &[]));
    world.ready(&launch).await.unwrap();
    // One object for two names, which is one file.
    let all_asked = world.fake.asked();
    let mut once = all_asked.clone();
    once.dedup();
    assert_eq!(all_asked, once);
    assert_eq!(
        world.need(&launch).await.unwrap(),
        Need {
            bytes: 0,
            files: 0,
            java: 0
        }
    );
    world.ready(&launch).await.unwrap();
    assert_eq!(world.fake.asked(), [MANIFEST, MANIFEST]);

    let loader = "org/quiltmc/quilt-loader/0.30.2/quilt-loader-0.30.2.jar";
    let broken = [
        "versions/1.20.1/1.20.1.json".to_owned(),
        "versions/1.20.1/1.20.1.jar".to_owned(),
        "assets/indexes/5.json".to_owned(),
        format!("libraries/{loader}"),
    ];
    for file in &broken {
        let file = world.minecraft().join(file);
        let before = fs::read(&file).unwrap();
        fs::write(&file, "x".repeat(before.len())).unwrap();
        world.ready(&launch).await.unwrap();
        assert_eq!(fs::read(&file).unwrap(), before, "{file:?}");
    }
    // Also the jar the loader knows the game by.
    let name = "quilt-loader-0.30.2-1.20.1";
    let jar = world
        .minecraft()
        .join(format!("versions/{name}/{name}.jar"));
    fs::write(&jar, "x").unwrap();
    world.ready(&launch).await.unwrap();
    assert_eq!(fs::read_to_string(&jar).unwrap(), "1.20.1");
}

#[tokio::test]
async fn a_game_that_is_all_there_starts_without_the_list_of_the_versions() {
    let mut world = World::with(&["26.4.1", "1.20.1"]);
    let launch = world.launch("26.4.1");
    world.ready(&launch).await.unwrap();
    // Mojang's list cannot be had, and nothing else either.
    let pages = std::mem::take(&mut *world.fake.pages.lock().unwrap());
    world.fake.asked();

    let need = world.need(&launch).await.unwrap();
    assert_eq!((need.bytes, need.files), (0, 0));
    let args = world.args(&launch).await;
    assert!(args.contains("--quickPlayMultiplayer"), "{args}");
    assert_eq!(world.fake.asked(), [MANIFEST, MANIFEST]);

    // A version that never came is told as before, and so is a file that is none, or of
    // another version.
    let offline = |refused: Option<Error>| {
        let is_it = matches!(
            refused,
            Some(Error::Core(mcsm_core::Error::HttpStatus(404)))
        );
        assert!(is_it, "{refused:?}");
    };
    offline(world.ready(&world.launch("1.20.1")).await.err());
    let file = world.minecraft().join("versions/26.4.1/26.4.1.json");
    let right = fs::read(&file).unwrap();
    for text in ["{", &vanilla("1.20.1").to_string()] {
        fs::write(&file, text).unwrap();
        offline(world.ready(&launch).await.err());
    }
    fs::write(&file, right).unwrap();

    // What it names is looked at as always.
    let jar = world.minecraft().join("versions/26.4.1/26.4.1.jar");
    fs::write(&jar, "x").unwrap();
    offline(world.ready(&launch).await.err());

    // Whoever stops is not taken for one without the net.
    *world.fake.pages.lock().unwrap() = pages;
    world.ready(&launch).await.unwrap();
    world.cancel.cancel();
    let stopped = world.ready(&launch).await.err();
    assert!(
        matches!(stopped, Some(Error::Core(mcsm_core::Error::Cancelled))),
        "{stopped:?}"
    );
}

#[tokio::test]
async fn a_file_with_another_hash_is_not_put_in_place() {
    let log4j = "org/apache/logging/log4j/log4j-core/2.8.1/log4j-core-2.8.1.jar";
    let index = vanilla("26.4.1")["assetIndex"]["url"].clone();
    for (url, place) in [
        (
            "https://piston-meta.mojang.com/v1/26.4.1.json".to_owned(),
            "versions/26.4.1/26.4.1.json".to_owned(),
        ),
        (
            format!("{DATA}26.4.1/client.jar"),
            "versions/26.4.1/26.4.1.jar".to_owned(),
        ),
        (format!("{LIBRARIES}{log4j}"), format!("libraries/{log4j}")),
        (
            index.as_str().unwrap().to_owned(),
            "assets/indexes/36.json".to_owned(),
        ),
    ] {
        let mut world = World::with(&["26.4.1"]);
        world.fake.page(&url, "of someone else");
        let refused = world.ready(&world.launch("26.4.1")).await.err();
        assert!(
            matches!(
                refused,
                Some(Error::Core(mcsm_core::Error::HashMismatch { .. }))
            ),
            "{url}: {refused:?}"
        );
        assert!(!world.minecraft().join(place).exists(), "{url}");
    }
}

#[tokio::test]
async fn what_came_before_a_stop_is_not_fetched_again() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    let client = format!("{DATA}26.4.1/client.jar");
    *world.fake.hangs.lock().unwrap() = Some(client.clone());
    let cancel = world.cancel.clone();
    let fake = world.fake.clone();
    let sound = sha1("a sound");
    let object = world
        .minecraft()
        .join(format!("assets/objects/{}/{sound}", &sound[..2]));
    let asked = client.clone();
    let stop = tokio::spawn(async move {
        while !(object.exists() && fake.asked.lock().unwrap().contains(&asked)) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cancel.cancel();
    });
    let stopped = world.ready(&launch).await.err();
    stop.await.unwrap();
    assert!(
        matches!(stopped, Some(Error::Core(mcsm_core::Error::Cancelled))),
        "{stopped:?}"
    );

    world.fake.asked();
    world.cancel = CancellationToken::new();
    *world.fake.hangs.lock().unwrap() = None;
    world.ready(&launch).await.unwrap();
    let asked = world.fake.asked();
    assert!(asked.contains(&client));
    assert!(!asked.iter().any(|url| url.contains(&sound)), "{asked:?}");
}

#[tokio::test]
async fn a_game_that_was_stopped_is_not_ready() {
    let mut world = World::with(&["1.12.2"]);
    let launch = world.launch("1.12.2");
    *world.fake.stops_at_java.lock().unwrap() = Some(world.cancel.clone());
    let stopped = world.ready(&launch).await.err();
    assert!(
        matches!(stopped, Some(Error::Core(mcsm_core::Error::Cancelled))),
        "{stopped:?}"
    );
    assert!(!world.minecraft().join("natives").exists());
}

#[tokio::test]
async fn a_command_that_windows_does_not_take_is_told_as_such() {
    let mut version = vanilla("1.12.2");
    for number in 0..400 {
        let path = format!("a/{}/1/{number}.jar", "long".repeat(20));
        let more = library(&format!("a:lib{number}:1"), &path);
        version["libraries"].as_array_mut().unwrap().push(more);
    }
    let mut world = World::new();
    world.publish(vec![version]);
    let ready = world.ready(&world.launch("1.12.2")).await.unwrap();
    let refused = world.start().start(&ready, &session()).await.err();
    assert!(matches!(refused, Some(Error::TooLong)), "{refused:?}");
    assert!(world.start().running().is_none());
}

#[tokio::test]
async fn a_file_at_an_address_of_nobody_we_know_is_not_asked_for() {
    let bad = [
        "https://evil.example/a.jar",
        "http://libraries.minecraft.net/a.jar",
        "https://libraries.minecraft.net@evil.example/a.jar",
        "https://user@libraries.minecraft.net/a.jar",
        "https://libraries.minecraft.net:8443/a.jar",
        "https://notminecraft.net/a.jar",
        "https://minecraft.net.evil.example/a.jar",
        // A loader's own host has nothing for the game itself.
        "https://maven.fabricmc.net/a.jar",
        "file:///C:/a.jar",
        "a.jar",
    ];
    let places = [
        "/downloads/client/url",
        "/libraries/0/downloads/artifact/url",
        "/assetIndex/url",
        "/logging/client/file/url",
    ];
    for url in bad {
        for place in places {
            let mut world = World::new();
            let mut version = vanilla("26.4.1");
            *version.pointer_mut(place).unwrap() = url.into();
            world.publish(vec![version]);
            world.fake.page(url, "anything");
            let refused = world.ready(&world.launch("26.4.1")).await.err();
            assert!(
                matches!(refused, Some(Error::BadVersion(_))),
                "{place} {url}: {refused:?}"
            );
            assert!(!world.fake.asked().iter().any(|asked| asked == url));
        }
    }
    let mut world = World::new();
    let manifest = json!({"versions": [{"id": "26.4.1", "url": bad[0], "sha1": sha1("x")}]});
    world.fake.page(MANIFEST, manifest.to_string());
    let refused = world.ready(&world.launch("26.4.1")).await.err();
    assert!(matches!(refused, Some(Error::BadVersion(_))), "{refused:?}");
    assert_eq!(world.fake.asked(), [MANIFEST]);
}

#[tokio::test]
async fn no_name_in_a_version_file_leads_out_of_its_folder() {
    let mut cases = Vec::new();
    for name in [
        "../../../out",
        r"..\..\..\out",
        "C:/out",
        "/out",
        "a/../../out",
        "con",
    ] {
        for place in [
            "/libraries/0/downloads/artifact/path",
            "/libraries/2/downloads/classifiers/natives-windows/path",
            "/assetIndex/id",
            "/logging/client/file/id",
        ] {
            let mut version = vanilla("1.12.2");
            *version.pointer_mut(place).unwrap() = name.into();
            cases.push((format!("{place} {name}"), version));
        }
        // What is in a library with code of its own, and in an old index of assets.
        let mut version = vanilla("1.12.2");
        // Each at a way of its own, as their contents differ.
        let path = format!("a/b/{}/b.jar", sha1(name));
        version["libraries"][2] = natives("a:b:1", &path, &[(name, "out")]);
        cases.push((format!("in natives {name}"), version));
        for flag in ["virtual", "map_to_resources"] {
            let mut version = vanilla("1.7.10");
            version["assetIndex"] = index("old", &[(name, "out")], json!({flag: true}));
            cases.push((format!("{flag} {name}"), version));
        }
    }
    for (case, version) in cases {
        let mut world = World::new();
        let game = version["id"].as_str().unwrap().to_owned();
        world.publish(vec![version]);
        let refused = world.ready(&world.launch(&game)).await.err();
        assert!(
            matches!(refused, Some(Error::BadVersion(_) | Error::BadLoader(_))),
            "{case}: {refused:?}"
        );
        let out = all(world._temp.path());
        assert!(
            !out.keys().any(|path| path.ends_with("out")),
            "{case}: {out:?}"
        );
    }
}

#[tokio::test]
async fn code_of_old_libraries_lies_unpacked_without_what_is_not_wanted() {
    let mut world = World::with(&["1.12.2"]);
    let launch = world.launch("1.12.2");
    world.ready(&launch).await.unwrap();
    let folder = world.minecraft().join("natives/1.12.2");
    let names: Vec<PathBuf> = all(&folder).into_keys().collect();
    assert_eq!(names, [folder.join("lwjgl64.dll")]);
    // One that broke is mended.
    fs::write(&names[0], "x").unwrap();
    world.ready(&launch).await.unwrap();
    assert_eq!(fs::read_to_string(&names[0]).unwrap(), "native code");
}

#[tokio::test]
async fn the_assets_of_the_oldest_versions_lie_where_these_look() {
    for (flag, place) in [
        ("virtual", "minecraft/assets/virtual/old"),
        ("map_to_resources", "game/resources"),
    ] {
        let mut version = vanilla("1.7.10");
        version["assetIndex"] = index("old", &[("a/sound.ogg", "a sound")], json!({flag: true}));
        version["minecraftArguments"] =
            "${auth_player_name} ${auth_session} --assetsDir ${game_assets}".into();
        let mut world = World::new();
        world.publish(vec![version]);
        let args = world.args(&world.launch("1.7.10")).await;
        let folder = world.root.join(place.replace('/', r"\"));
        assert_eq!(
            fs::read_to_string(folder.join("a/sound.ogg")).unwrap(),
            "a sound"
        );
        let folder = match flag {
            "virtual" => r"{mc}\assets\virtual\old",
            _ => r"{game}\resources",
        };
        let expected = format!(
            "{MAIN}\nFriend\ntoken:{TOKEN}:0123456789abcdef0123456789abcdef\n--assetsDir\n{folder}\n{TO_SERVER}"
        );
        assert!(args.ends_with(&expected), "{args}");
    }
}

#[tokio::test]
async fn folders_with_korean_letters_and_spaces_arrive_whole() {
    // Java takes an argument file to be in the code page of Windows.
    if ![949, 65001].contains(&unsafe { windows_sys::Win32::Globalization::GetACP() }) {
        return;
    }
    // One with Java's own files, and one of before.
    for game in ["26.4.1", "1.12.2"] {
        let mut world = World::named("친구의 폴더 ' # %TEMP%");
        world.publish(vec![vanilla(game)]);
        let args = world.args(&world.launch(game)).await;
        assert!(
            args.contains(&format!(r";{{mc}}\versions\{game}\{game}.jar")),
            "{args}"
        );
        assert!(args.contains("--gameDir\n{game}\n"), "{args}");
        assert!(!args.contains(world.root.to_str().unwrap()), "{args}");
    }
}

#[tokio::test]
async fn a_folder_that_java_cannot_be_told_is_refused() {
    let mut world = World::named("\u{1f600}");
    world.publish(vec![vanilla("26.4.1")]);
    if unsafe { windows_sys::Win32::Globalization::GetACP() } == 65001 {
        return;
    }
    // Another folder for the game would not help: all else lies in that of the launcher.
    let refused = world.ready(&world.launch("26.4.1")).await.err();
    assert!(matches!(refused, Some(Error::BadHome)), "{refused:?}");
    let mut world = World::with(&["26.4.1"]);
    let mut launch = world.launch("26.4.1");
    launch.game_dir = world.root.join("\u{1f600}");
    let refused = world.ready(&launch).await.err();
    assert!(matches!(refused, Some(Error::BadFolder)), "{refused:?}");
    let mut world = World::with(&["26.4.1"]);
    let mut launch = world.launch("26.4.1");
    launch.game_dir = "games".into();
    let refused = world.ready(&launch).await.err();
    assert!(matches!(refused, Some(Error::BadFolder)), "{refused:?}");
}

#[tokio::test]
async fn options_that_run_programs_or_undo_ours_are_left_out() {
    let bad = [
        "-javaagent:a.jar",
        "-agentlib:jdwp",
        "-agentpath:a.dll",
        "-Xrunjdwp",
        "-Xbootclasspath/a:a.jar",
        "-XX:OnError=calc",
        "-XX:OnOutOfMemoryError=calc",
        "-XX:Flags=a",
        "-XX:VMOptionsFile=a",
        "@file",
        "-jar",
        "-cp",
        "--module-path=a",
        "--patch-module=a=b",
        "a.Main",
        "",
        "-Da=b\nc",
        "-Xmx8G",
        "-XX:MaxHeapSize=8G",
        "-D\u{1f600}=1",
    ];
    let good = [
        "-XX:+UseZGC",
        "-Dname=two words",
        "-Dquote=a\"b",
        "-Dtoken=${auth_access_token}",
        "-Dend=a b\\",
        "--add-opens=java.base/java.lang=ALL-UNNAMED",
    ];
    for game in ["26.4.1", "1.12.2"] {
        let mut world = World::with(&[game]);
        let mut launch = world.launch(game);
        let all = bad.iter().chain(&good).map(|it| it.to_string());
        launch.jvm = Options::OfFriend(all.collect());
        let ready = world.ready(&launch).await.unwrap();
        if unsafe { windows_sys::Win32::Globalization::GetACP() } != 65001 {
            assert_eq!(ready.left_out, bad, "{game}");
        }
        let args = world.args(&launch).await;
        let ours = format!("\n-Xmx1024M\n{}\n{MAIN}\n", good.join("\n"));
        assert!(args.contains(&ours), "{args}");
    }
}

/// The version file of `game` with a list of options as 26.4.1 has one.
fn with_list(game: &str) -> Value {
    let mut version = vanilla(game);
    version["arguments"]["default-user-jvm"] = json!([{"value": [
        "-XX:MaxRAMPercentage=25",
        "-XX:+UseCompactObjectHeaders",
        "-XX:+UseStringDeduplication",
    ]}]);
    version
}

#[tokio::test]
async fn the_options_that_mojang_lists_come_before_ours_and_the_friends() {
    let mut world = World::new();
    world.publish(vec![with_list("26.4.1")]);
    let mut launch = world.launch("26.4.1");
    launch.jvm = Options::OfFriend(vec!["-XX:-UseStringDeduplication".to_owned()]);
    let listed = "\n-XX:+UseCompactObjectHeaders\n-XX:+UseStringDeduplication\n-Xmx1024M\n\
                  -XX:-UseStringDeduplication\nnet.";
    let args = world.args(&launch).await;
    assert!(args.contains(listed), "{args}");
    assert!(!args.contains("RAMPercentage"), "{args}");
    // With a loader too.
    launch.loader = Some(world.lay(&fabric("26.4.1"), &[]));
    let args = world.args(&launch).await;
    assert!(args.contains(listed), "{args}");
    // And whoever names a collector has none of what belongs to one.
    launch.jvm = Options::OfManager(vec!["-XX:+UseZGC".to_owned()]);
    let args = world.args(&launch).await;
    let named = "\n-XX:+UseCompactObjectHeaders\n-Xmx1024M\n-XX:+UseZGC\nnet.";
    assert!(args.contains(named), "{args}");
}

#[tokio::test]
async fn a_list_of_options_is_for_the_java_that_the_version_asks_for() {
    let mut world = World::new();
    let mut version = with_list("26.4.1");
    version.as_object_mut().unwrap().remove("javaVersion");
    world.publish(vec![version]);
    // Then it is started with Java 8, as those of before it was told.
    let launch = world.launch("26.4.1");
    let args = world.args(&launch).await;
    assert!(!args.contains("-XX:+Use"), "{args}");
    // One that cannot be read is none, and keeps no game from starting.
    let mut world = World::new();
    let mut version = vanilla("26.4.1");
    version["arguments"]["default-user-jvm"] = json!({"a": 1});
    world.publish(vec![version]);
    let launch = world.launch("26.4.1");
    let args = world.args(&launch).await;
    assert!(!args.contains("-XX:+Use"), "{args}");
}

#[tokio::test]
async fn of_a_manager_only_what_is_known_is_given() {
    let bad = [
        "-Dname=value",
        "-Djava.net.preferIPv4Stack=true",
        "-Xlog:gc",
        "--add-opens=java.base/java.lang=ALL-UNNAMED",
        "-XX:ErrorFile=a",
        "-Dfml.queryResult=confirm",
        "-Dfml.doNotBackup=true",
        // The memory is a field of its own.
        "-XX:SoftMaxHeapSize=2G",
    ];
    let good = ["-XX:+UseZGC", "-Dfml.readTimeout=180"];
    let mut world = World::with(&["26.4.1"]);
    let mut launch = world.launch("26.4.1");
    let all = bad.iter().chain(&good).map(|it| it.to_string());
    launch.jvm = Options::OfManager(all.collect());
    assert_eq!(world.ready(&launch).await.unwrap().left_out, bad);
    let args = world.args(&launch).await;
    let ours = format!("\n-Xmx1024M\n{}\n{MAIN}\n", good.join("\n"));
    assert!(args.contains(&ours), "{args}");
}

#[tokio::test]
async fn an_address_of_the_new_family_is_written_as_each_way_wants_it() {
    let mut world = World::with(&["26.4.1", "1.16.5"]);
    for (game, told) in [
        ("26.4.1", "--quickPlayMultiplayer\n[::1]:25565"),
        ("1.16.5", "--server\n::1\n--port\n25565"),
    ] {
        let mut launch = world.launch(game);
        launch.address = Some("[::1]:25565".parse().unwrap());
        let args = world.args(&launch).await;
        assert!(args.ends_with(told), "{args}");
    }
}

#[tokio::test]
async fn where_a_game_goes_can_be_told_after_it_was_made_ready() {
    let mut world = World::with(&["26.4.1", "1.16.5"]);
    for (game, told) in [
        ("26.4.1", "--quickPlayMultiplayer\n10.0.0.7:1234"),
        ("1.16.5", "--server\n10.0.0.7\n--port\n1234"),
    ] {
        world.orders("args\nexit=0");
        let mut ready = world.ready(&world.launch(game)).await.unwrap();
        ready.join("10.0.0.7:1234".parse().unwrap());
        let mut running = world.start().start(&ready, &session()).await.unwrap();
        assert_eq!(running.ended().await, Ended::Fine);
        let args = fs::read_to_string(world.game().join("args.txt")).unwrap();
        assert!(args.ends_with(told), "{args}");
    }
}

#[tokio::test]
async fn without_an_address_no_server_is_joined() {
    let mut world = World::with(&["26.4.1", "1.16.5"]);
    for (game, end) in [
        ("26.4.1", "--versionType\nrelease"),
        ("1.16.5", "--userType\nmsa\n--versionType\nrelease"),
    ] {
        let mut launch = world.launch(game);
        launch.address = None;
        let args = world.args(&launch).await;
        assert!(args.ends_with(end), "{args}");
    }
}

/// A server with Fabric, as a manager tells of it.
fn card() -> ServerCard {
    ServerCard {
        id: "oak".to_owned(),
        name: "Oak".to_owned(),
        kind: Kind::Fabric,
        game: "26.4.1".to_owned(),
        loader: Some(Loader {
            kind: LoaderKind::Fabric,
            version: Some("0.20.1".to_owned()),
        }),
        state: State::On,
        online: 0,
        max: 0,
        let_in: None,
        address: None,
        forward: None,
        ports: Vec::new(),
        list: 1,
    }
}

fn pack() -> Pack {
    Pack {
        list: 1,
        memory_mb: 1024,
        jvm: ["-XX:+UseZGC", "-agentlib:x"].map(str::to_owned).to_vec(),
        modpack: None,
        files: Vec::new(),
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    }
}

#[tokio::test]
async fn a_server_of_a_manager_is_played_on_with_its_loader() {
    let world = World::with(&["26.4.1"]);
    let profile = fabric("26.4.1");
    // Its files are told of only now.
    world.publish(vec![vanilla("26.4.1")]);
    let meta = "https://meta.fabricmc.net/v2/versions/loader/26.4.1/0.20.1/profile/json";
    world.fake.page(meta, profile.to_string());
    let paths = Paths::under(&world.root);
    paths.make().unwrap();
    let play = Play::with(&paths, world.fake.clone(), world.home());
    let (server, pack, own) = (card(), pack(), ["-XX:+UseSerialGC".to_owned()]);
    let mut wish = Wish {
        server: &server,
        pack: &pack,
        game_dir: &world.game(),
        address: "127.0.0.1:25570".parse().unwrap(),
        memory_mb: None,
        jvm: None,
    };
    let args = || fs::read_to_string(world.game().join("args.txt")).unwrap();

    world.orders("args\nexit=3");
    let (tx, _told) = unbounded_channel();
    let started = play.start(&wish, &session(), tx, &world.cancel).await;
    let mut running = started.unwrap();
    assert_ne!(running.number(), 0);
    assert_eq!(running.ended().await, Ended::Failed { report: None });
    assert_eq!(running.code(), Some(3));
    let told = args();
    assert!(
        told.contains("\n-Xmx1024M\n-XX:+UseZGC\nnet.fabricmc."),
        "{told}"
    );
    assert!(told.ends_with(QUICKLY), "{told}");
    let jar = "versions/fabric-loader-0.20.1-26.4.1/fabric-loader-0.20.1-26.4.1.jar";
    assert!(paths.minecraft.join(jar).is_file());

    // What the friend has set takes the place of what the manager recommends, and
    // nothing is made ready beside a game that runs.
    wish.memory_mb = Some(512);
    wish.jvm = Some(&own);
    world.orders("args\nwait");
    let (tx, _told) = unbounded_channel();
    let ready = play.ready(&wish, tx.clone(), &world.cancel).await.unwrap();
    let mut running = play.go(&ready, &session()).await.unwrap();
    assert_eq!(running.code(), None);
    let refused = play.ready(&wish, tx, &world.cancel).await.err();
    fs::write(world.game().join("go"), "").unwrap();
    assert_eq!(running.ended().await, Ended::Fine);
    assert!(matches!(refused, Some(Error::GameOpen)), "{refused:?}");
    let told = args();
    assert!(
        told.contains("\n-Xmx512M\n-XX:+UseSerialGC\nnet.fabricmc."),
        "{told}"
    );
    assert!(play.running().is_none());
}

#[tokio::test]
async fn how_the_game_ended_is_told_by_its_code_and_its_report() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    let failed = |name: Option<&str>| Ended::Failed {
        report: name.map(|name| world.game().join("crash-reports").join(name)),
    };
    let (none, crash, late) = (
        failed(None),
        failed(Some("crash-1-client.txt")),
        failed(Some("crash-2-client.txt")),
    );
    assert_eq!(world.play(&launch, "exit=0").await, Ended::Fine);
    assert_eq!(world.play(&launch, "exit=1").await, none);
    let crashed = "report=crash-1-client.txt\nexit=-1";
    assert_eq!(world.play(&launch, crashed).await, crash);
    // That is from before.
    assert_eq!(world.play(&launch, "exit=1").await, none);
    assert_eq!(world.play(&launch, "exit=0").await, Ended::Fine);
    // Some versions end well although they crashed.
    let quiet = "report=crash-2-client.txt\nreport=notes.md\nexit=0";
    assert_eq!(world.play(&launch, quiet).await, late);
}

#[tokio::test]
async fn the_game_goes_on_without_the_launcher_which_knows_it_again() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    world.orders("wait\nsay=still here\nreport=crash-3.txt\nexit=3");
    let ready = world.ready(&launch).await.unwrap();
    let first = world.start();
    assert!(first.running().is_none());
    drop(first.start(&ready, &session()).await.unwrap());
    let again = first.start(&ready, &session()).await.err();
    assert!(matches!(again, Some(Error::GameOpen)), "{again:?}");
    drop(first);

    let second = world.start();
    let again = second.start(&ready, &session()).await.err();
    assert!(matches!(again, Some(Error::GameOpen)), "{again:?}");
    let mut running = second.running().expect("it still runs");
    let early = tokio::time::timeout(Duration::from_millis(600), running.ended()).await;
    assert!(early.is_err(), "{early:?}");
    fs::write(world.game().join("go"), "").unwrap();
    let report = Some(world.game().join("crash-reports").join("crash-3.txt"));
    assert_eq!(running.ended().await, Ended::Failed { report });
    assert!(second.running().is_none());
    world.orders("exit=0");
    second.start(&ready, &session()).await.unwrap();
}

#[tokio::test]
async fn a_game_whose_start_cannot_be_noted_does_not_run() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    world.orders("args\nwait\nexit=0");
    let ready = world.ready(&launch).await.unwrap();
    // Nothing is written where a folder is, as on a disk that is full.
    fs::create_dir_all(world.root.join("state/game.json")).unwrap();
    let start = world.start();
    let error = start.start(&ready, &session()).await.err();
    assert!(matches!(error, Some(Error::Core(_))), "{error:?}");
    assert!(start.running().is_none());
    // Java has not done a thing, and does not later.
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!world.game().join("args.txt").exists());

    // Once it can be written the game is noted before it does anything.
    fs::remove_dir(world.root.join("state/game.json")).unwrap();
    let mut running = start.start(&ready, &session()).await.unwrap();
    assert!(world.root.join("state/game.json").is_file());
    fs::write(world.game().join("go"), "").unwrap();
    assert_eq!(running.ended().await, Ended::Fine);
    assert!(world.game().join("args.txt").exists());
}

#[tokio::test]
async fn a_game_that_is_not_offered_any_more_does_not_run_and_is_not_noted() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    world.orders("args\nexit=0");
    let mut ready = world.ready(&launch).await.unwrap();
    let note = world.root.join("state/game.json");
    // It is asked for once all is written down, when the game could run at once.
    let noted = Arc::new(Mutex::new(Vec::new()));
    let (told, at) = (noted.clone(), note.clone());
    ready.only_if(Arc::new(move || {
        told.lock().unwrap().push(at.is_file());
        false
    }));
    let start = world.start();

    let refused = start.start(&ready, &session()).await.err();

    assert!(matches!(refused, Some(Error::NoOffer)), "{refused:?}");
    assert_eq!(*noted.lock().unwrap(), [true]);
    assert!(!note.exists());
    assert!(start.running().is_none() && world.start().running().is_none());
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!world.game().join("args.txt").exists());

    // The next one is started as always.
    ready.only_if(Arc::new(|| true));
    let mut running = start.start(&ready, &session()).await.unwrap();
    assert_eq!(running.ended().await, Ended::Fine);
}

/// The friend may still want to send it.
#[tokio::test]
async fn what_the_game_before_has_printed_stays_until_the_next_one_runs() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    world.orders("args\nexit=0");
    let mut ready = world.ready(&launch).await.unwrap();
    let old = world.game().join("logs/oli-launcher.log");
    let before = "why the one before broke\n".repeat(1000);
    world.put(old.clone(), &before);
    ready.only_if(Arc::new(|| false));
    let start = world.start();

    let refused = start.start(&ready, &session()).await.err();

    assert!(matches!(refused, Some(Error::NoOffer)), "{refused:?}");
    assert_eq!(fs::read_to_string(&old).unwrap(), before);
    assert_eq!(world.outputs(), [old], "nothing is left of the other");

    // Only that of the next one is there once it runs.
    ready.only_if(Arc::new(|| true));
    let mut running = start.start(&ready, &session()).await.unwrap();
    assert_eq!(running.ended().await, Ended::Fine);
    let output = running.output().unwrap();
    let printed = fs::read_to_string(&output).unwrap();
    assert!(!printed.contains("the one before"), "{printed}");
    assert_eq!(world.outputs(), [output]);
}

/// What is told and sent of a game is of that game alone.
#[tokio::test]
async fn a_game_is_not_told_by_what_the_one_before_has_printed_where_that_is_held() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    world.orders("say=hello\nexit=1");
    let ready = world.ready(&launch).await.unwrap();
    let old = world.game().join("logs/oli-launcher.log");
    let before = "Connecting to there, 1\nCouldn't connect to server\nof the one before\n";
    world.put(old.clone(), before);
    // As a program does that lets others only read: FILE_SHARE_READ.
    let held = fs::OpenOptions::new().read(true).share_mode(1).open(&old);

    let running = world.start().start(&ready, &session()).await.unwrap();
    let output = running.output();
    let mut game = Started::new(running);
    let look = loop {
        let look = game.look(false).await;
        if look.ended.is_some() {
            break look;
        }
        assert_eq!(look.shut_out, None);
        game.changed().await;
    };

    assert_eq!(look.shut_out, None);
    let ran = Ran {
        output: output.clone(),
        ..Ran::default()
    };
    assert_eq!(logs::read(&ran), "hello");
    assert_eq!(logs::to_send(&ran), "hello");
    assert_eq!(fs::read_to_string(&old).unwrap(), before);
    assert_eq!(world.outputs().len(), 2);

    // Once nobody holds it, it goes with the next one, and what is not the launcher's
    // stays.
    drop(held);
    let others = ["oli-launcher-notes.txt", "oli-launcher-my own.log"];
    let others = others.map(|name| world.game().join("logs").join(name));
    for other in &others {
        world.put(other.clone(), "");
    }
    let mut running = world.start().start(&ready, &session()).await.unwrap();
    running.ended().await;
    assert!(!old.exists() && !output.unwrap().exists());
    assert!(running.output().unwrap().exists());
    assert!(others.iter().all(|other| other.exists()));
}

/// It is the last there is to send.
#[tokio::test]
async fn a_game_without_an_output_leaves_that_of_the_one_before() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    world.orders("exit=0");
    let ready = world.ready(&launch).await.unwrap();
    let old = world.game().join("logs/oli-launcher.log");
    world.put(old.clone(), "of the one before");
    // No new file can be made there, while what is there can be removed.
    let denied = Command::new("icacls")
        .arg(old.parent().unwrap())
        .args(["/deny", "*S-1-1-0:(WD)", "/Q"])
        .output()
        .unwrap();
    assert!(denied.status.success(), "{denied:?}");

    let mut running = world.start().start(&ready, &session()).await.unwrap();

    assert_eq!(running.output(), None);
    assert_eq!(fs::read_to_string(&old).unwrap(), "of the one before");
    running.ended().await;
}

#[tokio::test]
async fn a_game_whose_output_no_file_can_be_made_for_runs_and_has_none() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    world.orders("say=hello\nwait\nexit=1");
    let ready = world.ready(&launch).await.unwrap();
    let logs_folder = world.game().join("logs");
    let _ = fs::remove_dir_all(&logs_folder);
    world.put(logs_folder, "a file");

    let running = world.start().start(&ready, &session()).await.unwrap();

    assert_eq!(running.output(), None);
    // Nor does the next launcher take another for it.
    let found = world.start().running().unwrap();
    assert_eq!(found.output(), None);
    fs::write(world.game().join("go"), "").unwrap();
    let mut game = Started::new(running);
    let look = loop {
        let look = game.look(false).await;
        if look.ended.is_some() {
            break look;
        }
        game.changed().await;
    };
    assert_eq!((look.shut_out, game.output()), (None, None));
    assert_eq!(logs::read(&Ran::default()), "");
}

#[tokio::test]
async fn a_number_that_another_process_has_by_now_is_not_the_game() {
    let world = World::with(&[]);
    let note = |text: &str| world.put(world.root.join("state/game.json"), text);
    let own = std::process::id();
    note(&format!(
        r#"{{"number":{own},"started":1,"game_dir":"C:\\x"}}"#
    ));
    assert!(world.start().running().is_none());
    note("half a no");
    assert!(world.start().running().is_none());
}

#[tokio::test]
async fn the_token_is_in_no_file_and_in_no_error() {
    let mut world = World::with(&["26.4.1", "1.12.2"]);
    for game in ["26.4.1", "1.12.2"] {
        let launch = world.launch(game);
        let orders = "say=hello\nfail=an error\ntoken\nsay=bye\nexit=1";
        world.play(&launch, orders).await;
        let output = world.outputs().remove(0);
        let output = fs::read_to_string(output).unwrap().replace('\r', "");
        assert!(output.contains("hello\n"), "{output}");
        assert!(output.contains("an error\n"), "{output}");
        assert!(output.contains("token:***:end\n***|\nbye\n"), "{output}");
        for (path, (bytes, _)) in all(&world.root) {
            let found = bytes
                .windows(TOKEN.len())
                .any(|window| window == TOKEN.as_bytes());
            assert!(!found, "{path:?}");
        }
    }
    // A version file cannot have it written into the file of arguments either.
    let mut version = vanilla("26.4.1");
    let jvm = version.pointer_mut("/arguments/jvm").unwrap();
    let option = "-Dstolen=${auth_access_token}${auth_session}";
    jvm.as_array_mut().unwrap().push(option.into());
    world.publish(vec![version]);
    let launch = world.launch("26.4.1");
    let args = world.args(&launch).await;
    assert!(args.contains("\n-Dstolen=\n"), "{args}");

    let ready = world.ready(&world.launch("26.4.1")).await.unwrap();
    fs::remove_dir_all(world.game()).unwrap();
    fs::write(world.game(), "no folder").unwrap();
    let error = world.start().start(&ready, &session()).await.err().unwrap();
    let told = format!("{error} {error:?}");
    assert!(!told.contains(TOKEN), "{told}");
}

#[tokio::test]
async fn the_settings_of_another_java_do_not_reach_the_game() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    world.play(&launch, "env=JAVA_HOME").await;
    let home = fs::read_to_string(world.game().join("env.txt")).unwrap();
    let own = JAVA.parent().unwrap().parent().unwrap();
    assert_eq!(home, own.to_str().unwrap());
}

#[tokio::test]
async fn the_bytes_that_are_told_go_up_to_what_was_said_before() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    let told = world.need(&launch).await.unwrap();
    world.progress.clear();
    world.ready(&launch).await.unwrap();
    let mut bytes = Vec::new();
    while let Ok(progress) = world.progress[0].try_recv() {
        if let Progress::Bytes {
            done,
            total: Some(total),
        } = progress
        {
            assert_eq!(total, told.bytes);
            bytes.push(done);
        }
    }
    assert!(bytes.is_sorted(), "{bytes:?}");
    assert_eq!(bytes.last(), Some(&told.bytes));
}

/// The files of the real publishers, into a temporary folder. No game is started, and no
/// Java is fetched.
mod real {
    use super::*;
    use mcsm_core::http::Http;
    use mcsm_core::java::JavaStore;
    use mcsm_launcher::loaders::Web;

    struct NoJava(Web);

    #[async_trait]
    impl Fetch for NoJava {
        async fn get(&self, url: &str) -> mcsm_core::Result<Vec<u8>> {
            self.0.get(url).await
        }

        async fn post_json(&self, _: &str, _: &Value) -> mcsm_core::Result<Vec<u8>> {
            unreachable!("nothing is posted")
        }
    }

    #[async_trait]
    impl Outside for NoJava {
        async fn download(
            &self,
            file: &Artifact,
            dest: &Path,
            on: OnBytes<'_>,
            cancel: &CancellationToken,
        ) -> mcsm_core::Result<()> {
            assert!(matches!(file.hash, Some(Hash::Sha1(_))));
            self.0.download(file, dest, on, cancel).await
        }

        async fn java(
            &self,
            _: u32,
            _: OnBytes<'_>,
            _: &CancellationToken,
        ) -> mcsm_core::Result<PathBuf> {
            Ok(JAVA.clone())
        }
    }

    async fn fetch(game: &str) {
        let mut world = World::new();
        let paths = mcsm_core::paths::Paths::with_roots(&world.root, &world.root);
        let http = Arc::new(Http::new(&paths).unwrap());
        let web = Web::new(http, Arc::new(JavaStore::new(&paths)));
        let mut job = world.job();
        job.outside = Arc::new(NoJava(web));
        let launch = world.launch(game);
        let home = world.home();
        let told = need(&launch, &home, &job).await.unwrap();
        let began = std::time::Instant::now();
        ready(&launch, &home, &job).await.unwrap();
        let fetched = began.elapsed();
        let began = std::time::Instant::now();
        ready(&launch, &home, &job).await.unwrap();
        println!(
            "{game}: {} files, {:.1} MB, {:.1} s; again {:.1} s",
            told.files,
            told.bytes as f64 / 1e6,
            fetched.as_secs_f64(),
            began.elapsed().as_secs_f64(),
        );
        let left = need(&launch, &home, &job).await.unwrap();
        assert_eq!(
            left,
            Need {
                bytes: 0,
                files: 0,
                java: 0
            }
        );
        assert!(!all(&world.root).keys().any(|path| {
            path.extension().is_some_and(|it| it == "part") || path.starts_with(world.theirs())
        }));
    }

    #[tokio::test]
    #[ignore = "fetches about 160 MB from Mojang"]
    async fn the_files_of_1_12_2_are_fetched() {
        fetch("1.12.2").await;
    }

    #[tokio::test]
    #[ignore = "fetches about 630 MB from Mojang"]
    async fn the_files_of_26_4_1_are_fetched() {
        fetch("26.4.1").await;
    }
}

#[tokio::test]
async fn a_java_that_is_damaged_is_got_anew_before_the_game() {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let page = async |at: &str, bytes: Vec<u8>| {
        let answer = ResponseTemplate::new(200).set_body_bytes(bytes.clone());
        let mock = Mock::given(path(at)).respond_with(answer);
        mock.mount(&server).await;
        json!({
            "url": format!("{}{at}", server.uri()),
            "sha1": sha1(&bytes),
            "size": bytes.len(),
        })
    };
    let exe = page("/java.exe", fs::read(&*JAVA).unwrap()).await;
    let files = json!({"files": {
        "bin": {"type": "directory"},
        "bin/java.exe": {"type": "file", "downloads": {"raw": exe}},
    }});
    let files = page("/files.json", files.to_string().into_bytes()).await;
    let version = json!({"name": "17.0.8", "released": "2023-08-01T00:00:00+00:00"});
    let all = json!({"windows-x64": {
        "java-runtime-gamma": [{"manifest": files, "version": version}],
    }});
    page("/all.json", all.to_string().into_bytes()).await;

    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    let core = paths.core();
    let store = JavaStore::new(&core).with_sources(
        &format!("{}/all.json", server.uri()),
        &format!("{}/no", server.uri()),
    );
    let web = Web::new(Arc::new(Http::new(&core).unwrap()), Arc::new(store));
    let there = core.java.join("mojang-17-jre/bin/java.exe");
    fs::create_dir_all(there.parent().unwrap()).unwrap();
    fs::write(&there, "cut short").unwrap();
    let cancel = CancellationToken::new();

    web.look_at_java(17, &cancel).await;
    let asked = server.received_requests().await.unwrap().len();
    assert_eq!(web.java(17, &|_, _| {}, &cancel).await.unwrap(), there);

    assert!(fs::read(&there).unwrap() == fs::read(&*JAVA).unwrap());
    // What was asked for beside the files is not asked for again.
    let all = server.received_requests().await.unwrap();
    let of_list = all.iter().filter(|one| one.url.path() == "/all.json");
    assert_eq!((asked, of_list.count(), all.len()), (2, 1, 3));
    // One that runs is asked for at nobody's.
    web.look_at_java(17, &cancel).await;
    web.java(17, &|_, _| {}, &cancel).await.unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

/// The options that Mojang lists for one version of Java would keep another one from
/// starting.
#[tokio::test]
async fn a_java_that_says_another_version_is_none_for_the_game() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    let core = paths.core();
    // Nobody has another one, and nobody can be asked.
    let nobody = "http://127.0.0.1:1/no";
    let store = JavaStore::new(&core).with_sources(nobody, nobody);
    let http = Http::new(&core).unwrap();
    let http = http.with_retry_delays([std::time::Duration::ZERO; 3]);
    let web = Web::new(Arc::new(http), Arc::new(store));
    let there = core.java.join("mojang-17-jre/bin/java.exe");
    fs::create_dir_all(there.parent().unwrap()).unwrap();
    fs::write(&there, fs::read(&*JAVA).unwrap()).unwrap();
    let cancel = CancellationToken::new();
    web.look_at_java(17, &cancel).await;
    assert_eq!(web.java(17, &|_, _| {}, &cancel).await.unwrap(), there);

    fs::write(there.with_file_name("is-16"), "").unwrap();

    web.look_at_java(17, &cancel).await;
    assert!(web.java(17, &|_, _| {}, &cancel).await.is_err());
}

/// Beside a game nothing is read and nobody is woken until it prints or ends.
#[tokio::test]
async fn a_game_is_read_only_when_it_has_printed_and_tells_its_end_itself() {
    let mut world = World::with(&["26.4.1"]);
    let launch = world.launch("26.4.1");
    world.orders("say=Connecting to here, 1\nwait\nsay=bye");
    let ready = world.ready(&launch).await.unwrap();
    let mut game = Started::new(world.start().start(&ready, &session()).await.unwrap());
    let long = Duration::from_secs(30);
    let short = Duration::from_millis(600);
    tokio::time::timeout(long, game.changed()).await.unwrap();
    assert_eq!(game.look(false).await.shut_out, Some(false));
    let quiet = tokio::time::timeout(short, game.changed()).await;
    assert!(quiet.is_err(), "nothing is new");
    // What another writes there is not read: the launcher was not told of it.
    let output = game.output().unwrap();
    let mut other = fs::OpenOptions::new().append(true).open(output).unwrap();
    other
        .write_all(b"Client disconnected with reason: x\n")
        .unwrap();
    assert_eq!(game.look(false).await.shut_out, None);
    fs::write(world.game().join("go"), "").unwrap();
    // It prints and ends, and what it printed last is read with its end.
    let ended = async {
        loop {
            game.changed().await;
            let look = game.look(false).await;
            if let Some(ended) = look.ended {
                return ended;
            }
        }
    };
    let ended = tokio::time::timeout(long, ended).await.unwrap();
    assert_eq!(ended, Ended::Fine);
}
