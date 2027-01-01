use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mcsm_core::http::{Artifact, Fetch, Hash};
use mcsm_link::{Loader, LoaderKind};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tempfile::TempDir;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;

use super::{Job, LoaderVersion, OnBytes, Outside, ready};
use crate::Error;

const FORGE: &str = "https://maven.minecraftforge.net/net/minecraftforge/forge";
const NEO: &str = "https://maven.neoforged.net/releases/net/neoforged/neoforge";
const NEO_LIST: &str =
    "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge";
const FORGE_LIST: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/maven-metadata.json";
const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const FABRIC: &str = "https://meta.fabricmc.net/v2/versions";
const QUILT: &str = "https://meta.quiltmc.org/v3/versions";

/// The publishers, as far as a test tells them.
#[derive(Default)]
struct Fake {
    pages: Mutex<HashMap<String, Vec<u8>>>,
    asked: Mutex<Vec<String>>,
    installer: Mutex<Vec<u8>>,
    downloaded: Mutex<Vec<Artifact>>,
    majors: Mutex<Vec<u32>>,
    java: PathBuf,
}

impl Fake {
    fn page(&self, url: impl Into<String>, body: impl Into<Vec<u8>>) {
        self.pages.lock().unwrap().insert(url.into(), body.into());
    }

    fn json(&self, url: impl Into<String>, body: Value) {
        self.page(url, body.to_string());
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

#[async_trait]
impl Fetch for Fake {
    async fn get(&self, url: &str) -> mcsm_core::Result<Vec<u8>> {
        self.asked.lock().unwrap().push(url.to_owned());
        self.pages
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or(mcsm_core::Error::HttpStatus(404))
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
        _: &CancellationToken,
    ) -> mcsm_core::Result<()> {
        self.asked.lock().unwrap().push(file.url.clone());
        self.downloaded.lock().unwrap().push(file.clone());
        let bytes = self.installer.lock().unwrap().clone();
        std::fs::write(dest, &bytes).unwrap();
        on(bytes.len() as u64, Some(bytes.len() as u64));
        Ok(())
    }

    async fn java(
        &self,
        major: u32,
        _: OnBytes<'_>,
        _: &CancellationToken,
    ) -> mcsm_core::Result<PathBuf> {
        self.majors.lock().unwrap().push(major);
        Ok(self.java.clone())
    }
}

/// A `.minecraft` and a folder for temporary files of a test's own.
struct Pc {
    root: TempDir,
    fake: Arc<Fake>,
    cancel: CancellationToken,
    _progress: Vec<UnboundedReceiver<mcsm_core::install::Progress>>,
}

impl Pc {
    fn new() -> Pc {
        Pc::with(Fake::default())
    }

    /// With the program that stands in for Java.
    fn with_java() -> Pc {
        let mut pc = Pc::new();
        let java = pc.root.path().join("fake_tool.exe");
        let made = std::process::Command::new(Path::new(env!("CARGO")).with_file_name("rustc.exe"))
            .args(["--edition", "2024", "-o"])
            .arg(&java)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/examples/fake_tool.rs"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        pc.fake = Arc::new(Fake {
            java,
            ..Fake::default()
        });
        pc
    }

    fn with(fake: Fake) -> Pc {
        Pc {
            root: tempfile::tempdir().unwrap(),
            fake: Arc::new(fake),
            cancel: CancellationToken::new(),
            _progress: Vec::new(),
        }
    }

    fn minecraft(&self) -> PathBuf {
        self.root.path().join(".minecraft")
    }

    fn tmp(&self) -> PathBuf {
        self.root.path().join("tmp")
    }

    fn notes(&self) -> PathBuf {
        self.root.path().join("notes")
    }

    fn job(&mut self) -> Job {
        let (tx, rx) = unbounded_channel();
        self._progress.push(rx);
        Job {
            minecraft: self.minecraft(),
            tmp: self.tmp(),
            notes: self.notes(),
            outside: self.fake.clone(),
            tx,
            cancel: self.cancel.clone(),
            seen: Arc::default(),
        }
    }

    async fn ready(
        &mut self,
        game: &str,
        kind: LoaderKind,
        version: Option<&str>,
    ) -> Result<LoaderVersion, Error> {
        let loader = Loader {
            kind,
            version: version.map(str::to_owned),
        };
        let job = self.job();
        ready(game, &loader, &job).await
    }

