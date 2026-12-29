//! What becomes of a file, folder or address the user puts in by hand, looked at
//! before anything goes into a server. Modrinth and the addresses are services
//! that run on this computer.

use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mcsm_core::Error;
use mcsm_core::content::facts::facts_of;
use mcsm_core::content::modrinth::Modrinth;
use mcsm_core::content::{Contents, Kind, Looked, OnBytes, Own};
use mcsm_core::http::Http;
use mcsm_core::model::{ArclightLoader, JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::store::Store;
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// The id of the one server of a test.
const ID: &str = "a";
/// An address at which nobody answers.
const NOWHERE: &str = "http://127.0.0.1:1/v2";

struct World {
    paths: Paths,
    store: Arc<Store>,
    http: Arc<Http>,
    server: PathBuf,
    contents: Arc<Contents>,
    dir: TempDir,
}

impl World {
    /// A listed server of this kind with an empty folder, and a `Contents` that
    /// asks at `modrinth` and takes addresses of that host for tests.
    fn new(kind: ServerKind, modrinth: &str) -> World {
        World::of(kind, modrinth, |http| http)
    }

    fn of(kind: ServerKind, modrinth: &str, limited: impl FnOnce(Http) -> Http) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let store = Arc::new(Store::open(&paths).unwrap());
        let server = dir.path().join("server");
        store.add(&server, &config(kind)).unwrap();
        let http = Http::new(&paths)
            .unwrap()
            .with_retry_delays([Duration::ZERO; 3]);
        let http = Arc::new(limited(http));
        let contents = contents(&paths, &store, &http, modrinth);
        World {
            paths,
            store,
            http,
            server,
            contents,
            dir,
        }
    }

    /// The same as the app finds it when it is started again.
    fn again(&self) -> Arc<Contents> {
        contents(&self.paths, &self.store, &self.http, NOWHERE)
    }

    fn put(&self, path: &str, bytes: &[u8]) -> PathBuf {
        let file = self.server.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        file
    }

    /// A file of the user's own, outside the server's folder.
    fn chosen(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let file = self.dir.path().join("chosen").join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        file
    }

    async fn look(&self, own: Own) -> mcsm_core::Result<Looked> {
        self.contents
            .look_at(ID, own, quiet(), CancellationToken::new())
            .await
    }

    async fn file(&self, name: &str, bytes: &[u8]) -> Looked {
        let file = self.chosen(name, bytes);
        self.look(Own::File(file)).await.unwrap()
    }

    /// What downloads have left in the cache.
    fn cached(&self) -> Vec<PathBuf> {
        let Ok(found) = fs::read_dir(self.paths.cache.join("content")) else {
            return Vec::new();
        };
        found.map(|entry| entry.unwrap().path()).collect()
    }
}

fn contents(paths: &Paths, store: &Arc<Store>, http: &Arc<Http>, modrinth: &str) -> Arc<Contents> {
    let modrinth = Modrinth::at(http.clone(), modrinth.to_string());
    Contents::new(paths, store.clone(), http.clone(), modrinth)
}

fn config(kind: ServerKind) -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: ID.to_string(),
        name: "서버".to_string(),
        kind,
        loader: (kind == ServerKind::Arclight).then_some(ArclightLoader::Forge),
        game: "1.21.1".to_string(),
        build: "7".to_string(),
        java: JavaChoice::Auto,
        java_major: 21,
        memory_mb: 2048,
        jvm_args: String::new(),
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        color: 0,
        settings_ready: false,
    }
}

fn quiet() -> OnBytes {
    Arc::new(|_, _| {})
}