    /// All the files of `.minecraft`, by the way from there.
    fn files(&self) -> Vec<String> {
        files(&self.minecraft())
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.minecraft().join(file)).unwrap()
    }

    fn put(&self, file: &str, text: &str) {
        let path = self.minecraft().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn left_in_tmp(&self) -> Vec<String> {
        std::fs::read_dir(self.tmp())
            .map(|found| {
                found
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            if entry.file_type().unwrap().is_dir() {
                folders.push(entry.path());
            } else {
                let path = entry.path();
                let way = path.strip_prefix(root).unwrap().to_string_lossy();
                found.push(way.replace('\\', "/"));
            }
        }
    }
    found.sort();
    found
}

fn sha1(text: &str) -> String {
    Sha1::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A library of an installer's version file, with the contents it is to have.
fn library(name: &str, path: &str, contents: &str) -> Value {
    json!({
        "name": name,
        "downloads": {"artifact": {
            "path": path,
            "url": "",
            "sha1": sha1(contents),
            "size": contents.len(),
        }},
    })
}

/// A file the installer writes where it was told to install to.
fn write(file: &str, contents: &str) -> String {
    format!("write=mc/{file}:{contents}")
}

/// What an installer says of itself and does, packed the way the fake Java reads it.
fn installer(profile: &Value, orders: &[String]) -> Vec<u8> {
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("install_profile.json", stored).unwrap();
    zip.write_all(profile.to_string().as_bytes()).unwrap();
    zip.start_file("orders", stored).unwrap();
    // The first line is behind the header of the entry.
    zip.write_all(format!("\n{}\n", orders.join("\n")).as_bytes())
        .unwrap();
    zip.finish().unwrap().into_inner()
}

const ID: &str = "26.4.1-forge-68.0.2";
const CLIENT: &str =
    "libraries/net/minecraftforge/forge/26.4.1-68.0.2/forge-26.4.1-68.0.2-client.jar";
const LIB: &str = "libraries/a/lib/1/lib-1.jar";
const TOOL: &str = "libraries/a/tool/1/tool-1.jar";

fn version_file() -> String {
    json!({
        "id": ID,
        "inheritsFrom": "26.4.1",
        "mainClass": "a.Main",
        "libraries": [
            library("a:lib:1", "a/lib/1/lib-1.jar", "lib"),
            library(
                "net.minecraftforge:forge:26.4.1-68.0.2:client",
                "net/minecraftforge/forge/26.4.1-68.0.2/forge-26.4.1-68.0.2-client.jar",
                "patched",
            ),
        ],
    })
    .to_string()
}

fn profile() -> Value {
    json!({
        "spec": 1,
        "version": ID,
        "minecraft": "26.4.1",
        "data": {
            "PATCHED": {"client": "[net.minecraftforge:forge:26.4.1-68.0.2:client]"},
            "PATCHED_SHA": {"client": format!("'{}'", sha1("patched"))},
        },
        "libraries": [library("a:tool:1", "a/tool/1/tool-1.jar", "tool")],
    })
}

/// What a whole install writes.
fn work() -> Vec<String> {
    vec![
        write(LIB, "lib"),
        write(CLIENT, "patched"),
        write(TOOL, "tool"),
        write(&format!("versions/{ID}/{ID}.json"), &version_file()),
        write("versions/26.4.1/26.4.1.jar", "vanilla"),
    ]
}

/// Forge for 26.4.1 as its publisher and Mojang tell of it, with an installer that
/// does `orders`.
fn forge(pc: &Pc, profile: &Value, orders: &[String]) {
    pc.fake.json(
        FORGE_LIST,
        json!({"26.4.1": ["26.4.1-68.0.2", "26.4.1-68.0.1"]}),
    );
    pc.fake.page(
        format!("{FORGE}/26.4.1-68.0.2/forge-26.4.1-68.0.2-installer.jar.sha256"),
        "a".repeat(64),
    );
    pc.fake.json(
        "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json",
        json!({"promos": {"26.4.1-recommended": "68.0.1"}}),
    );
    mojang(pc, "26.4.1", 25);
    *pc.fake.installer.lock().unwrap() = installer(profile, orders);
}

fn mojang(pc: &Pc, game: &str, java: u32) {
    let url = format!("https://piston-meta.mojang.com/v1/{game}.json");
    pc.fake.json(
        MANIFEST,
        json!({"versions": [{"id": game, "type": "release", "url": url}]}),
    );
    let jar =
        json!({"sha1": sha1("vanilla"), "size": 7, "url": "https://piston-data.mojang.com/a.jar"});
    pc.fake.json(
        url,
        json!({"id": game, "downloads": {"client": jar}, "javaVersion": {"majorVersion": java}}),
    );
}

#[tokio::test]
async fn the_installer_is_lent_the_game_of_the_user_only_if_it_is_mojangs() {
    let jar = "versions/26.4.1/26.4.1.jar";
    // Fails where there is no jar to take away: an installer takes one that is there
    // without looking at it.
    let mut orders = vec![format!("remove=mc/{jar}")];
    orders.extend(work());
    for (theirs, lent) in [("vanilla", true), ("changed", false)] {
        let mut pc = Pc::with_java();
        forge(&pc, &profile(), &orders);
        pc.put(jar, theirs);

        let made = pc.ready("26.4.1", LoaderKind::Forge, None).await;

        assert_eq!(made.is_ok(), lent, "{theirs}: {made:?}");
        assert_eq!(pc.read(jar), theirs);
    }
}

#[tokio::test]
async fn a_forge_install_is_laid_into_the_folder_of_the_launcher() {
    let mut pc = Pc::with_java();
    let mut orders = work();
    orders.extend([
        "env=mc/libraries/appdata.txt:APPDATA".to_owned(),
        "env=mc/libraries/temp.txt:TEMP".to_owned(),
        "args=mc/libraries/args.txt".to_owned(),
    ]);
    forge(&pc, &profile(), &orders);

    let made = pc.ready("26.4.1", LoaderKind::Forge, None).await.unwrap();

    assert_eq!(made.id, ID);
    assert_eq!(made.version, "68.0.2");
    assert_eq!(
        pc.files(),
        [
            LIB.to_owned(),
            TOOL.to_owned(),
            "libraries/appdata.txt".to_owned(),
            "libraries/args.txt".to_owned(),
            CLIENT.to_owned(),
            "libraries/temp.txt".to_owned(),
            format!("versions/{ID}/{ID}.json"),
        ]
    );
    assert_eq!(pc.read(&format!("versions/{ID}/{ID}.json")), version_file());
    assert_eq!(pc.read(CLIENT), "patched");
    // What the installer writes about the user goes into its own folder, which is gone.
    let tmp = pc.tmp();
    for seen in ["libraries/appdata.txt", "libraries/temp.txt"] {
        assert!(Path::new(&pc.read(seen)).starts_with(&tmp), "{seen}");
    }
    let args = pc.read("libraries/args.txt");
    let args: Vec<&str> = args.lines().collect();
    assert!(Path::new(args[0]).starts_with(&tmp), "{args:?}");
    let folder = Path::new(args[0]).file_name().unwrap().to_str().unwrap();
    assert!(
        folder.starts_with(&owned_by(std::process::id())),
        "{folder}"
    );
    assert!(args.contains(&"-Djava.awt.headless=true"), "{args:?}");
    assert!(args.contains(&"-Duser.home=home"), "{args:?}");
    let at = args
        .iter()
        .position(|arg| *arg == "--installClient")
        .unwrap();
    assert_eq!(
        args[at..],
        [
            "--installClient",
            "mc",
            "--mirror",
            "https://maven.minecraftforge.net/"
        ]
    );
    assert_eq!(pc.left_in_tmp(), [""; 0]);
    assert_eq!(*pc.fake.majors.lock().unwrap(), [25]);
    let downloaded = pc.fake.downloaded.lock().unwrap();
    assert_eq!(downloaded[0].hash, Some(Hash::Sha256("a".repeat(64))));
}

#[tokio::test]
async fn neoforge_is_told_its_own_option_and_a_finished_one_is_the_newest() {
    let mut pc = Pc::with_java();
    pc.fake.json(
        NEO_LIST,
        json!({"versions": ["26.4.1.7-beta", "26.4.1.8", "26.4.1.9-beta"]}),
    );
    pc.fake.page(
        format!("{NEO}/26.4.1.8/neoforge-26.4.1.8-installer.jar.sha256"),
        "b".repeat(64),
    );
    mojang(&pc, "26.4.1", 25);
    let id = "neoforge-26.4.1.8";
    let version = json!({
        "id": id,
        "inheritsFrom": "26.4.1",
        "mainClass": "a.Main",
        "libraries": [library("a:lib:1", "a/lib/1/lib-1.jar", "lib")],
    })
    .to_string();
    let profile = json!({
        "spec": 1,
        "version": id,
        "minecraft": "26.4.1",
        "data": {"PATCHED": {"client": "[net.neoforged:patched:26.4.1.8]"}},
        "libraries": [],
    });
    let patched = "libraries/net/neoforged/patched/26.4.1.8/patched-26.4.1.8.jar";
    *pc.fake.installer.lock().unwrap() = installer(
        &profile,
        &[
            write(patched, "game"),
            write(LIB, "lib"),
            write(&format!("versions/{id}/{id}.json"), &version),
            "args=mc/libraries/args.txt".to_owned(),
        ],
    );

    let made = pc
        .ready("26.4.1", LoaderKind::NeoForge, None)
        .await
        .unwrap();

    assert_eq!(made.id, id);
    assert_eq!(made.version, "26.4.1.8");
    assert_eq!(pc.read(patched), "game");
    let args = pc.read("libraries/args.txt");
    assert!(args.ends_with("--install-client\nmc"), "{args}");
}

#[tokio::test]
async fn an_installer_that_ends_in_error_leaves_nothing_though_its_version_file_is_there() {
    let mut pc = Pc::with_java();
    let mut orders = work();
    orders.push("exit=1".to_owned());
    forge(&pc, &profile(), &orders);

    let failed = pc.ready("26.4.1", LoaderKind::Forge, None).await;

    assert!(
        matches!(
            failed,
            Err(Error::Core(mcsm_core::Error::InstallerFailed {
                code: 1,
                ..
            }))
        ),
        "{failed:?}"
    );
    assert_eq!(pc.files(), [""; 0]);
    assert_eq!(pc.left_in_tmp(), [""; 0]);
}

#[tokio::test]
async fn a_file_of_another_hash_than_the_installer_names_leaves_nothing() {
    let mut pc = Pc::with_java();
    // A library of the version file, one of the installer's own, and the patched game,
    // which no step of the installer looks at.
    for (file, name) in [
        (LIB, "lib-1.jar"),
        (TOOL, "tool-1.jar"),
        (CLIENT, "forge-26.4.1-68.0.2-client.jar"),
    ] {
        let mut orders = work();
        orders.push(write(file, "other"));
        forge(&pc, &profile(), &orders);

        let failed = pc.ready("26.4.1", LoaderKind::Forge, None).await;

        assert!(
            matches!(&failed, Err(Error::Core(mcsm_core::Error::HashMismatch { file })) if file == name),
            "{failed:?}"
        );
        assert_eq!(pc.files(), [""; 0]);
        assert_eq!(pc.left_in_tmp(), [""; 0]);
    }
    // Even where the version file does not name it.
    let mut file: Value = serde_json::from_str(&version_file()).unwrap();
    file["libraries"].as_array_mut().unwrap().pop();
    let mut orders = work();
    orders.push(write(
        &format!("versions/{ID}/{ID}.json"),
        &file.to_string(),
    ));
    orders.push(write(CLIENT, "other"));
    forge(&pc, &profile(), &orders);

    let failed = pc.ready("26.4.1", LoaderKind::Forge, None).await;

    assert!(
        matches!(
            failed,
            Err(Error::Core(mcsm_core::Error::HashMismatch { .. }))
        ),
        "{failed:?}"
    );
    assert_eq!(pc.files(), [""; 0]);
}

#[tokio::test]
async fn an_installer_that_leaves_something_else_behind_leaves_nothing() {
    let mut pc = Pc::with_java();
    let version = |value: Value| {
        let mut orders = work();
        orders.push(write(
            &format!("versions/{ID}/{ID}.json"),
            &value.to_string(),
        ));
        orders
    };
    let mut other_game: Value = serde_json::from_str(&version_file()).unwrap();
    other_game["inheritsFrom"] = "1.20.1".into();
    let mut way_out: Value = serde_json::from_str(&version_file()).unwrap();
    way_out["libraries"][0]["downloads"]["artifact"]["path"] = "../../lib.jar".into();
    let mut missing = work();
    missing.remove(0);
    for orders in [version(other_game), version(way_out), missing] {
        forge(&pc, &profile(), &orders);

        let failed = pc.ready("26.4.1", LoaderKind::Forge, None).await;

        assert!(matches!(failed, Err(Error::BadLoader(_))), "{failed:?}");
        assert_eq!(pc.files(), [""; 0]);
    }
    // An installer of another version than was asked for is not run.
    let mut other = profile();
    other["version"] = "26.4.1".into();
    forge(&pc, &other, &work());
    pc.fake.majors.lock().unwrap().clear();

    let failed = pc.ready("26.4.1", LoaderKind::Forge, None).await;

    assert!(matches!(failed, Err(Error::BadLoader(_))), "{failed:?}");
    assert!(pc.fake.majors.lock().unwrap().is_empty());
}

#[tokio::test]
async fn stopping_ends_the_installer_and_all_it_started_and_leaves_nothing() {
    let mut pc = Pc::with_java();
    let mut orders = work();
    // A process of its own that holds a file, and then no end.
    orders.extend(["child=held".to_owned(), "wait".to_owned()]);
    forge(&pc, &profile(), &orders);
    let tmp = pc.tmp();
    let cancel = pc.cancel.clone();
    let stop = async {
        while !files(&tmp).iter().any(|file| file.ends_with("/held")) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        cancel.cancel();
    };

    let (failed, ()) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(pc.ready("26.4.1", LoaderKind::Forge, None), stop)
    })
    .await
    .unwrap();

    assert!(
        matches!(failed, Err(Error::Core(mcsm_core::Error::Cancelled))),
        "{failed:?}"
    );
    assert_eq!(pc.files(), [""; 0]);
    // The folder could not go while a process held a file in it.
    assert_eq!(pc.left_in_tmp(), [""; 0]);
}

/// A file of the run that nothing but the note of the app names.
const SRG: &str = "libraries/a/srg/1/srg-1.jar";

fn with_srg() -> Vec<String> {
    let mut orders = work();
    orders.push(write(SRG, "mapped"));
    orders
}

fn version_path() -> String {
    format!("versions/{ID}/{ID}.json")
}

/// A link to the folder `target` at `at`.
fn junction(at: &Path, target: &Path) {
    // `mklink` takes a `/` for the start of a switch.
    let at: PathBuf = at.components().collect();
    let at = at.as_path();
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(at)
        .arg(target)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[tokio::test]
async fn a_file_that_does_not_fit_is_put_aside_and_the_right_one_laid() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    // Both the version file names.
    pc.put(CLIENT, "theirs");
    pc.put(LIB, "theirs");
    pc.put("libraries/a/own/1/own-1.jar", "mine");

    pc.ready("26.4.1", LoaderKind::Forge, None).await.unwrap();

    for (file, ours) in [(CLIENT, "patched"), (LIB, "lib")] {
        assert_eq!(pc.read(file), ours);
        assert_eq!(pc.read(&format!("{file}.oli-aside")), "theirs");
    }
    // What the loader has nothing to do with is nobody's business.
    assert_eq!(pc.read("libraries/a/own/1/own-1.jar"), "mine");
}

#[tokio::test]
async fn what_fits_its_own_version_file_is_not_broken() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    // Another build of the same version, with a library of its own, whose game is
    // gone.
    let mut theirs: Value = serde_json::from_str(&version_file()).unwrap();
    theirs["libraries"][0] = library("a:lib:1", "a/lib/1/lib-1.jar", "their lib");
    pc.put(&version_path(), &theirs.to_string());
    pc.put(LIB, "their lib");

    pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.2"))
        .await
        .unwrap();

    assert_eq!(pc.read(LIB), "their lib");
    assert_eq!(pc.read(CLIENT), "patched");
    assert_eq!(pc.read(&version_path()), theirs.to_string());
    assert_eq!(note(&pc)["ours"], json!([]));
}

#[tokio::test]
async fn a_file_of_a_finished_run_that_is_gone_or_changed_makes_the_loader_anew() {
    let fetched = |pc: &Pc| pc.fake.asked().iter().any(|url| url.ends_with(".jar"));
    // Named by nobody, by the installer alone, and by the version file.
    for (file, contents) in [(SRG, "mapped"), (TOOL, "tool"), (CLIENT, "patched")] {
        let mut pc = Pc::with_java();
        forge(&pc, &profile(), &with_srg());
        let forge = LoaderKind::Forge;
        pc.ready("26.4.1", forge, Some("68.0.2")).await.unwrap();
        pc.fake.asked();

        std::fs::remove_file(pc.minecraft().join(file)).unwrap();
        pc.ready("26.4.1", forge, Some("68.0.2")).await.unwrap();
        assert!(fetched(&pc), "{file}");
        assert_eq!(pc.read(file), contents);

        // Of the same length.
        let changed = contents.to_uppercase();
        pc.put(file, &changed);
        pc.ready("26.4.1", forge, Some("68.0.2")).await.unwrap();
        assert!(fetched(&pc), "{file}");
        assert_eq!(pc.read(file), contents);
        assert_eq!(pc.read(&format!("{file}.oli-aside")), changed);

        pc.ready("26.4.1", forge, Some("68.0.2")).await.unwrap();
        assert_eq!(pc.fake.asked(), [""; 0]);
    }
}

#[tokio::test]
async fn a_file_that_fits_the_note_is_not_broken_by_another_run() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &with_srg());
    pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.2"))
        .await
        .unwrap();
    // Not every step of an installer gives the same bytes twice.
    let mut orders = work();
    orders.push(write(SRG, "packed otherwise"));
    forge(&pc, &profile(), &orders);
    std::fs::remove_file(pc.minecraft().join(LIB)).unwrap();

    pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.2"))
        .await
        .unwrap();

    assert_eq!(pc.read(SRG), "mapped");
    assert!(!pc.minecraft().join(format!("{SRG}.oli-aside")).exists());
    // And the note is of what is there.
    pc.fake.asked();
    pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.2"))
        .await
        .unwrap();
    assert_eq!(pc.fake.asked(), [""; 0]);
}

#[tokio::test]
async fn a_loader_that_somebody_else_made_is_whole_by_its_version_file() {
    let mut pc = Pc::new();
    pc.put(&version_path(), &version_file());
    pc.put(LIB, "lib");
    pc.put(CLIENT, "patched");

    pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.2"))
        .await
        .unwrap();

    assert_eq!(pc.fake.asked(), [""; 0]);
}

#[tokio::test]
async fn a_version_file_of_ours_that_cannot_be_read_is_replaced() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    let fabric_id = "fabric-loader-0.20.1-26.4.1";
    let fabric = meta_file(fabric_id, "26.4.1", "https://maven.fabricmc.net/");
    pc.fake.page(
        format!("{FABRIC}/loader/26.4.1/0.20.1/profile/json"),
        fabric.clone(),
    );
    for (kind, version, path, ours) in [
        (LoaderKind::Forge, "68.0.2", version_path(), version_file()),
        (
            LoaderKind::Fabric,
            "0.20.1",
            format!("versions/{fabric_id}/{fabric_id}.json"),
            fabric,
        ),
    ] {
        pc.ready("26.4.1", kind, Some(version)).await.unwrap();
        pc.put(&path, "cut of");

        pc.ready("26.4.1", kind, Some(version)).await.unwrap();

        assert_eq!(pc.read(&path), ours);
        assert_eq!(pc.read(&format!("{path}.oli-aside")), "cut of");
    }
}

#[tokio::test]
async fn a_version_file_that_cannot_be_read_is_put_aside_and_the_right_one_laid() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    pc.put(&version_path(), "theirs");
    pc.put(LIB, "their lib");

    forge_ready(&mut pc).await.unwrap();

    let aside = |file: &str| format!("{file}.oli-aside");
    assert_eq!(pc.read(&aside(&version_path())), "theirs");
    assert_eq!(pc.read(&aside(LIB)), "their lib");
    // It is whole from here on.
    pc.fake.asked();
    forge_ready(&mut pc).await.unwrap();
    assert_eq!(pc.fake.asked(), [""; 0]);
}

/// A folder is none the launcher makes there.
#[tokio::test]
async fn a_folder_where_a_file_goes_is_told_and_stays() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    pc.put(&format!("{CLIENT}/a.txt"), "theirs");

    let failed = forge_ready(&mut pc).await;

    let name = Path::new(CLIENT).file_name().unwrap().to_str().unwrap();
    assert!(told(&failed, name), "{failed:?}");
    assert_eq!(pc.read(&format!("{CLIENT}/a.txt")), "theirs");
}

#[tokio::test]
async fn a_link_on_the_way_is_refused_before_anything_is_laid() {
    let version = format!("versions/{ID}");
    for linked in [
        "libraries",
        "libraries/a/lib",
        "versions",
        &version,
        // Where the game is that would be lent.
        "versions/26.4.1",
    ] {
        let mut pc = Pc::with_java();
        forge(&pc, &profile(), &work());
        let elsewhere = pc.root.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("26.4.1.jar"), "vanilla").unwrap();
        junction(&pc.minecraft().join(linked), &elsewhere);

        let failed = pc.ready("26.4.1", LoaderKind::Forge, None).await;

        assert!(
            matches!(failed, Err(Error::Linked(_))),
            "{linked}: {failed:?}"
        );
        assert_eq!(files(&elsewhere), ["26.4.1.jar"], "{linked}");
        for file in [LIB, TOOL, CLIENT, &version_path()] {
            assert!(!pc.minecraft().join(file).exists(), "{linked}: {file}");
        }
    }
}

#[tokio::test]
async fn a_link_on_the_way_is_refused_in_the_look_whether_a_loader_is_whole() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.2"))
        .await
        .unwrap();
    pc.fake.asked();
    // The same files, by way of a link.
    let elsewhere = pc.root.path().join("elsewhere");
    let library = pc.minecraft().join("libraries/a/lib");
    std::fs::rename(&library, &elsewhere).unwrap();
    junction(&library, &elsewhere);

    let failed = pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.2")).await;

    assert!(matches!(failed, Err(Error::Linked(_))), "{failed:?}");
    assert_eq!(pc.fake.asked(), [""; 0]);
}