fn zipped(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn plugin(name: &str, version: &str) -> Vec<u8> {
    zipped(&[("plugin.yml", &format!("name: {name}\nversion: {version}\n"))])
}

fn fabric_mod(name: &str, version: &str) -> Vec<u8> {
    let text = json!({ "id": name.to_lowercase(), "name": name, "version": version });
    zipped(&[("fabric.mod.json", &text.to_string())])
}

const PACK: &str = r#"{"pack":{"pack_format":48,"description":"a pack"}}"#;

fn data_pack() -> Vec<u8> {
    zipped(&[("pack.mcmeta", PACK), ("data/x/recipes/a.json", "{}")])
}

/// A zip that says nothing of what it is.
fn nothing_said() -> Vec<u8> {
    zipped(&[("readme.txt", "hello")])
}

fn hex(bytes: &[u8]) -> String {
    let digest = Sha512::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha512(bytes: &[u8]) -> mcsm_core::content::Sha512 {
    mcsm_core::content::Sha512(Sha512::digest(bytes).into())
}

/// A version as Modrinth gives it.
fn version(project: &str, number: &str, loaders: &[&str], environment: &str) -> Value {
    json!({
        "id": format!("{project}v{}", number.replace('.', "")),
        "project_id": project,
        "version_number": number,
        "version_type": "release",
        "date_published": "2026-12-01T12:00:00Z",
        "game_versions": ["1.21.1"],
        "loaders": loaders,
        "environment": environment,
        "dependencies": [],
        "files": [{
            "filename": "a.jar",
            "url": "https://cdn.modrinth.com/data/p/versions/v/a.jar",
            "hashes": { "sha512": "0".repeat(128) },
            "size": 1,
            "primary": true
        }]
    })
}

fn project(id: &str, title: &str) -> Value {
    json!({
        "id": id,
        "slug": id,
        "title": title,
        "icon_url": null,
        "categories": [],
        "additional_categories": []
    })
}

/// Makes the service know these files, each with its version, and the projects.
async fn knows(server: &MockServer, files: &[(&[u8], Value)], projects: Vec<Value>) {
    let found: serde_json::Map<String, Value> = files
        .iter()
        .map(|(bytes, version)| (hex(bytes), version.clone()))
        .collect();
    Mock::given(method("POST"))
        .and(path("/v2/version_files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(found))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v2/projects"))
        .respond_with(ResponseTemplate::new(200).set_body_json(projects))
        .mount(server)
        .await;
}

async fn serves(server: &MockServer, at: &str, answer: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(answer)
        .mount(server)
        .await;
}

fn bytes(body: Vec<u8>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_bytes(body)
}

fn moved_to(address: &str) -> ResponseTemplate {
    ResponseTemplate::new(302).insert_header("location", address)
}

fn junction(link: &Path, to: &Path) {
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(to)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

/// A data pack as a folder, below `dir`.
fn pack_folder(dir: &Path) -> PathBuf {
    fs::create_dir_all(dir.join("data/x/recipes")).unwrap();
    fs::write(dir.join("pack.mcmeta"), PACK).unwrap();
    fs::write(dir.join("data/x/recipes/a.json"), "{}").unwrap();
    dir.to_path_buf()
}

#[tokio::test]
async fn a_file_goes_to_the_folder_of_its_kind() {
    let paper = World::new(ServerKind::Paper, NOWHERE);
    let chosen = paper.chosen("ess-2.jar", &plugin("Essentials", "2.21.0"));
    let looked = paper.look(Own::File(chosen.clone())).await.unwrap();
    assert_eq!(
        looked,
        Looked {
            from: chosen.clone(),
            name: "ess-2.jar".to_string(),
            title: "Essentials".to_string(),
            version: Some("2.21.0".to_string()),
            kinds: vec![Kind::Plugin],
            known: None,
            has: None,
            fits: true,
            page: None,
            curseforge: false,
            sha512: Some(sha512(&plugin("Essentials", "2.21.0"))),
            has_sha512: None,
            facts: facts_of(&chosen).unwrap(),
            coming: None,
        }
    );
    // It stays where it is, and nothing is put anywhere.
    assert!(chosen.is_file());
    assert!(!paper.server.join("plugins").exists());
    assert!(paper.cached().is_empty());

    let pack = paper.file("terra.zip", &data_pack()).await;
    assert_eq!((pack.kinds, pack.fits), (vec![Kind::DataPack], true));
    assert_eq!(pack.title, "terra.zip");

    // A Paper server has no mods: it is asked about before it is put in.
    let mods = paper.file("s.jar", &fabric_mod("Sodium", "1")).await;
    assert_eq!((mods.kinds, mods.fits), (vec![Kind::Mod], false));

    let fabric = World::new(ServerKind::Fabric, NOWHERE);
    let looked = fabric.file("s.jar", &fabric_mod("Sodium", "1")).await;
    assert_eq!((looked.kinds, looked.fits), (vec![Kind::Mod], true));

    // Made for another mod loader, it can keep the server from starting.
    let forge = World::new(ServerKind::Forge, NOWHERE);
    let looked = forge.file("s.jar", &fabric_mod("Sodium", "1")).await;
    assert_eq!((looked.kinds, looked.fits), (vec![Kind::Mod], false));
}

#[tokio::test]
async fn the_tab_the_server_has_is_named_first() {
    let both = zipped(&[
        ("fabric.mod.json", r#"{"id":"m","name":"M"}"#),
        ("plugin.yml", "name: M\n"),
    ]);
    let world = World::new(ServerKind::Paper, NOWHERE);
    let looked = world.file("m.jar", &both).await;
    assert_eq!(looked.kinds, [Kind::Plugin, Kind::Mod]);
    assert!(looked.fits);
}

#[tokio::test]
async fn a_jar_is_no_data_pack_and_a_zip_is_no_mod() {
    let world = World::new(ServerKind::Fabric, NOWHERE);
    // Many mods carry a data pack of their own.
    let carrying = zipped(&[
        ("fabric.mod.json", r#"{"id":"m","name":"M"}"#),
        ("pack.mcmeta", PACK),
        ("data/m/recipes/a.json", "{}"),
    ]);
    assert_eq!(world.file("m.jar", &carrying).await.kinds, [Kind::Mod]);
    assert_eq!(world.file("m.zip", &carrying).await.kinds, [Kind::DataPack]);
}

#[tokio::test]
async fn a_folder_is_only_taken_as_a_data_pack() {
    let world = World::new(ServerKind::Vanilla, NOWHERE);
    let folder = pack_folder(&world.dir.path().join("My Pack"));
    let looked = world.look(Own::Folder(folder.clone())).await.unwrap();
    assert_eq!(looked.from, folder);
    assert_eq!(looked.name, "My Pack");
    assert_eq!(looked.title, "My Pack");
    assert_eq!(looked.kinds, [Kind::DataPack]);
    assert!(looked.fits && looked.known.is_none() && looked.has.is_none());

    let other = world.dir.path().join("photos");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("a.txt"), "a").unwrap();
    let refused = world.look(Own::Folder(other)).await;
    assert!(matches!(refused, Err(Error::NotContent)), "{refused:?}");

    // A file is no folder, and a folder no file.
    let file = world.chosen("a.zip", &data_pack());
    let refused = world.look(Own::Folder(file)).await;
    assert!(matches!(refused, Err(Error::NotContent)), "{refused:?}");
    let refused = world.look(Own::File(folder)).await;
    assert!(matches!(refused, Err(Error::NotContent)), "{refused:?}");
}

#[tokio::test]
async fn a_folder_with_a_link_anywhere_in_it_is_refused() {
    let world = World::new(ServerKind::Vanilla, NOWHERE);
    let elsewhere = world.dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();

    let deep = pack_folder(&world.dir.path().join("deep"));
    let inside = deep.join("data").join("x").join("recipes").join("more");
    junction(&inside, &elsewhere);
    let refused = world.look(Own::Folder(deep)).await;
    assert!(
        matches!(&refused, Err(Error::Link { name }) if name == "more"),
        "{refused:?}"
    );

    let itself = world.dir.path().join("linked");
    junction(&itself, &pack_folder(&world.dir.path().join("plain")));
    let refused = world.look(Own::Folder(itself)).await;
    assert!(matches!(refused, Err(Error::Link { .. })), "{refused:?}");
}

#[tokio::test]
async fn a_folder_that_is_deeper_than_any_pack_is_refused() {
    let world = World::new(ServerKind::Vanilla, NOWHERE);
    let pack = pack_folder(&world.dir.path().join("deep"));
    let mut inner = pack.join("data");
    for _ in 0..40 {
        inner.push("d");
    }
    fs::create_dir_all(&inner).unwrap();
    let refused = world.look(Own::Folder(pack)).await;
    assert!(matches!(refused, Err(Error::NotContent)), "{refused:?}");
}

#[tokio::test]
async fn a_folder_that_is_no_data_pack_is_not_looked_through() {
    let world = World::new(ServerKind::Vanilla, NOWHERE);
    let elsewhere = world.dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    // Such as the documents of the user: what is deep in them is not looked at.
    let documents = world.dir.path().join("documents");
    fs::create_dir_all(documents.join("inner")).unwrap();
    junction(&documents.join("inner").join("linked"), &elsewhere);
    let refused = world.look(Own::Folder(documents)).await;
    assert!(matches!(refused, Err(Error::NotContent)), "{refused:?}");
}

#[tokio::test]
async fn a_folder_with_the_name_of_a_device_in_it_is_refused() {
    let world = World::new(ServerKind::Vanilla, NOWHERE);
    let pack = pack_folder(&world.dir.path().join("devices"));
    // Only a path taken as it is written can make such a file.
    let file = pack.canonicalize().unwrap().join("data").join("CON.json");
    fs::write(&file, "{}").unwrap();
    let refused = world.look(Own::Folder(pack)).await;
    fs::remove_file(file).unwrap();
    assert!(
        matches!(&refused, Err(Error::BadName(name)) if name == "CON.json"),
        "{refused:?}"
    );
}

#[tokio::test]
async fn looking_through_a_folder_or_file_ends_with_a_cancel() {
    let world = World::new(ServerKind::Vanilla, NOWHERE);
    let elsewhere = world.dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    // Each would be refused for what is found if it were still looked through.
    let pack = pack_folder(&world.dir.path().join("pack"));
    junction(&pack.join("data").join("linked"), &elsewhere);
    let file = world.chosen("broken.zip", b"no zip");
    for own in [Own::Folder(pack), Own::File(file)] {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let refused = world.contents.look_at(ID, own, quiet(), cancel).await;
        assert!(matches!(refused, Err(Error::Cancelled)), "{refused:?}");
    }
}

#[tokio::test]
async fn what_is_no_jar_or_zip_is_refused() {
    let world = World::new(ServerKind::Paper, NOWHERE);
    for (name, content) in [
        ("notes.txt", plugin("A", "1")),
        ("a.jar.disabled", plugin("A", "1")),
        // A jar that is no zip keeps a server from starting.
        ("broken.jar", b"<html>not found</html>".to_vec()),
        ("broken.zip", b"".to_vec()),
    ] {
        let file = world.chosen(name, &content);
        let refused = world.look(Own::File(file.clone())).await;
        assert!(
            matches!(refused, Err(Error::NotContent)),
            "{name}: {refused:?}"
        );
        assert!(file.is_file());
    }
    let missing = world.look(Own::File(world.dir.path().join("no.jar"))).await;
    assert!(matches!(missing, Err(Error::Io { .. })), "{missing:?}");
}

#[tokio::test]
async fn a_file_that_modrinth_knows_is_one_of_modrinth() {
    let server = MockServer::start().await;
    let file = plugin("Ess", "2.0");
    let terra = data_pack();
    knows(
        &server,
        &[
            (&file, version("proj1", "2.21.0", &["paper"], "server_only")),
            (&terra, version("proj2", "3", &["datapack"], "server_only")),
        ],
        vec![project("proj1", "EssentialsX"), project("proj2", "Terra")],
    )
    .await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));

    let looked = world.file("secret-name.jar", &file).await;
    let known = looked.known.as_ref().unwrap();
    assert_eq!(
        (known.project.as_str(), known.id.as_str()),
        ("proj1", "proj1v2210")
    );
    assert_eq!(looked.title, "EssentialsX");
    assert_eq!(looked.version.as_deref(), Some("2.21.0"));
    assert_eq!(looked.kinds, [Kind::Plugin]);
    assert!(looked.fits);
    // A data pack has no name of its own, so the one of Modrinth tells.
    assert_eq!(world.file("t.zip", &terra).await.title, "Terra");
    for request in server.received_requests().await.unwrap() {
        let sent = format!("{}{}", request.url, String::from_utf8_lossy(&request.body));
        assert!(!sent.contains("secret-name"), "{sent}");
    }
}

#[tokio::test]
async fn what_modrinth_says_is_only_for_players_or_another_version_is_asked_about() {
    let server = MockServer::start().await;
    let players = fabric_mod("Players", "1");
    let older = fabric_mod("Older", "1");
    let mut old = version("proj2", "1", &["fabric"], "server_only");
    old["game_versions"] = json!(["1.20.1"]);
    knows(
        &server,
        &[
            (&players, version("proj1", "1", &["fabric"], "client_only")),
            (&older, old),
        ],
        Vec::new(),
    )
    .await;
    let world = World::new(ServerKind::Fabric, &format!("{}/v2", server.uri()));
    assert!(!world.file("players.jar", &players).await.fits);
    assert!(!world.file("older.jar", &older).await.fits);
}

#[tokio::test]
async fn a_file_that_says_nothing_is_what_modrinth_says_it_is() {
    let server = MockServer::start().await;
    let file = nothing_said();
    let made_for = version("proj1", "1", &["paper", "datapack"], "server_only");
    knows(&server, &[(&file, made_for)], Vec::new()).await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    // A jar is a plugin to the game, whatever else the version is made for.
    let looked = world.file("mystery.jar", &file).await;
    assert_eq!((looked.kinds, looked.fits), (vec![Kind::Plugin], true));
    assert_eq!(
        world.file("mystery.zip", &file).await.kinds,
        [Kind::DataPack]
    );
}

#[tokio::test]
async fn modrinth_adds_to_what_a_file_says_of_itself() {
    let server = MockServer::start().await;
    // A jar that carries a data pack and nothing of the plugin it is.
    let carrying = data_pack();
    let both = plugin("Both", "1");
    let as_pack = fabric_mod("Packed", "1");
    knows(
        &server,
        &[
            (&carrying, version("proj1", "1", &["paper"], "server_only")),
            (
                &both,
                version("proj2", "1", &["paper", "fabric"], "server_only"),
            ),
            (
                &as_pack,
                version("proj3", "1", &["datapack"], "server_only"),
            ),
        ],
        Vec::new(),
    )
    .await;
    let address = format!("{}/v2", server.uri());
    let paper = World::new(ServerKind::Paper, &address);
    let looked = paper.file("carrying.jar", &carrying).await;
    assert_eq!((looked.kinds, looked.fits), (vec![Kind::Plugin], true));
    // Of a zip, what Modrinth knows as a data pack is one.
    let looked = paper.file("packed.zip", &as_pack).await;
    assert_eq!((looked.kinds, looked.fits), (vec![Kind::DataPack], true));

    let fabric = World::new(ServerKind::Fabric, &address);
    let looked = fabric.file("both.jar", &both).await;
    assert_eq!(
        (looked.kinds, looked.fits),
        (vec![Kind::Mod, Kind::Plugin], true)
    );
}

#[tokio::test]
async fn what_the_server_has_no_folder_for_does_not_fit() {
    let world = World::new(ServerKind::Vanilla, NOWHERE);
    let looked = world.file("mystery.jar", &nothing_said()).await;
    assert_eq!((looked.kinds, looked.fits), (Vec::new(), false));
    let looked = world.file("mystery.zip", &nothing_said()).await;
    assert_eq!((looked.kinds, looked.fits), (Vec::new(), true));
}

#[tokio::test]
async fn a_zip_that_is_a_mod_or_plugin_is_refused() {
    // No server loads it: mods and plugins are read from jars only.
    let world = World::new(ServerKind::Fabric, NOWHERE);
    for content in [fabric_mod("A", "1"), plugin("A", "1")] {
        let file = world.chosen("a.zip", &content);
        let refused = world.look(Own::File(file)).await;
        assert!(matches!(refused, Err(Error::NotContent)), "{refused:?}");
    }
}

#[tokio::test]
async fn what_modrinth_has_only_for_something_else_does_not_fit() {
    let server = MockServer::start().await;
    let said = |text: &str| zipped(&[("readme.txt", text)]);
    let cases = [
        ("velocity.jar", vec!["velocity"], "1.21.1"),
        // No loader is told of it, so only the version decides.
        ("older.jar", vec![], "1.20.1"),
        ("older-plugin.jar", vec!["paper"], "1.20.1"),
        ("shader.zip", vec!["iris"], "1.21.1"),
        ("resources.zip", vec!["minecraft"], "1.21.1"),
        ("mod.zip", vec!["fabric"], "1.21.1"),
    ];
    let files: Vec<Vec<u8>> = cases.iter().map(|(name, ..)| said(name)).collect();
    let versions: Vec<(&[u8], Value)> = cases
        .iter()
        .zip(&files)
        .map(|((name, loaders, game), file)| {
            let mut made_for =
                version(name.split('.').next().unwrap(), "1", loaders, "server_only");
            made_for["game_versions"] = json!([game]);
            (file.as_slice(), made_for)
        })
        .collect();
    knows(&server, &versions, Vec::new()).await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    let mut fits = Vec::new();
    for ((name, ..), file) in cases.iter().zip(&files) {
        // Asked about, not refused.
        fits.push((*name, world.file(name, file).await.fits));
    }
    let none: Vec<(&str, bool)> = cases.iter().map(|(name, ..)| (*name, false)).collect();
    assert_eq!(fits, none);
}

#[tokio::test]
async fn a_call_that_is_cancelled_already_does_not_look() {
    let world = World::new(ServerKind::Vanilla, NOWHERE);
    // Each would be refused for what a look at it finds.
    let documents = world.dir.path().join("documents");
    fs::create_dir_all(&documents).unwrap();
    let asked = [
        Own::Folder(documents),
        Own::File(world.dir.path().join("gone.jar")),
        Own::File(world.chosen("notes.txt", b"notes")),
        Own::Url("no address".to_string()),
    ];
    let mut told = Vec::new();
    for own in asked {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let refused = world.contents.look_at(ID, own, quiet(), cancel).await;
        told.push(refused.unwrap_err().kind());
    }
    assert_eq!(told, ["cancelled"; 4]);
}

#[tokio::test]
async fn a_file_that_says_nothing_is_asked_about() {
    let world = World::new(ServerKind::Paper, NOWHERE);
    let looked = world.file("mystery.jar", &nothing_said()).await;
    assert_eq!(looked.kinds, []);
    // Which tab is asked, not whether it runs.
    assert!(looked.fits);
    assert_eq!(looked.title, "mystery.jar");
    assert_eq!(looked.version, None);
    assert_eq!(looked.has, None);
    let fabric = World::new(ServerKind::Fabric, NOWHERE);
    assert!(fabric.file("mystery.jar", &nothing_said()).await.fits);
}

#[tokio::test]
async fn the_same_mod_in_another_version_is_found() {
    let world = World::new(ServerKind::Fabric, NOWHERE);
    world.put("mods/lithium.jar", &fabric_mod("Lithium", "1"));
    world.put("mods/sodium-1.jar.disabled", &fabric_mod("Sodium", "1"));
    let looked = world.file("sodium-2.jar", &fabric_mod("Sodium", "2")).await;
    assert_eq!(looked.has.unwrap().as_str(), "mods/sodium-1.jar");
    let other = world.file("iris.jar", &fabric_mod("Iris", "1")).await;
    assert_eq!(other.has, None);
    // Of two that are there, the one that is on would be replaced.
    world.put("mods/sodium-z.jar", &fabric_mod("Sodium", "0"));
    let looked = world.file("sodium-2.jar", &fabric_mod("Sodium", "2")).await;
    assert_eq!(looked.has.unwrap().as_str(), "mods/sodium-z.jar");

    // A plugin has no id beside its name, which the server takes for one.
    let paper = World::new(ServerKind::Paper, NOWHERE);
    paper.put("plugins/vault-old.jar", &plugin("Vault", "1.6"));
    let looked = paper.file("Vault.jar", &plugin("vault", "1.7")).await;
    assert_eq!(looked.has.unwrap().as_str(), "plugins/vault-old.jar");
    // A mod of the same name is another thing than a plugin.
    let looked = paper.file("v.jar", &fabric_mod("Vault", "1")).await;
    assert_eq!(looked.has, None);
}

#[tokio::test]
async fn a_file_of_the_same_project_is_found_whatever_it_is_called() {
    let server = MockServer::start().await;
    let old = plugin("OldName", "1");
    let new = plugin("NewName", "2");
    knows(
        &server,
        &[
            (&old, version("proj1", "1", &["paper"], "server_only")),
            (&new, version("proj1", "2", &["paper"], "server_only")),
        ],
        Vec::new(),
    )
    .await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    world.put("plugins/old.jar", &old);
    // Nothing has been recognised yet: looking does that itself.
    let looked = world.file("new.jar", &new).await;
    assert_eq!(looked.has.unwrap().as_str(), "plugins/old.jar");
}

#[tokio::test]
async fn only_what_is_of_the_same_kind_is_replaced() {
    let server = MockServer::start().await;
    let pack = data_pack();
    let mod_of_it = fabric_mod("Terra", "2");
    let bare = nothing_said();
    knows(
        &server,
        &[
            (&pack, version("proj1", "1", &["datapack"], "server_only")),
            (
                &mod_of_it,
                version("proj1", "2", &["fabric"], "server_only"),
            ),
            // Nothing tells what this one is.
            (&bare, version("proj1", "3", &["minecraft"], "server_only")),
        ],
        Vec::new(),
    )
    .await;
    let world = World::new(ServerKind::Fabric, &format!("{}/v2", server.uri()));
    world.put("world/datapacks/terra.zip", &pack);
    assert_eq!(world.file("terra.jar", &mod_of_it).await.has, None);
    // A jar can only be a mod or plugin, and a zip only a data pack.
    assert_eq!(world.file("terra-2.jar", &bare).await.has, None);
    let looked = world.file("terra-2.zip", &bare).await;
    assert_eq!(looked.has.unwrap().as_str(), "world/datapacks/terra.zip");
    world.put("mods/terra.jar", &mod_of_it);
    let looked = world.file("terra-3.jar", &bare).await;
    assert_eq!(looked.has.unwrap().as_str(), "mods/terra.jar");
}

#[tokio::test]
async fn of_two_kinds_the_first_one_that_is_on_would_be_replaced() {
    // On Arclight with Forge the plugin in it runs, and the Fabric mod does not.
    let fabric_and_plugin = zipped(&[
        ("fabric.mod.json", r#"{"id":"both","name":"Both"}"#),
        ("plugin.yml", "name: Both\n"),
    ]);
    let forge_and_plugin = zipped(&[
        ("META-INF/mods.toml", "[[mods]]\nmodId = \"both\"\n"),
        ("plugin.yml", "name: Both\n"),
    ]);
    let world = World::new(ServerKind::Arclight, NOWHERE);
    let as_mod = world.put("mods/both.jar", &fabric_mod("Both", "1"));
    world.put("plugins/both.jar", &plugin("Both", "1"));
    let looked = world.file("new.jar", &fabric_and_plugin).await;
    assert_eq!(looked.kinds, [Kind::Plugin, Kind::Mod]);
    assert_eq!(looked.has.unwrap().as_str(), "plugins/both.jar");

    // One that is on comes first, of whichever kind.
    fs::rename(as_mod, world.server.join("mods/both.jar.disabled")).unwrap();
    let looked = world.file("new.jar", &forge_and_plugin).await;
    assert_eq!(looked.kinds, [Kind::Mod, Kind::Plugin]);
    assert_eq!(looked.has.unwrap().as_str(), "plugins/both.jar");
}

#[tokio::test]
async fn the_first_file_of_ones_own_is_warned_about_once() {
    let world = World::new(ServerKind::Paper, NOWHERE);
    assert!(world.contents.must_warn(ID));
    // Asking does not count as having warned.
    assert!(world.contents.must_warn(ID));
    world.contents.warned(ID);
    assert!(!world.contents.must_warn(ID));
    // Nor after the app is started again.
    assert!(!world.again().must_warn(ID));
}

#[tokio::test]
async fn an_address_has_to_be_https_and_name_a_jar_or_zip() {
    let world = World::new(ServerKind::Paper, NOWHERE);
    for address in [
        "http://files.invalid/a.jar",
        "ftp://files.invalid/a.jar",
        "file:///C:/a.jar",
        "files.invalid/a.jar",
        "",
        // Into this computer or the home network.
        "https://localhost/a.jar",
        "https://LOCALHOST./a.jar",
        "https://127.0.0.1/a.jar",
        "https://127.9.9.9:8443/a.jar",
        "https://2130706433/a.jar",
        "https://10.0.0.1/a.jar",
        "https://172.16.0.1/a.jar",
        "https://172.31.255.255/a.jar",
        "https://192.168.0.1/a.jar",
        "https://169.254.1.1/a.jar",
        "https://0.0.0.0/a.jar",
        "https://[::1]/a.jar",
        "https://[fc00::1]/a.jar",
        "https://[fd12:3456::1]/a.jar",
        "https://[fe80::1]/a.jar",
        "https://[::ffff:192.168.0.1]/a.jar",
    ] {
        let refused = world.look(Own::Url(address.to_string())).await;
        assert!(
            matches!(refused, Err(Error::BadAddress)),
            "{address}: {refused:?}"
        );
    }
    for address in [
        "https://files.invalid/a.exe",
        "https://files.invalid/a.jar/",
        "https://files.invalid/download?file=a.jar",
        "https://files.invalid/page#a.jar",
        "https://files.invalid",
    ] {
        let refused = world.look(Own::Url(address.to_string())).await;
        assert!(
            matches!(refused, Err(Error::NotContent)),
            "{address}: {refused:?}"
        );
    }
    // Names that would leave the folder, or are a device's.
    for address in [
        "https://files.invalid/%2E%2E%2Fa.jar",
        "https://files.invalid/a%5Cb.jar",
        "https://files.invalid/a%00.jar",
        "https://files.invalid/CON.jar",
        "https://files.invalid/%FF.jar",
    ] {
        let refused = world.look(Own::Url(address.to_string())).await;
        assert!(
            matches!(&refused, Err(Error::BadName(name)) if name.is_empty()),
            "{address}: {refused:?}"
        );
    }
    assert!(world.cached().is_empty());
}

#[tokio::test]
async fn a_download_goes_to_the_cache_under_a_name_of_the_apps_own() {
    let server = MockServer::start().await;
    let file = plugin("Vault", "1.7");
    let answer = bytes(file.clone())
        .insert_header("content-disposition", r#"attachment; filename="other.exe""#);
    serves(&server, "/files/My%20Vault.jar", answer).await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    let done = Arc::new(Mutex::new(0));
    let seen = done.clone();
    let on: OnBytes = Arc::new(move |bytes, _| *seen.lock().unwrap() = bytes);

    let address = format!("{}/files/My%20Vault.jar?key=secret#here", server.uri());
    let looked = world
        .contents
        .look_at(ID, Own::Url(address), on, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(looked.name, "My Vault.jar");
    assert_eq!(looked.title, "Vault");
    assert_eq!(looked.kinds, [Kind::Plugin]);
    assert_eq!(looked.page, None);
    assert_eq!(world.cached(), std::slice::from_ref(&looked.from));
    let kept = looked.from.file_name().unwrap().to_str().unwrap();
    assert!(!kept.contains("Vault"), "{kept}");
    assert_eq!(fs::read(&looked.from).unwrap(), file);
    assert_eq!(*done.lock().unwrap(), file.len() as u64);
}

#[tokio::test]
async fn a_download_is_followed_to_where_it_moved() {
    let server = MockServer::start().await;
    serves(&server, "/a.jar", moved_to("/elsewhere")).await;
    serves(&server, "/elsewhere", bytes(plugin("A", "1"))).await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    let looked = world
        .look(Own::Url(format!("{}/a.jar", server.uri())))
        .await
        .unwrap();
    assert_eq!(looked.name, "a.jar");
}

#[tokio::test]
async fn a_download_that_is_refused_leaves_nothing() {
    let server = MockServer::start().await;
    serves(&server, "/gone.jar", ResponseTemplate::new(404)).await;
    serves(&server, "/page.jar", bytes(b"<html></html>".to_vec())).await;
    serves(&server, "/big.zip", bytes(vec![0; 2000])).await;
    serves(
        &server,
        "/plain.jar",
        moved_to("http://files.invalid/a.jar"),
    )
    .await;
    serves(
        &server,
        "/inward.jar",
        moved_to("https://127.0.0.1:1/a.jar"),
    )
    .await;
    serves(&server, "/home.jar", moved_to("https://192.168.0.1/a.jar")).await;
    serves(&server, "/name.jar", moved_to("https://localhost:1/a.jar")).await;
    let address = format!("{}/v2", server.uri());
    let world = World::of(ServerKind::Paper, &address, |http| {
        http.with_limits(1 << 20, 1000)
    });
    let look = async |file: &str| {
        let address = format!("{}/{file}", server.uri());
        world.look(Own::Url(address)).await
    };

    let refused = look("gone.jar").await;
    assert!(
        matches!(refused, Err(Error::HttpStatus(404))),
        "{refused:?}"
    );
    let refused = look("page.jar").await;
    assert!(matches!(refused, Err(Error::NotContent)), "{refused:?}");
    let refused = look("big.zip").await;
    assert!(
        matches!(&refused, Err(Error::BadAnswer { url, .. }) if url.is_empty()),
        "{refused:?}"
    );
    for moved in ["plain.jar", "inward.jar", "home.jar", "name.jar"] {
        let refused = look(moved).await;
        assert!(
            matches!(refused, Err(Error::BadAddress)),
            "{moved}: {refused:?}"
        );
    }
    assert!(world.cached().is_empty(), "{:?}", world.cached());
}

#[tokio::test]
async fn an_error_does_not_carry_the_address() {
    let world = World::new(ServerKind::Paper, NOWHERE);
    // Nobody answers there.
    let address = "http://127.0.0.1:1/secret-name.jar?key=hidden";
    let refused = world.look(Own::Url(address.to_string())).await.unwrap_err();
    assert!(matches!(refused, Error::Offline), "{refused:?}");
    let told = format!("{refused} {refused:?}");
    for part in ["127.0.0.1", "secret-name", "hidden"] {
        assert!(!told.contains(part), "{told}");
    }
}

#[tokio::test]
async fn a_cancelled_download_is_gone() {
    let server = MockServer::start().await;
    let slow = bytes(plugin("A", "1")).set_delay(Duration::from_secs(30));
    serves(&server, "/slow.jar", slow).await;
    serves(&server, "/a.jar", bytes(plugin("A", "1"))).await;
    // Cancelled while Modrinth is asked about what has come.
    Mock::given(method("POST"))
        .and(path("/v2/version_files"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));

    for (file, at) in [("slow.jar", "/slow.jar"), ("a.jar", "/v2/version_files")] {
        let cancel = CancellationToken::new();
        let own = Own::Url(format!("{}/{file}", server.uri()));
        let looking = world.contents.look_at(ID, own, quiet(), cancel.clone());
        let cancelling = async {
            loop {
                let requests = server.received_requests().await.unwrap();
                if requests.iter().any(|request| request.url.path() == at) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            cancel.cancel();
        };
        let (refused, ()) = tokio::join!(looking, cancelling);
        assert!(
            matches!(refused, Err(Error::Cancelled)),
            "{file}: {refused:?}"
        );
        assert!(world.cached().is_empty(), "{file}");
    }
}

#[tokio::test]
async fn a_server_that_is_not_listed_takes_nothing() {
    let world = World::new(ServerKind::Paper, NOWHERE);
    let file = world.chosen("a.jar", &plugin("A", "1"));
    let refused = world
        .contents
        .look_at("other", Own::File(file), quiet(), CancellationToken::new())
        .await;
    assert!(
        matches!(refused, Err(Error::UnknownServer(_))),
        "{refused:?}"
    );
}

/// A plugin with a file in it that is stored as it is, of which `broken` turns
/// one byte, so that it does not fit its checksum.
fn plugin_with_a_file(broken: bool) -> Vec<u8> {
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.yml", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"name: A\nversion: 1\n").unwrap();
    zip.start_file("a/Main.class", stored).unwrap();
    zip.write_all(b"the program of the plugin").unwrap();
    let mut bytes = zip.finish().unwrap().into_inner();
    if broken {
        let at = bytes.windows(7).position(|part| part == b"program");
        bytes[at.unwrap()] ^= 1;
    }
    bytes
}

#[tokio::test]
async fn a_jar_that_is_broken_inside_is_refused() {
    let server = MockServer::start().await;
    serves(&server, "/a.jar", bytes(plugin_with_a_file(true))).await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    let chosen = world.chosen("a.jar", &plugin_with_a_file(true));
    let address = format!("{}/a.jar", server.uri());
    for own in [Own::File(chosen), Own::Url(address)] {
        let refused = world.look(own).await;
        assert!(
            matches!(&refused, Err(Error::Io { source, .. })
                if source.kind() == std::io::ErrorKind::InvalidData),
            "{refused:?}"
        );
    }
    assert!(world.cached().is_empty());
    let whole = world.file("b.jar", &plugin_with_a_file(false)).await;
    assert_eq!(whole.title, "A");
}

#[tokio::test]
async fn a_look_tells_by_what_the_change_knows_both_files() {
    let world = World::new(ServerKind::Fabric, NOWHERE);
    let old = fabric_mod("Sodium", "1");
    world.put("mods/sodium-1.jar", &old);
    let new = fabric_mod("Sodium", "2");
    let looked = world.file("sodium-2.jar", &new).await;
    assert_eq!(looked.sha512, Some(sha512(&new)));
    assert_eq!(looked.has_sha512, Some(sha512(&old)));
    assert_eq!(looked.facts.id.as_deref(), Some("sodium"));
}

#[tokio::test]
async fn a_download_that_is_looked_at_again_keeps_its_name() {
    let server = MockServer::start().await;
    serves(&server, "/a.jar", bytes(plugin("A", "1"))).await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    let address = format!("{}/a.jar", server.uri());
    let looked = world.look(Own::Url(address)).await.unwrap();
    let again = Own::Downloaded {
        file: looked.from.clone(),
        name: looked.name.clone(),
    };
    assert_eq!(world.look(again).await.unwrap(), looked);
}

#[tokio::test]
async fn a_download_goes_from_the_cache_after_thirty_days() {
    let server = MockServer::start().await;
    serves(&server, "/a.jar", bytes(plugin("A", "1"))).await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    let address = format!("{}/a.jar", server.uri());
    let looked = world.look(Own::Url(address)).await.unwrap();
    // As an earlier version of the app named what it fetched, too.
    let earlier = looked
        .from
        .with_file_name("own-0123456789abcdef0123456789abcdef");
    fs::copy(&looked.from, &earlier).unwrap();
    world.contents.expire();
    assert_eq!(world.cached().len(), 2);

    let then = std::time::SystemTime::now() - Duration::from_secs(31 * 24 * 60 * 60);
    for file in world.cached() {
        let opened = fs::OpenOptions::new().write(true).open(file).unwrap();
        opened.set_modified(then).unwrap();
    }
    world.contents.expire();
    assert_eq!(world.cached(), Vec::<PathBuf>::new());
}