#[test]
fn what_is_published_never_takes_the_place_of_what_came_first() {
    let root = tempfile::tempdir().unwrap();
    let to = root.path().join("a.json");
    let mut first = || {
        std::fs::write(&to, "theirs").unwrap();
        Ok(())
    };
    let ours = |file: &mut std::fs::File| file.write_all(b"ours");
    let published = super::lay::publish_new(&to, &ours, &mut first).unwrap();

    assert!(!published);
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "theirs");
    // Nothing of the try is left.
    assert_eq!(files(root.path()), ["a.json"]);
    let other = root.path().join("b.json");
    assert!(super::lay::publish_new(&other, &ours, &mut || Ok(())).unwrap());
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "ours");
}

/// What the app noted of the version `ID`.
fn note(pc: &Pc) -> Value {
    let text = std::fs::read(pc.notes().join(format!("{ID}.json"))).unwrap();
    serde_json::from_slice(&text).unwrap()
}

async fn forge_ready(pc: &mut Pc) -> Result<LoaderVersion, Error> {
    pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.2")).await
}

fn told(failed: &Result<LoaderVersion, Error>, file: &str) -> bool {
    matches!(failed, Err(Error::LoaderDiffers(name)) if name.is_absolute() && name.file_name().is_some_and(|it| it == file))
}

#[tokio::test]
async fn a_file_that_differs_where_no_hash_counts_is_put_aside() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &with_srg());
    // Broken for sure, and one that nothing says anything about.
    pc.put(CLIENT, "theirs");
    pc.put(SRG, "theirs");

    forge_ready(&mut pc).await.unwrap();

    for file in [CLIENT, SRG] {
        assert_ne!(pc.read(file), "theirs", "{file}");
        assert_eq!(pc.read(&format!("{file}.oli-aside")), "theirs", "{file}");
    }
}

/// The build before, which shares a file that does not come out the same twice.
async fn ready_the_build_before(pc: &mut Pc) -> Result<LoaderVersion, Error> {
    let other = |text: &str| text.replace("68.0.2", "68.0.1");
    let mut orders: Vec<String> = work().iter().map(|order| other(order)).collect();
    orders.push(write(SRG, "packed otherwise"));
    let profile: Value = serde_json::from_str(&other(&profile().to_string())).unwrap();
    forge(pc, &profile, &orders);
    pc.fake.page(
        format!("{FORGE}/26.4.1-68.0.1/forge-26.4.1-68.0.1-installer.jar.sha256"),
        "a".repeat(64),
    );
    pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.1")).await
}

#[tokio::test]
async fn a_file_that_another_loader_of_the_app_noted_stays() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &with_srg());
    forge_ready(&mut pc).await.unwrap();

    ready_the_build_before(&mut pc).await.unwrap();

    assert_eq!(pc.read(SRG), "mapped");
    assert!(!pc.minecraft().join(format!("{SRG}.oli-aside")).exists());
}

#[tokio::test]
async fn a_run_that_was_not_through_lets_no_file_of_another_loader_stay() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &with_srg());
    forge_ready(&mut pc).await.unwrap();
    let mut begun = note(&pc);
    begun["whole"] = false.into();
    std::fs::write(pc.notes().join(format!("{ID}.json")), begun.to_string()).unwrap();

    ready_the_build_before(&mut pc).await.unwrap();

    assert_eq!(pc.read(SRG), "packed otherwise");
    assert_eq!(pc.read(&format!("{SRG}.oli-aside")), "mapped");
}

/// Holds `file` so that it cannot be read, while it can still be renamed.
fn unreadable(file: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    // Shared for deleting alone.
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(4)
        .open(file)
        .unwrap()
}

#[tokio::test]
async fn a_file_that_cannot_be_read_is_told_and_stays() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    pc.put(CLIENT, "patched");
    // While it is laid.
    let held = unreadable(&pc.minecraft().join(CLIENT));

    let failed = forge_ready(&mut pc).await;

    assert!(matches!(failed, Err(Error::Core(_))), "{failed:?}");
    drop(held);
    assert_eq!(pc.files(), [CLIENT]);
    assert_eq!(pc.read(CLIENT), "patched");

    // And in the look whether the loader is whole.
    forge_ready(&mut pc).await.unwrap();
    pc.fake.asked();
    let held = unreadable(&pc.minecraft().join(CLIENT));

    let failed = forge_ready(&mut pc).await;

    assert!(matches!(failed, Err(Error::Core(_))), "{failed:?}");
    assert_eq!(pc.fake.asked(), [""; 0]);
    drop(held);
    assert!(!pc.minecraft().join(format!("{CLIENT}.oli-aside")).exists());
}

/// A run that broke off before the version file was laid: nothing was there as one.
async fn broken_off(pc: &mut Pc) {
    pc.put("libraries/net", "");
    forge_ready(pc).await.unwrap_err();
    std::fs::remove_file(pc.minecraft().join("libraries/net")).unwrap();
}

#[tokio::test]
async fn what_the_user_installed_after_a_run_broke_off_is_theirs() {
    let usable = version_file().replace("a.Main", "b.Main");
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    broken_off(&mut pc).await;
    pc.put(&version_path(), &usable);
    pc.put(LIB, "lib");

    forge_ready(&mut pc).await.unwrap();

    assert_eq!(pc.read(&version_path()), usable);
    assert!(
        !pc.minecraft()
            .join(format!("{}.oli-aside", version_path()))
            .exists()
    );
    assert_eq!(note(&pc)["ours"], json!([]));

    // One that cannot be used, and one whose library nobody can give.
    let mut other: Value = serde_json::from_str(&version_file()).unwrap();
    other["libraries"][0] = library("a:lib:1", "a/lib/1/lib-1.jar", "their lib");
    for theirs in ["theirs".to_owned(), other.to_string()] {
        let mut pc = Pc::with_java();
        forge(&pc, &profile(), &work());
        broken_off(&mut pc).await;
        pc.put(&version_path(), &theirs);

        forge_ready(&mut pc).await.unwrap();

        assert_eq!(pc.read(&version_path()), version_file());
        assert_eq!(pc.read(&format!("{}.oli-aside", version_path())), theirs);
    }
}

#[tokio::test]
async fn a_changed_version_file_of_ours_stays_ours_when_its_repair_breaks_off() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    forge_ready(&mut pc).await.unwrap();
    let changed = version_file().replace("a.Main", "b.Main");
    pc.put(&version_path(), &changed);
    std::fs::remove_dir_all(pc.minecraft().join("libraries/net")).unwrap();
    broken_off(&mut pc).await;
    assert_eq!(
        note(&pc)["ours"],
        json!([sha1(&changed), sha1(&version_file())])
    );

    forge_ready(&mut pc).await.unwrap();

    assert_eq!(pc.read(&version_path()), version_file());
    assert_eq!(pc.read(&format!("{}.oli-aside", version_path())), changed);
}

#[tokio::test]
async fn what_was_put_aside_before_stays() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    let aside = |number: &str| format!("{CLIENT}.oli-aside{number}");
    pc.put(&aside(""), "older");
    pc.put(CLIENT, "theirs");

    forge_ready(&mut pc).await.unwrap();

    assert_eq!(pc.read(&aside("")), "older");
    assert_eq!(pc.read(&aside("-2")), "theirs");
    assert_eq!(pc.read(CLIENT), "patched");

    // No name left: told, and nothing is moved or laid.
    for number in 3..=9 {
        pc.put(&aside(&format!("-{number}")), "older");
    }
    pc.put(CLIENT, "theirs");
    std::fs::remove_file(pc.minecraft().join(LIB)).unwrap();

    let failed = forge_ready(&mut pc).await;

    assert!(
        told(&failed, "forge-26.4.1-68.0.2-client.jar"),
        "{failed:?}"
    );
    assert_eq!(pc.read(CLIENT), "theirs");
    assert!(!pc.minecraft().join(LIB).exists());
}

#[tokio::test]
async fn a_link_where_a_file_would_be_put_aside_is_refused() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    let elsewhere = pc.root.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    pc.put(CLIENT, "theirs");
    junction(
        &pc.minecraft().join(format!("{CLIENT}.oli-aside")),
        &elsewhere,
    );

    let failed = forge_ready(&mut pc).await;

    assert!(matches!(failed, Err(Error::Linked(_))), "{failed:?}");
    assert_eq!(pc.read(CLIENT), "theirs");
    assert!(!pc.minecraft().join(LIB).exists());
}

#[tokio::test]
async fn a_changed_version_file_of_ours_is_laid_anew() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    forge_ready(&mut pc).await.unwrap();
    let changed = version_file().replace("a.Main", "b.Main");
    pc.put(&version_path(), &changed);

    forge_ready(&mut pc).await.unwrap();

    assert_eq!(pc.read(&version_path()), version_file());
    assert_eq!(pc.read(&format!("{}.oli-aside", version_path())), changed);
}

#[tokio::test]
async fn a_run_is_noted_before_its_first_file_and_one_that_broke_off_is_gone_through_again() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &with_srg());
    // A file where a folder goes: laying breaks off half way.
    pc.put("libraries/net", "");

    forge_ready(&mut pc).await.unwrap_err();

    let begun = note(&pc);
    assert_eq!(begun["whole"], false);
    // No version file was there, so it claims only the one it is about to lay.
    assert_eq!(begun["ours"], json!([sha1(&version_file())]));
    assert_eq!(begun["version"], sha1(&version_file()));
    assert_eq!(begun["files"].as_array().unwrap().len(), 4);

    std::fs::remove_file(pc.minecraft().join("libraries/net")).unwrap();
    forge_ready(&mut pc).await.unwrap();
    assert_eq!(note(&pc)["whole"], true);
    assert_eq!(note(&pc)["ours"], json!([sha1(&version_file())]));

    // All is there, but the run was not through.
    let mut begun = note(&pc);
    begun["whole"] = false.into();
    std::fs::write(pc.notes().join(format!("{ID}.json")), begun.to_string()).unwrap();
    pc.fake.asked();

    forge_ready(&mut pc).await.unwrap();

    assert!(pc.fake.asked().iter().any(|url| url.ends_with(".jar")));
    assert_eq!(note(&pc)["whole"], true);
}

#[tokio::test]
async fn a_version_file_that_is_cut_is_put_aside_whoever_laid_it() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    pc.put(&version_path(), &version_file());
    forge_ready(&mut pc).await.unwrap();
    pc.put(&version_path(), "cut of");

    forge_ready(&mut pc).await.unwrap();

    assert_eq!(pc.read(&version_path()), version_file());
    let aside = format!("{}.oli-aside", version_path());
    assert_eq!(pc.read(&aside), "cut of");
}

#[tokio::test]
async fn the_list_of_a_version_file_that_is_laid_goes_before_the_note() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    forge_ready(&mut pc).await.unwrap();
    std::fs::remove_file(pc.minecraft().join(version_path())).unwrap();
    // Another build under the same name, with a library of other bytes.
    let mut newer: Value = serde_json::from_str(&version_file()).unwrap();
    newer["libraries"][0] = library("a:lib:1", "a/lib/1/lib-1.jar", "new lib");
    let mut orders = work();
    orders.push(write(LIB, "new lib"));
    orders.push(write(&version_path(), &newer.to_string()));
    forge(&pc, &profile(), &orders);

    forge_ready(&mut pc).await.unwrap();

    assert_eq!(pc.read(LIB), "new lib");
    assert_eq!(pc.read(&format!("{LIB}.oli-aside")), "lib");
    pc.fake.asked();
    forge_ready(&mut pc).await.unwrap();
    assert_eq!(pc.fake.asked(), [""; 0]);
}

#[tokio::test]
async fn a_version_file_of_ours_that_is_too_large_is_replaced() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    forge_ready(&mut pc).await.unwrap();
    let large = " ".repeat(super::version::MAX_VERSION as usize + 1);
    pc.put(&version_path(), &large);

    forge_ready(&mut pc).await.unwrap();

    assert_eq!(pc.read(&version_path()), version_file());
    assert_eq!(pc.read(&format!("{}.oli-aside", version_path())), large);
}

#[test]
fn nothing_is_moved_before_the_new_file_is_ready() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.jar"), "theirs").unwrap();
    let failing = |_: &mut std::fs::File| Err(std::io::Error::other("no room"));
    let broken = |_: &Path| Ok(super::lay::Step::Replace);

    let laid = super::lay::settle(root.path(), Path::new("a.jar"), &failing, &broken);

    assert!(laid.is_err());
    assert_eq!(files(root.path()), ["a.jar"]);
}

#[tokio::test]
async fn the_version_file_the_app_was_about_to_lay_is_ours_after_a_break() {
    // A first run, and a repair of a changed version file.
    for repair in [false, true] {
        let mut pc = Pc::with_java();
        forge(&pc, &profile(), &work());
        if repair {
            forge_ready(&mut pc).await.unwrap();
            pc.put(&version_path(), "changed");
            std::fs::remove_dir_all(pc.minecraft().join("libraries/net")).unwrap();
        }
        broken_off(&mut pc).await;
        // As if the app had ended right after laying it, before the last note.
        pc.put(&version_path(), &version_file());

        forge_ready(&mut pc).await.unwrap();

        assert_eq!(note(&pc)["whole"], true);
        pc.put(&version_path(), "cut of");
        forge_ready(&mut pc).await.unwrap();
        assert_eq!(pc.read(&version_path()), version_file(), "{repair}");
    }
}

/// What the name of the folder of a run of this process begins with.
fn owned_by(process: u32) -> String {
    let started = crate::start::started(process).unwrap();
    format!("loader-{process:x}-{started:x}-")
}

#[tokio::test]
async fn only_the_folders_of_apps_that_are_gone_are_removed() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    let own = std::process::id();
    let started = crate::start::started(own).unwrap();
    let mut ended = std::process::Command::new("cmd")
        .args(["/C", "exit"])
        .spawn()
        .unwrap();
    let of_the_ended = format!("{}c", owned_by(ended.id()));
    ended.wait().unwrap();
    drop(ended);
    let of_the_running = format!("{}a", owned_by(own));
    // The number is this one's, and the start another's: the number was given again.
    let of_the_number_before = format!("loader-{own:x}-{:x}-b", started - 1);
    for name in [
        of_the_running.as_str(),
        &of_the_number_before,
        &of_the_ended,
        "loader-unowned",
        "other",
    ] {
        let folder = pc.tmp().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("file"), "").unwrap();
    }

    pc.ready("26.4.1", LoaderKind::Forge, None).await.unwrap();

    let mut left = pc.left_in_tmp();
    left.sort();
    assert_eq!(left, [of_the_running.as_str(), "loader-unowned", "other"]);
}

#[tokio::test]
async fn a_version_file_that_is_none_of_a_loader_is_refused() {
    let change = |change: fn(&mut Value)| {
        let mut file: Value = serde_json::from_str(&version_file()).unwrap();
        change(&mut file);
        file
    };
    let cases = [
        change(|file| {
            file.as_object_mut().unwrap().remove("mainClass");
        }),
        change(|file| file["mainClass"] = "".into()),
        change(|file| file["libraries"] = json!([])),
        // Also where the launcher takes them only for some systems.
        change(|file| {
            file["libraries"].as_array_mut().unwrap().push(json!({
                "name": "a:only:1",
                "rules": [],
                "downloads": {"artifact": {"path": "../only.jar"}},
            }));
        }),
        change(|file| {
            file["libraries"].as_array_mut().unwrap().push(json!({
                "name": "..:..:..",
                "rules": [],
            }));
        }),
        change(|file| {
            file["libraries"].as_array_mut().unwrap().push(json!({
                "name": "a:natives:1",
                "natives": {"windows": "natives-windows"},
                "downloads": {"classifiers": {"natives-windows": {"path": "a/../../n.jar"}}},
            }));
        }),
    ];
    let mut pc = Pc::with_java();
    for file in cases {
        let mut orders = work();
        orders.push(write(&version_path(), &file.to_string()));
        forge(&pc, &profile(), &orders);

        let failed = pc.ready("26.4.1", LoaderKind::Forge, None).await;

        assert!(
            matches!(failed, Err(Error::BadLoader(_))),
            "{file}: {failed:?}"
        );
        assert_eq!(pc.files(), [""; 0]);
    }
}

#[tokio::test]
async fn a_loader_that_is_whole_is_not_made_again() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.2"))
        .await
        .unwrap();
    pc.fake.asked();

    let again = pc
        .ready("26.4.1", LoaderKind::Forge, Some("68.0.2"))
        .await
        .unwrap();

    assert_eq!(again.id, ID);
    assert_eq!(pc.fake.asked(), [""; 0]);

    // With no version named the newest has to be asked for, and nothing more.
    pc.ready("26.4.1", LoaderKind::Forge, None).await.unwrap();
    assert!(!pc.fake.asked().iter().any(|url| url.ends_with(".jar")));

    // A library that is gone or cut short makes it anew.
    std::fs::remove_file(pc.minecraft().join(LIB)).unwrap();
    pc.ready("26.4.1", LoaderKind::Forge, Some("68.0.2"))
        .await
        .unwrap();
    assert_eq!(pc.read(LIB), "lib");
    assert!(pc.fake.asked().iter().any(|url| url.ends_with(".jar")));
}

#[tokio::test]
async fn without_the_list_of_its_versions_a_loader_that_is_whole_is_used() {
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    pc.ready("26.4.1", LoaderKind::Forge, None).await.unwrap();
    // One of another version of the game is none for this one, and never in the way.
    pc.put(
        "versions/26.4.1-forge-99.0.0/26.4.1-forge-99.0.0.json",
        &version_file(),
    );
    let pages = std::mem::take(&mut *pc.fake.pages.lock().unwrap());

    let there = pc.ready("26.4.1", LoaderKind::Forge, None).await.unwrap();
    assert_eq!((&*there.id, &*there.version), (ID, "68.0.2"));

    // What is not whole, or not there, is told as before.
    let offline = |refused: Result<LoaderVersion, Error>| {
        let is_it = matches!(refused, Err(Error::Core(mcsm_core::Error::HttpStatus(404))));
        assert!(is_it, "{refused:?}");
    };
    offline(pc.ready("26.4.1", LoaderKind::Quilt, None).await);
    let lib = pc.minecraft().join(LIB);
    std::fs::remove_file(&lib).unwrap();
    offline(pc.ready("26.4.1", LoaderKind::Forge, None).await);

    // With the list the newest there is counts, as always.
    *pc.fake.pages.lock().unwrap() = pages;
    let made = pc.ready("26.4.1", LoaderKind::Forge, None).await.unwrap();
    assert_eq!(made.version, "68.0.2");
}

#[tokio::test]
async fn no_installer_is_fetched_for_a_folder_that_java_cannot_be_told() {
    if unsafe { windows_sys::Win32::Globalization::GetACP() } == 65001 {
        return;
    }
    let mut pc = Pc::with_java();
    forge(&pc, &profile(), &work());
    let mut job = pc.job();
    job.minecraft = pc.root.path().join("\u{1f600}");
    let loader = Loader {
        kind: LoaderKind::Forge,
        version: Some("68.0.2".to_owned()),
    };

    let refused = ready("26.4.1", &loader, &job).await;

    assert!(matches!(refused, Err(Error::BadHome)), "{refused:?}");
    assert_eq!(pc.fake.asked(), [""; 0]);
}

#[tokio::test]
async fn an_old_forge_is_too_old_before_anything_is_fetched() {
    let mut pc = Pc::new();
    for (game, version) in [
        ("1.7.10", Some("10.13.4.1614")),
        ("1.12.1", None),
        ("1.12.2", Some("14.23.5.2815")),
        ("1.12.2", Some("14.23.3.2678")),
    ] {
        let failed = pc.ready(game, LoaderKind::Forge, version).await;
        assert!(
            matches!(failed, Err(Error::LoaderTooOld)),
            "{game}: {failed:?}"
        );
    }
    assert_eq!(pc.fake.asked(), [""; 0]);
}

#[tokio::test]
async fn an_installer_without_the_option_is_not_run() {
    let mut pc = Pc::with_java();
    // Of the builds between, the installer tells which kind it is.
    let build = "14.23.5.2830";
    pc.fake
        .json(FORGE_LIST, json!({"1.12.2": [format!("1.12.2-{build}")]}));
    pc.fake.page(
        format!("{FORGE}/1.12.2-{build}/forge-1.12.2-{build}-installer.jar.sha256"),
        "c".repeat(64),
    );
    mojang(&pc, "1.12.2", 8);
    let old = json!({"install": {"minecraft": "1.12.2"}, "versionInfo": {}});
    *pc.fake.installer.lock().unwrap() = installer(&old, &work());

    let failed = pc.ready("1.12.2", LoaderKind::Forge, Some(build)).await;

    assert!(matches!(failed, Err(Error::LoaderTooOld)), "{failed:?}");
    assert!(pc.fake.majors.lock().unwrap().is_empty());
    assert_eq!(pc.left_in_tmp(), [""; 0]);
}

#[tokio::test]
async fn neoforge_has_nothing_for_1_20_1() {
    let mut pc = Pc::new();
    pc.fake
        .json(NEO_LIST, json!({"versions": ["20.2.88", "26.4.1.8"]}));

    let failed = pc.ready("1.20.1", LoaderKind::NeoForge, None).await;

    assert!(
        matches!(
            failed,
            Err(Error::Core(mcsm_core::Error::UnknownVersion(_)))
        ),
        "{failed:?}"
    );
}

#[tokio::test]
async fn a_name_from_the_other_side_that_leads_elsewhere_is_refused() {
    let mut pc = Pc::new();
    for (game, version) in [("..", None), ("a/b", None), ("26.4.1", Some("../x"))] {
        for kind in [
            LoaderKind::Fabric,
            LoaderKind::Quilt,
            LoaderKind::Forge,
            LoaderKind::NeoForge,
        ] {
            let failed = pc.ready(game, kind, version).await;
            assert!(matches!(failed, Err(Error::Core(_))), "{failed:?}");
        }
    }
    assert_eq!(pc.fake.asked(), [""; 0]);
    assert_eq!(pc.files(), [""; 0]);
}

/// The file a meta service hands out for a loader.
fn meta_file(id: &str, game: &str, url: &str) -> String {
    // With a space as the publisher writes it, to see that the file is not rewritten.
    format!(
        r#"{{"id": "{id}", "inheritsFrom": "{game}", "mainClass": "a.Main", "libraries": [{{"name": "a:loader:1.0+b", "url": "{url}"}}]}}"#
    )
}

fn meta_lists(pc: &Pc, meta: &str, loaders: &[&str]) {
    pc.fake.json(
        format!("{meta}/game"),
        json!([{"version": "26.4.1", "stable": true}]),
    );
    let loaders: Vec<Value> = loaders
        .iter()
        .map(|version| json!({"version": version, "stable": false}))
        .collect();
    pc.fake.json(format!("{meta}/loader"), json!(loaders));
}

#[tokio::test]
async fn a_fabric_loader_is_the_file_of_its_meta_service() {
    let mut pc = Pc::new();
    let id = "fabric-loader-0.20.1-26.4.1";
    let file = meta_file(id, "26.4.1", "https://maven.fabricmc.net/");
    pc.fake.page(
        format!("{FABRIC}/loader/26.4.1/0.20.1/profile/json"),
        file.clone(),
    );

    let made = pc
        .ready("26.4.1", LoaderKind::Fabric, Some("0.20.1"))
        .await
        .unwrap();

    assert_eq!(
        made,
        LoaderVersion {
            id: id.to_owned(),
            version: "0.20.1".to_owned(),
        }
    );
    assert_eq!(pc.files(), [format!("versions/{id}/{id}.json")]);
    assert_eq!(pc.read(&format!("versions/{id}/{id}.json")), file);

    // It names nothing that only the app could bring, so it is whole.
    pc.fake.asked();
    pc.ready("26.4.1", LoaderKind::Fabric, Some("0.20.1"))
        .await
        .unwrap();
    assert_eq!(pc.fake.asked(), [""; 0]);
}

#[tokio::test]
async fn the_next_quilt_whose_file_answers_is_the_newest() {
    let mut pc = Pc::new();
    meta_lists(&pc, QUILT, &["0.30.1", "0.31.0-beta.9", "0.30.2"]);
    let id = "quilt-loader-0.30.1-26.4.1";
    pc.fake.page(
        format!("{QUILT}/loader/26.4.1/0.30.1/profile/json"),
        meta_file(
            id,
            "26.4.1",
            "https://maven.quiltmc.org/repository/release/",
        ),
    );

    let made = pc.ready("26.4.1", LoaderKind::Quilt, None).await.unwrap();

    assert_eq!(made.id, id);
    assert_eq!(made.version, "0.30.1");
    let asked = pc.fake.asked();
    let profiles: Vec<&String> = asked.iter().filter(|url| url.ends_with("/json")).collect();
    assert_eq!(
        profiles,
        [
            &format!("{QUILT}/loader/26.4.1/0.30.2/profile/json"),
            &format!("{QUILT}/loader/26.4.1/0.30.1/profile/json"),
        ]
    );
}

#[tokio::test]
async fn the_newest_of_fabric_is_found_in_a_list_in_no_order() {
    let mut pc = Pc::new();
    meta_lists(&pc, FABRIC, &["0.19.0", "0.20.1", "0.20.0"]);
    for version in ["0.19.0", "0.20.1", "0.20.0"] {
        let id = format!("fabric-loader-{version}-26.4.1");
        pc.fake.page(
            format!("{FABRIC}/loader/26.4.1/{version}/profile/json"),
            meta_file(&id, "26.4.1", "https://maven.fabricmc.net/"),
        );
    }

    let made = pc.ready("26.4.1", LoaderKind::Fabric, None).await.unwrap();

    assert_eq!(made.version, "0.20.1");
}

#[tokio::test]
async fn the_newest_thirty_of_a_list_are_asked_for_their_file() {
    // Of 31, in no order: 0.1.31 is the newest, 0.1.2 the thirtieth.
    let versions: Vec<String> = (0..31).map(|n| format!("0.1.{}", n * 7 % 31 + 1)).collect();
    let versions: Vec<&str> = versions.iter().map(String::as_str).collect();
    for (with_a_file, found) in [("0.1.2", true), ("0.1.1", false)] {
        let mut pc = Pc::new();
        meta_lists(&pc, QUILT, &versions);
        let id = format!("quilt-loader-{with_a_file}-26.4.1");
        pc.fake.page(
            format!("{QUILT}/loader/26.4.1/{with_a_file}/profile/json"),
            meta_file(
                &id,
                "26.4.1",
                "https://maven.quiltmc.org/repository/release/",
            ),
        );

        let made = pc.ready("26.4.1", LoaderKind::Quilt, None).await;

        assert_eq!(made.is_ok(), found, "{with_a_file}: {made:?}");
        let asked = pc.fake.asked();
        let asked = asked.iter().filter(|url| url.ends_with("/json")).count();
        assert_eq!(asked, 30);
    }
}

#[tokio::test]
async fn a_named_loader_without_a_file_is_an_unknown_one() {
    let mut pc = Pc::new();

    let failed = pc.ready("26.4.1", LoaderKind::Quilt, Some("0.30.2")).await;

    assert!(
        matches!(
            failed,
            Err(Error::Core(mcsm_core::Error::UnknownBuild { .. }))
        ),
        "{failed:?}"
    );
}

#[tokio::test]
async fn a_file_that_leads_elsewhere_is_not_written() {
    let mut pc = Pc::new();
    let id = "fabric-loader-0.20.1-26.4.1";
    let good = "https://maven.fabricmc.net/";
    let downloads = json!({
        "id": id,
        "inheritsFrom": "26.4.1",
        "mainClass": "a.Main",
        "libraries": [{"name": "a:b:1", "url": good, "downloads": {}}],
    });
    for file in [
        meta_file("26.4.1", "26.4.1", good),
        meta_file(id, "1.20.1", good),
        meta_file(id, "26.4.1", "https://maven.fabricmc.net.example.org/"),
        meta_file(id, "26.4.1", "http://maven.fabricmc.net/"),
        meta_file(id, "26.4.1", good).replace("a:loader:1.0+b", "..:..:.."),
        downloads.to_string(),
        meta_file(id, "26.4.1", good).replace("\"mainClass\": \"a.Main\", ", ""),
        json!({"id": id, "inheritsFrom": "26.4.1", "mainClass": "a.Main"}).to_string(),
        "not json".to_owned(),
    ] {
        pc.fake.page(
            format!("{FABRIC}/loader/26.4.1/0.20.1/profile/json"),
            file.clone(),
        );

        let failed = pc.ready("26.4.1", LoaderKind::Fabric, Some("0.20.1")).await;

        assert!(
            matches!(failed, Err(Error::BadLoader(_))),
            "{file}: {failed:?}"
        );
    }
    assert_eq!(pc.files(), [""; 0]);
}

#[test]
fn a_link_in_what_an_installer_leaves_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = root.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("theirs.jar"), "theirs").unwrap();
    let left = root.path().join("libraries");
    std::fs::create_dir(&left).unwrap();
    junction(&left.join("linked"), &elsewhere);

    assert!(matches!(
        super::installer::files_in(&left),
        Err(Error::BadLoader(_))
    ));
    // Also the folder itself.
    let linked = root.path().join("linked");
    junction(&linked, &elsewhere);
    assert!(matches!(
        super::installer::files_in(&linked),
        Err(Error::BadLoader(_))
    ));
}

/// The four loaders as their publishers have them today, in folders of the test's own.
/// Fetches about 200 MB; no game and no launcher is started.
#[tokio::test]
#[ignore = "asks the publishers of the loaders and fetches about 200 MB"]
async fn the_newest_of_the_four_real_loaders_are_made_ready() {
    let root = tempfile::tempdir().unwrap();
    let paths = mcsm_core::paths::Paths::with_roots(root.path(), &root.path().join("local"));
    let outside = Arc::new(super::Web::new(
        Arc::new(mcsm_core::http::Http::new(&paths).unwrap()),
        Arc::new(mcsm_core::java::JavaStore::new(&paths)),
    ));
    let game = "26.4.1";
    // A jar of the game that is not Mojang's, where the user has theirs: the installers
    // are lent it, have to see that it is wrong, and it stays.
    let theirs = root
        .path()
        .join(".minecraft/versions")
        .join(game)
        .join(format!("{game}.jar"));
    std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
    std::fs::write(&theirs, "not the game").unwrap();
    let mut seen = BTreeMap::new();
    // The ones with an installer first, where most can go wrong.
    for (game, kind) in [
        (game, LoaderKind::NeoForge),
        (game, LoaderKind::Forge),
        ("1.20.1", LoaderKind::Forge),
        (game, LoaderKind::Fabric),
        (game, LoaderKind::Quilt),
    ] {
        let (tx, mut rx) = unbounded_channel();
        let job = Job {
            minecraft: root.path().join(".minecraft"),
            tmp: paths.tmp.clone(),
            notes: paths.state.join("loaders"),
            outside: outside.clone(),
            tx,
            cancel: CancellationToken::new(),
            seen: Arc::default(),
        };
        let watch = tokio::spawn(async move {
            let mut lines = Vec::new();
            while let Some(progress) = rx.recv().await {
                if let mcsm_core::install::Progress::Log(line) = progress {
                    lines.push(line);
                }
            }
            lines
        });
        let began = std::time::Instant::now();
        let mut loader = Loader {
            kind,
            version: None,
        };
        let made = ready(game, &loader, &job).await;
        let took = began.elapsed();
        drop(job);
        let lines = watch.await.unwrap();
        let made = match made {
            Ok(made) => made,
            Err(error) => {
                for line in lines.iter().rev().take(30).rev() {
                    eprintln!("{line}");
                }
                panic!("{kind:?}: {error:?}");
            }
        };
        println!("{kind:?} {} {} in {took:?}", made.version, made.id);
        // Whole as it is: the second time nothing is made.
        loader.version = Some(made.version.clone());
        let (tx, mut rx) = unbounded_channel();
        let job = Job {
            minecraft: root.path().join(".minecraft"),
            tmp: paths.tmp.clone(),
            notes: paths.state.join("loaders"),
            outside: outside.clone(),
            tx,
            cancel: CancellationToken::new(),
            seen: Arc::default(),
        };
        assert_eq!(ready(game, &loader, &job).await.unwrap(), made);
        assert!(rx.try_recv().is_err(), "{kind:?} was made again");
        seen.insert(made.id.clone(), made.version);
    }
    let found = files(&root.path().join(".minecraft"));
    for id in seen.keys() {
        assert!(found.contains(&format!("versions/{id}/{id}.json")), "{id}");
    }
    let of_the_game: Vec<&String> = found
        .iter()
        .filter(|file| file.starts_with("versions/26.4.1/"))
        .collect();
    assert_eq!(of_the_game, ["versions/26.4.1/26.4.1.jar"]);
    assert_eq!(std::fs::read(&theirs).unwrap(), b"not the game");
    println!("{} files", found.len());
    let left = std::fs::read_dir(&paths.tmp).map(Iterator::count);
    assert_eq!(left.unwrap_or(0), 0);
}

/// `ready` as the app calls it, and how much it told while it worked: nothing at all
/// means that the loader was whole as it was.
async fn told_while_ready(
    paths: &mcsm_core::paths::Paths,
    minecraft: &Path,
    outside: &Arc<super::Web>,
    loader: &Loader,
) -> (LoaderVersion, usize) {
    let (tx, mut rx) = unbounded_channel();
    let job = Job {
        minecraft: minecraft.to_owned(),
        tmp: paths.tmp.clone(),
        notes: paths.state.join("loaders"),
        outside: outside.clone(),
        tx,
        cancel: CancellationToken::new(),
        seen: Arc::default(),
    };
    let watch = tokio::spawn(async move {
        let mut told = 0;
        while rx.recv().await.is_some() {
            told += 1;
        }
        told
    });
    let began = std::time::Instant::now();
    let made = ready("26.4.1", loader, &job).await;
    drop(job);
    let told = watch.await.unwrap();
    let made = made.unwrap_or_else(|error| panic!("{:?}: {error:?}", loader.kind));
    println!("{} in {:?}, told {told}", made.id, began.elapsed());
    (made, told)
}

#[tokio::test]
#[ignore = "asks the publisher of the loader"]
async fn the_real_fabric_is_mended() {
    mended(LoaderKind::Fabric).await;
}

#[tokio::test]
#[ignore = "asks the publisher of the loader and fetches about 60 MB"]
async fn the_real_neoforge_is_mended() {
    mended(LoaderKind::NeoForge).await;
}

/// A loader as its publisher has it today: made ready, asked again, and mended after
/// a hand has broken something. No game and no launcher is started.
async fn mended(kind: LoaderKind) {
    let root = tempfile::tempdir().unwrap();
    let paths = mcsm_core::paths::Paths::with_roots(root.path(), &root.path().join("local"));
    let outside = Arc::new(super::Web::new(
        Arc::new(mcsm_core::http::Http::new(&paths).unwrap()),
        Arc::new(mcsm_core::java::JavaStore::new(&paths)),
    ));
    let minecraft = root.path().join(".minecraft");
    let aside = |file: &Path| {
        let mut name = file.as_os_str().to_owned();
        name.push(".oli-aside");
        std::fs::read(name).unwrap()
    };
    let mut loader = Loader {
        kind,
        version: None,
    };
    let (made, _) = told_while_ready(&paths, &minecraft, &outside, &loader).await;
    loader.version = Some(made.version.clone());
    let again = told_while_ready(&paths, &minecraft, &outside, &loader).await;
    assert_eq!(again, (made.clone(), 0));

    let id = &made.id;
    let version = minecraft.join(format!("versions/{id}/{id}.json"));
    let whole_version = std::fs::read(&version).unwrap();
    let note = std::fs::read(paths.state.join(format!("loaders/{id}.json"))).unwrap();
    let note: Value = serde_json::from_slice(&note).unwrap();
    assert_eq!(note["whole"], true);
    let noted: Vec<&Value> = note["files"].as_array().unwrap().iter().collect();
    println!("{} files noted", noted.len());

    // One library, broken by hand. Fabric's are fetched by the official launcher,
    // and are none of the app's.
    let broken: Vec<PathBuf> = if kind == LoaderKind::Fabric {
        // As the official launcher fetches one that the profile names.
        let file: Value = serde_json::from_slice(&whole_version).unwrap();
        let library = file["libraries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|it| it["name"].as_str().unwrap().contains(":fabric-loader:"))
            .unwrap();
        let path = super::version::maven_path(library["name"].as_str().unwrap()).unwrap();
        let url = format!(
            "{}{}",
            library["url"].as_str().unwrap(),
            path.to_string_lossy().replace('\\', "/")
        );
        let bytes = outside.get(&url).await.unwrap();
        println!("{url}: {} bytes", bytes.len());
        let at = minecraft.join("libraries").join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, bytes).unwrap();
        let seeded = told_while_ready(&paths, &minecraft, &outside, &loader).await;
        assert_eq!(seeded, (made.clone(), 0));
        vec![at]
    } else {
        // One the version file names, and the largest: the patched game.
        let file: Value = serde_json::from_slice(&whole_version).unwrap();
        let named = file["libraries"][0]["downloads"]["artifact"]["path"]
            .as_str()
            .unwrap();
        let largest = noted
            .iter()
            .max_by_key(|file| file["size"].as_u64())
            .unwrap();
        [named, largest["path"].as_str().unwrap()]
            .map(|path| minecraft.join("libraries").join(path))
            .to_vec()
    };
    let whole: Vec<Vec<u8>> = broken
        .iter()
        .map(|file| std::fs::read(file).unwrap_or_default())
        .collect();
    for file in &broken {
        println!("broken: {}", file.file_name().unwrap().to_string_lossy());
        std::fs::write(file, "broken").unwrap();
    }
    let after = told_while_ready(&paths, &minecraft, &outside, &loader).await;
    assert_eq!(after.0, made);
    if kind == LoaderKind::Fabric {
        assert_eq!(after.1, 0);
        assert_eq!(std::fs::read(&broken[0]).unwrap(), b"broken");
    } else {
        for (file, whole) in broken.iter().zip(&whole) {
            assert!(std::fs::read(file).unwrap() == *whole, "{file:?}");
            assert_eq!(aside(file), b"broken");
        }
    }

    // And the version file of ours, changed by hand.
    std::fs::write(&version, "changed").unwrap();
    told_while_ready(&paths, &minecraft, &outside, &loader).await;
    assert!(std::fs::read(&version).unwrap() == whole_version);
    assert_eq!(aside(&version), b"changed");
    let last = told_while_ready(&paths, &minecraft, &outside, &loader).await;
    assert_eq!(last, (made, 0));
    let left = std::fs::read_dir(&paths.tmp).map(Iterator::count);
    assert_eq!(left.unwrap_or(0), 0);
}

// Stopping while a Java comes, by the way the launcher goes.

/// Publishers with a small Java of each kind, which runs nowhere.
async fn java_publishers() -> wiremock::MockServer {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let serve = async |at: &str, body: &[u8]| {
        let answer = ResponseTemplate::new(200).set_body_bytes(body.to_vec());
        Mock::given(path(at))
            .respond_with(answer)
            .mount(&server)
            .await;
    };
    let hex = |sum: &[u8]| -> String { sum.iter().map(|byte| format!("{byte:02x}")).collect() };
    let file = |at: &str, body: &[u8]| {
        let sha1 = hex(&Sha1::digest(body));
        json!({ "url": format!("{}{at}", server.uri()), "sha1": sha1, "size": body.len() })
    };
    let mut files = serde_json::Map::new();
    for name in ["bin/java.exe", "lib/a", "lib/b", "release"] {
        let at = format!("/files/{name}");
        serve(&at, name.as_bytes()).await;
        let raw = file(&at, name.as_bytes());
        files.insert(
            name.to_owned(),
            json!({ "type": "file", "downloads": { "raw": raw } }),
        );
    }
    let manifest = json!({ "files": files }).to_string();
    serve("/manifest", manifest.as_bytes()).await;
    let all = json!({ "windows-x64": { "java-runtime-epsilon": [{
        "manifest": file("/manifest", manifest.as_bytes()),
        "version": { "name": "25.0.5", "released": "2026-10-01T00:00:00+00:00" },
    }] } });
    serve("/all.json", all.to_string().as_bytes()).await;

    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for name in ["jdk/bin/java.exe", "jdk/release"] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(name.as_bytes()).unwrap();
    }
    let zip = zip.finish().unwrap().into_inner();
    serve("/zip/java.zip", &zip).await;
    let asset = json!([{ "binary": { "package": {
        "checksum": hex(&sha2::Sha256::digest(&zip)),
        "link": format!("{}/zip/java.zip", server.uri()),
        "name": "java.zip",
        "size": zip.len(),
    } } }]);
    let assets = "/adoptium/v3/assets/latest/8/hotspot";
    serve(assets, asset.to_string().as_bytes()).await;
    server
}

/// Stop drops what is waited for, in the middle of a file that is being put on the disk.
/// The launcher goes on at once, also with the next start, and once the disk is done
/// nothing is left of the first; the Java that was there is as it was.
#[tokio::test]
async fn a_java_that_is_stopped_while_a_file_is_written_leaves_nothing() {
    let publishers = java_publishers().await;
    // The list of Mojang and its files one by one, the zip of the other, and what is in it.
    for (major, folder, held_at) in [
        (25, "mojang-25-jre", 1),
        (25, "mojang-25-jre", 2),
        (25, "mojang-25-jre", 3),
        (8, "adoptium-8-jre", 1),
        (8, "adoptium-8-jre", 2),
    ] {
        for starts_again in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let paths = mcsm_core::paths::Paths::with_roots(
                &root.path().join("home"),
                &root.path().join("local"),
            );
            // Broken: it has no `java.exe`.
            let old = paths.java.join(folder).join("release");
            std::fs::create_dir_all(old.parent().unwrap()).unwrap();
            std::fs::write(&old, "the old one").unwrap();

            let count = std::sync::atomic::AtomicU32::new(0);
            let (tell, mut writes) = unbounded_channel();
            let (open, opened) = std::sync::mpsc::channel::<()>();
            let opened = Mutex::new(opened);
            let http = mcsm_core::http::Http::new(&paths).unwrap();
            let http = http.with_settle(move |file| {
                if count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == held_at {
                    let _ = tell.send(());
                    // Also when the test fails and lets go of it.
                    let _ = opened.lock().unwrap().recv();
                }
                file.sync_all()
            });
            let java = mcsm_core::java::JavaStore::new(&paths).with_sources(
                &format!("{}/all.json", publishers.uri()),
                &format!("{}/adoptium", publishers.uri()),
            );
            let mut pc = Pc::new();
            let mut job = pc.job();
            job.outside = Arc::new(super::Web::new(Arc::new(http), Arc::new(java)));
            let folders = || {
                let entries = std::fs::read_dir(&paths.java).unwrap();
                entries.count()
            };

            let fetched = job
                .stoppable(async { Ok(job.outside.java(major, &|_, _| {}, &job.cancel).await?) });
            let stop = async {
                writes.recv().await.unwrap();
                job.cancel.cancel();
            };
            // What is held up here is so until the end of the test. Beside other programs that
            // take all processors a Java takes many seconds, and one request that is lost is
            // made again only after 30.
            let limit = Duration::from_secs(90);
            let both = async { tokio::join!(fetched, stop).0 };
            let stopped = tokio::time::timeout(limit, both).await;
            let stopped = stopped.expect("it does not wait for the disk");
            assert!(
                matches!(stopped, Err(Error::Core(mcsm_core::Error::Cancelled))),
                "{stopped:?}"
            );
            assert_eq!(std::fs::read(&old).unwrap(), b"the old one");
            assert_eq!(folders(), 2, "it is still written to");

            if starts_again {
                let again = CancellationToken::new();
                let next = job.outside.java(major, &|_, _| {}, &again);
                let next = tokio::time::timeout(limit, next).await;
                let exe = next.expect("it is not held up").unwrap();
                assert!(exe.is_file());
            }
            drop(open);
            let start = std::time::Instant::now();
            while folders() > 1 {
                assert!(
                    start.elapsed() < limit,
                    "{major}, {held_at}: it is still there"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(old.with_file_name("bin").exists(), starts_again);
            if !starts_again {
                assert_eq!(std::fs::read(&old).unwrap(), b"the old one");
            }
        }
    }
}
