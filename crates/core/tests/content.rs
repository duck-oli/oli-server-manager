//! Which mods, plugins and data packs a server has, in folders made for a test,
//! and what is made of them with a Modrinth that runs on this computer.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use mcsm_core::Error;
use mcsm_core::content::modrinth::Modrinth;
use mcsm_core::content::{Contents, From, Item, ItemId, Kind, Newer};
use mcsm_core::http::Http;
use mcsm_core::model::{ArclightLoader, JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::store::Store;
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};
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
    _dir: TempDir,
}

impl World {
    /// A listed server of this kind with an empty folder, and a `Contents` that
    /// asks at `modrinth`.
    fn new(kind: ServerKind, modrinth: &str) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let store = Arc::new(Store::open(&paths).unwrap());
        let server = dir.path().join("server");
        store.add(&server, &config(kind)).unwrap();
        let http = Arc::new(Http::new(&paths).unwrap());
        let contents = contents(&paths, &store, &http, modrinth);
        World {
            paths,
            store,
            http,
            server,
            contents,
            _dir: dir,
        }
    }

    /// The same as the app finds it when it is started again.
    fn again(&self, modrinth: &str) -> Arc<Contents> {
        contents(&self.paths, &self.store, &self.http, modrinth)
    }

    fn put(&self, path: &str, bytes: &[u8]) -> PathBuf {
        let file = self.server.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        file
    }

    fn record(&self) -> PathBuf {
        self.paths.state.join("content").join(format!("{ID}.json"))
    }

    async fn list(&self, kind: Kind) -> Vec<Item> {
        self.contents.list(ID, kind).await.unwrap()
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

fn data_pack(extra: &str) -> Vec<u8> {
    zipped(&[("pack.mcmeta", PACK), (extra, "{}")])
}

fn hex(bytes: &[u8]) -> String {
    let digest = Sha512::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A version as Modrinth gives it. Later `day`s are published later.
fn version(project: &str, id: &str, number: &str, channel: &str, day: u8) -> Value {
    json!({
        "id": id,
        "project_id": project,
        "version_number": number,
        "version_type": channel,
        "date_published": format!("2026-12-{day:02}T12:00:00Z"),
        "game_versions": ["1.21.1"],
        "loaders": ["paper", "spigot"],
        "environment": "server_only",
        "dependencies": [],
        "files": [{
            "filename": format!("{id}.jar"),
            "url": format!("https://cdn.modrinth.com/data/{project}/versions/{id}/{id}.jar"),
            "hashes": { "sha512": "0".repeat(128) },
            "size": 1,
            "primary": true
        }]
    })
}

fn project(id: &str, slug: &str, title: &str, categories: &[&str]) -> Value {
    json!({
        "id": id,
        "slug": slug,
        "title": title,
        "icon_url": format!("https://cdn.modrinth.com/data/{id}/icon.webp"),
        "categories": categories,
        "additional_categories": []
    })
}

/// What a Modrinth of a test knows. Files are named by their bytes.
#[derive(Default, Clone)]
struct Known {
    files: HashMap<String, Value>,
    projects: Vec<Value>,
    releases: HashMap<String, Value>,
    betas: HashMap<String, Value>,
}

fn hashes(request: &Request) -> Vec<String> {
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    serde_json::from_value(body["hashes"].clone()).unwrap()
}

/// The entries of `known` that were asked about.
fn of(known: &HashMap<String, Value>, asked: &[String]) -> Value {
    let found = asked
        .iter()
        .filter_map(|hash| Some((hash.clone(), known.get(hash)?.clone())));
    Value::Object(found.collect())
}

/// A service on this computer that knows this, and its address.
async fn modrinth(known: Known) -> (MockServer, String) {
    let server = MockServer::start().await;
    let files = known.files;
    Mock::given(method("POST"))
        .and(path("/v2/version_files"))
        .respond_with(move |request: &Request| {
            ResponseTemplate::new(200).set_body_json(of(&files, &hashes(request)))
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v2/projects"))
        .respond_with(ResponseTemplate::new(200).set_body_json(known.projects))
        .mount(&server)
        .await;
    let (releases, betas) = (known.releases, known.betas);
    Mock::given(method("POST"))
        .and(path("/v2/version_files/update"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let mut newest = releases.clone();
            if body["version_types"]
                .as_array()
                .unwrap()
                .contains(&json!("beta"))
            {
                newest.extend(betas.clone());
            }
            ResponseTemplate::new(200).set_body_json(of(&newest, &hashes(request)))
        })
        .mount(&server)
        .await;
    let address = format!("{}/v2", server.uri());
    (server, address)
}

async fn asked(server: &MockServer, at: &str) -> Vec<Request> {
    let requests = server.received_requests().await.unwrap();
    requests
        .into_iter()
        .filter(|request| request.url.path() == at)
        .collect()
}

fn named<'a>(items: &'a [Item], file: &str) -> &'a Item {
    let found = items.iter().find(|item| item.file == file);
    found.unwrap_or_else(|| panic!("{file} is not listed: {items:?}"))
}

fn files(items: &[Item]) -> Vec<&str> {
    let mut files: Vec<&str> = items.iter().map(|item| item.file.as_str()).collect();
    files.sort_unstable();
    files
}

/// Keeps every other handle from reading the file, so that one that reads it
/// after all finds nothing.
fn keep_unread(file: &Path) -> File {
    OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(file)
        .unwrap()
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

#[tokio::test]
async fn what_is_in_the_folder_is_listed_without_the_internet() {
    let world = World::new(ServerKind::Paper, NOWHERE);
    world.put("plugins/essentials-2.jar", &plugin("Essentials", "2.21.0"));
    world.put("plugins/off.jar.disabled", &plugin("Vault", "1.7"));
    world.put("plugins/bare.jar", b"not a zip");
    world.put("plugins/readme.txt", b"no plugin");
    world.put("plugins/Essentials/inside.jar", &plugin("Inside", "1"));
    world.put(
        "plugins/.paper-remapped/remapped.jar",
        &plugin("Remapped", "1"),
    );

    let items = world.list(Kind::Plugin).await;
    assert_eq!(
        files(&items),
        ["bare.jar", "essentials-2.jar", "off.jar.disabled"]
    );
    let essentials = named(&items, "essentials-2.jar");
    assert_eq!(essentials.name, "Essentials");
    assert_eq!(essentials.version.as_deref(), Some("2.21.0"));
    assert_eq!(essentials.at.as_str(), "plugins/essentials-2.jar");
    assert_eq!(essentials.from, From::Own);
    assert!(essentials.on && essentials.fits && !essentials.in_pack);
    assert_eq!(
        (&essentials.newer, &essentials.waiting, &essentials.before),
        (&None, &None, &None)
    );
    let off = named(&items, "off.jar.disabled");
    assert_eq!((off.name.as_str(), off.on), ("Vault", false));
    assert_eq!(off.at.as_str(), "plugins/off.jar");
    let bare = named(&items, "bare.jar");
    assert_eq!((bare.name.as_str(), &bare.version), ("bare.jar", &None));

    let refused = world.contents.recognise(ID).await;
    assert!(matches!(refused, Err(Error::Offline)), "{refused:?}");
    assert_eq!(world.list(Kind::Plugin).await, items);
    assert_eq!(world.contents.updates(ID), 0);
    // A Paper server has no mods, whatever is in a folder called so.
    world.put("mods/a.jar", &fabric_mod("A", "1"));
    assert!(world.list(Kind::Mod).await.is_empty());
}

#[tokio::test]
async fn a_file_of_modrinth_gets_its_name_and_its_newer_version() {
    let bytes = plugin("Ess", "2.0");
    let known = Known {
        files: [(
            hex(&bytes),
            version("proj1", "old1", "2.21.0", "release", 1),
        )]
        .into(),
        projects: vec![project("proj1", "essentialsx", "EssentialsX", &["utility"])],
        releases: [(
            hex(&bytes),
            version("proj1", "new1", "2.22.0", "release", 5),
        )]
        .into(),
        ..Known::default()
    };
    let (server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/secret-name.jar", &bytes);
    let mut changed = world.contents.changed();

    world.contents.recognise(ID).await.unwrap();
    assert!(changed.has_changed().unwrap());
    let item = world.list(Kind::Plugin).await.remove(0);
    assert_eq!(item.name, "EssentialsX");
    assert_eq!(item.version.as_deref(), Some("2.21.0"));
    assert_eq!(
        item.from,
        From::Modrinth {
            project: "proj1".to_string(),
            slug: "essentialsx".to_string(),
            version: "old1".to_string(),
        }
    );
    assert_eq!(
        item.icon.as_deref(),
        Some("https://cdn.modrinth.com/data/proj1/icon.webp")
    );
    assert_eq!(item.newer, None);

    changed.mark_unchanged();
    world.contents.look_for_updates(ID).await.unwrap();
    assert!(changed.has_changed().unwrap());
    let newer = Newer {
        version: "new1".to_string(),
        number: "2.22.0".to_string(),
        beta: false,
    };
    assert_eq!(world.list(Kind::Plugin).await[0].newer, Some(newer));
    assert_eq!(world.contents.updates(ID), 1);

    // Asked again at once, as by another opening of the tab, nobody is asked. The list
    // for friends had a question of its own.
    let before = asked(&server, "/v2/version_files").await.len();
    changed.mark_unchanged();
    world.contents.recognise(ID).await.unwrap();
    world.contents.look_for_updates(ID).await.unwrap();
    assert!(!changed.has_changed().unwrap());
    assert_eq!(asked(&server, "/v2/version_files").await.len(), before);
    assert_eq!(asked(&server, "/v2/version_files/update").await.len(), 1);
    for request in server.received_requests().await.unwrap() {
        let sent = format!("{}{}", request.url, String::from_utf8_lossy(&request.body));
        assert!(!sent.contains("secret-name"), "{sent}");
    }

    // What was found is there when the app is started again, without asking.
    let again = world.again(NOWHERE);
    again.recognise(ID).await.unwrap();
    let item = again.list(ID, Kind::Plugin).await.unwrap().remove(0);
    assert_eq!(item.name, "EssentialsX");
    assert!(matches!(item.from, From::Modrinth { .. }));
}

#[tokio::test]
async fn a_file_that_was_put_in_or_taken_out_by_hand_is_seen() {
    let bytes = plugin("One", "1");
    let known = Known {
        files: [(hex(&bytes), version("proj1", "v1", "1", "release", 1))].into(),
        projects: vec![project("proj1", "one", "One of Modrinth", &[])],
        releases: [(hex(&bytes), version("proj1", "v2", "2", "release", 5))].into(),
        ..Known::default()
    };
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    assert!(world.list(Kind::Plugin).await.is_empty());

    let one = world.put("plugins/one.jar", &bytes);
    assert_eq!(files(&world.list(Kind::Plugin).await), ["one.jar"]);
    world.contents.recognise(ID).await.unwrap();
    world.contents.look_for_updates(ID).await.unwrap();
    assert_eq!(world.contents.updates(ID), 1);

    world.put("plugins/two.jar", &plugin("Two", "2"));
    let items = world.list(Kind::Plugin).await;
    assert_eq!(files(&items), ["one.jar", "two.jar"]);
    assert_eq!(named(&items, "two.jar").name, "Two");

    fs::remove_file(one).unwrap();
    let mut changed = world.contents.changed();
    assert_eq!(files(&world.list(Kind::Plugin).await), ["two.jar"]);
    // The count in the menu goes with the file.
    assert_eq!(world.contents.updates(ID), 0);
    assert!(changed.has_changed().unwrap());
    // Looking again changes nothing, so nobody is told to look once more.
    changed.mark_unchanged();
    world.list(Kind::Plugin).await;
    assert!(!changed.has_changed().unwrap());
}

#[tokio::test]
async fn only_files_that_changed_are_read_again() {
    let (kept, other) = (plugin("Kept", "1"), plugin("Alpha", "1"));
    let (server, address) = modrinth(Known::default()).await;
    let world = World::new(ServerKind::Paper, &address);
    let kept = world.put("plugins/kept.jar", &kept);
    let changes = world.put("plugins/changes.jar", &other);
    world.contents.recognise(ID).await.unwrap();
    let items = world.list(Kind::Plugin).await;

    let held = (keep_unread(&kept), keep_unread(&changes));
    world.contents.recognise(ID).await.unwrap();
    assert_eq!(world.list(Kind::Plugin).await, items);
    // Nor after the app is started again are they hashed once more: a file that
    // could not be would leave the record.
    let record = fs::read(world.record()).unwrap();
    world.again(&address).recognise(ID).await.unwrap();
    assert_eq!(fs::read(world.record()).unwrap(), record);
    drop(held);
    // A file that was hashed again would be asked about again.
    world.contents.recognise(ID).await.unwrap();
    world.again(&address).recognise(ID).await.unwrap();
    assert_eq!(asked(&server, "/v2/version_files").await.len(), 1);

    // As long as before, but written later.
    let written = fs::metadata(&changes).unwrap().modified().unwrap();
    fs::write(&changes, plugin("Omega", "1")).unwrap();
    File::options()
        .write(true)
        .open(&changes)
        .unwrap()
        .set_modified(written + Duration::from_secs(2))
        .unwrap();
    let _held = keep_unread(&kept);
    world.contents.recognise(ID).await.unwrap();
    let items = world.list(Kind::Plugin).await;
    assert_eq!(named(&items, "changes.jar").name, "Omega");
    assert_eq!(named(&items, "kept.jar").name, "Kept");
    let questions = asked(&server, "/v2/version_files").await;
    assert_eq!(questions.len(), 2);
    assert_eq!(hashes(&questions[1]), [hex(&plugin("Omega", "1"))]);
}

#[tokio::test]
async fn two_files_of_one_mod_and_an_off_one_beside_an_on_one_are_all_listed() {
    let world = World::new(ServerKind::Fabric, NOWHERE);
    world.put("mods/sodium-1.jar", &fabric_mod("Sodium", "1"));
    world.put("mods/sodium-2.jar", &fabric_mod("Sodium", "2"));
    world.put("mods/lithium.jar", &fabric_mod("Lithium", "1"));
    world.put("mods/lithium.jar.disabled", &fabric_mod("Lithium", "1"));
    // To Windows this is the name of the next one.
    world.put("mods/Case.jar.disabled", &fabric_mod("Case", "1"));
    world.put("mods/case.JAR", &fabric_mod("Case", "2"));

    let items = world.list(Kind::Mod).await;
    assert_eq!(items.len(), 6);
    let mut ids: Vec<&str> = items.iter().map(|item| item.at.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [
            "mods/Case.jar.disabled",
            "mods/case.JAR",
            "mods/lithium.jar",
            "mods/lithium.jar.disabled",
            "mods/sodium-1.jar",
            "mods/sodium-2.jar",
        ]
    );
    assert!(named(&items, "lithium.jar").on);
    assert!(!named(&items, "lithium.jar.disabled").on);
    for file in ["mods/sodium-1.jar", "mods/lithium.jar.disabled"] {
        assert!(world.server.join(file).is_file(), "{file} was touched");
    }
}

#[tokio::test]
async fn data_packs_follow_the_name_of_the_world_and_can_be_folders() {
    let world = World::new(ServerKind::Vanilla, NOWHERE);
    world.put("server.properties", b"level-name=islands\n");
    world.put(
        "islands/datapacks/terra.zip",
        &data_pack("data/terra/worldgen/biome/a.json"),
    );
    world.put(
        "islands/datapacks/off.zip.disabled",
        &data_pack("data/off/recipes/a.json"),
    );
    world.put("islands/datapacks/folded/pack.mcmeta", PACK.as_bytes());
    // The game reads a folder whatever it is called.
    world.put(
        "islands/datapacks/old.disabled/pack.mcmeta",
        PACK.as_bytes(),
    );
    world.put("islands/datapacks/notes/readme.txt", b"no pack");
    world.put("islands/datapacks/plugin.jar", &plugin("No", "1"));
    world.put(
        "islands/datapacks-disabled/aside/pack.mcmeta",
        PACK.as_bytes(),
    );
    world.put(
        "islands/datapacks-disabled/aside.zip",
        &data_pack("data/a/b.json"),
    );
    world.put("world/datapacks/elsewhere.zip", &data_pack("data/a/b.json"));

    let items = world.list(Kind::DataPack).await;
    let mut listed: Vec<(&str, bool)> = items
        .iter()
        .map(|item| (item.at.as_str(), item.on))
        .collect();
    listed.sort_unstable();
    assert_eq!(
        listed,
        [
            ("islands/datapacks/aside", false),
            ("islands/datapacks/aside.zip", false),
            ("islands/datapacks/folded", true),
            ("islands/datapacks/off.zip", false),
            ("islands/datapacks/old.disabled", true),
            ("islands/datapacks/terra.zip", true),
        ]
    );
    assert!(named(&items, "terra.zip").makes_terrain);
    assert!(!named(&items, "folded").makes_terrain);
    assert_eq!(named(&items, "folded").name, "folded");
    // Which are folders is told, not read off the name: also of one that is off.
    let mut folders: Vec<&str> = items
        .iter()
        .filter(|item| item.folder)
        .map(|item| item.file.as_str())
        .collect();
    folders.sort_unstable();
    assert_eq!(folders, ["aside", "folded", "old.disabled"]);
    // A folder is none of Modrinth's files, and nothing is asked of it.
    assert_eq!(named(&items, "folded").from, From::Own);

    world.put("server.properties", b"level-name=world\n");
    assert_eq!(files(&world.list(Kind::DataPack).await), ["elsewhere.zip"]);
    // A name that leaves the server's folder is no place for data packs.
    world.put("server.properties", b"level-name=../islands\n");
    assert!(world.list(Kind::DataPack).await.is_empty());
}

#[tokio::test]
async fn a_newer_beta_is_offered_only_to_a_beta() {
    let (stable, early) = (plugin("Stable", "1"), plugin("Early", "1"));
    let known = Known {
        files: [
            (hex(&stable), version("proj1", "s1", "1.0", "release", 1)),
            (hex(&early), version("proj2", "e1", "1.0-beta", "beta", 1)),
        ]
        .into(),
        projects: vec![
            project("proj1", "stable", "Stable", &[]),
            project("proj2", "early", "Early", &[]),
        ],
        // The newest release of the one that is a beta is older than it is.
        releases: [
            (hex(&stable), version("proj1", "s1", "1.0", "release", 1)),
            (hex(&early), version("proj2", "e0", "0.9", "release", 1)),
        ]
        .into(),
        betas: [
            (hex(&stable), version("proj1", "s2", "1.1-beta", "beta", 9)),
            (hex(&early), version("proj2", "e2", "1.1-beta", "beta", 9)),
        ]
        .into(),
    };
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/stable.jar", &stable);
    world.put("plugins/early.jar", &early);
    world.contents.look_for_updates(ID).await.unwrap();

    let items = world.list(Kind::Plugin).await;
    assert_eq!(named(&items, "stable.jar").newer, None);
    let newer = named(&items, "early.jar").newer.as_ref().unwrap();
    assert_eq!((newer.version.as_str(), newer.beta), ("e2", true));
    assert_eq!(world.contents.updates(ID), 1);
}

#[tokio::test]
async fn what_fits_the_server_now_is_newer_even_if_it_was_published_first() {
    let bytes = plugin("Moved", "1");
    let mut old = version("proj1", "forold", "1.0", "release", 9);
    old["game_versions"] = json!(["1.20.1"]);
    let known = Known {
        files: [(hex(&bytes), old)].into(),
        projects: vec![project("proj1", "moved", "Moved", &[])],
        // No release fits, so the beta that does is offered.
        betas: [(hex(&bytes), version("proj1", "fornew", "1.0", "beta", 2))].into(),
        ..Known::default()
    };
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/moved.jar", &bytes);
    world.contents.look_for_updates(ID).await.unwrap();

    let item = world.list(Kind::Plugin).await.remove(0);
    assert!(!item.fits);
    assert_eq!(item.newer.unwrap().version, "fornew");
}

#[tokio::test]
async fn a_damaged_record_is_made_anew() {
    let bytes = plugin("One", "1");
    let known = Known {
        files: [(hex(&bytes), version("proj1", "v1", "1", "release", 1))].into(),
        projects: vec![project("proj1", "one", "One of Modrinth", &[])],
        ..Known::default()
    };
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/one.jar", &bytes);
    fs::create_dir_all(world.record().parent().unwrap()).unwrap();
    fs::write(world.record(), b"{ not a record").unwrap();

    assert_eq!(world.list(Kind::Plugin).await[0].name, "One");
    world.contents.recognise(ID).await.unwrap();
    let record: Value = serde_json::from_slice(&fs::read(world.record()).unwrap()).unwrap();
    assert_eq!(
        record["files"]["plugins/one.jar"]["title"],
        "One of Modrinth"
    );

    // Where no record can be written, the list still tells what was found.
    let folder = world.record().parent().unwrap().to_path_buf();
    fs::remove_dir_all(&folder).unwrap();
    fs::write(&folder, b"in the way").unwrap();
    let again = world.again(&address);
    again.recognise(ID).await.unwrap();
    let items = again.list(ID, Kind::Plugin).await.unwrap();
    assert_eq!(items[0].name, "One of Modrinth");
}

#[tokio::test]
async fn a_record_keeps_what_a_later_version_wrote() {
    let bytes = plugin("One", "1");
    let known = Known {
        files: [(hex(&bytes), version("proj1", "v1", "1", "release", 1))].into(),
        projects: vec![project("proj1", "one", "One of Modrinth", &[])],
        ..Known::default()
    };
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/one.jar", &bytes);
    world.contents.recognise(ID).await.unwrap();

    let mut record: Value = serde_json::from_slice(&fs::read(world.record()).unwrap()).unwrap();
    record["schema"] = json!(2);
    record["later"] = json!({ "kept": true });
    record["last_change"] = json!({ "of": "a later version" });
    record["pack"] = json!({ "name": "a pack" });
    record["files"]["plugins/one.jar"]["later"] = json!(7);
    record["files"]["plugins/one.jar"]["channel"] = json!("nightly");
    fs::write(world.record(), record.to_string()).unwrap();

    let again = world.again(&address);
    assert_eq!(
        again.list(ID, Kind::Plugin).await.unwrap()[0].name,
        "One of Modrinth"
    );
    world.put("plugins/two.jar", &plugin("Two", "1"));
    again.recognise(ID).await.unwrap();
    let written: Value = serde_json::from_slice(&fs::read(world.record()).unwrap()).unwrap();
    for field in ["schema", "later", "last_change", "pack"] {
        assert_eq!(written[field], record[field], "{field}");
    }
    assert_eq!(written["files"]["plugins/one.jar"]["later"], 7);
    assert!(written["files"]["plugins/two.jar"].is_object());
}

/// What is hashed while the record cannot be read is not the beginning of a
/// record: written later, it would be all there is, without the modpack.
#[tokio::test]
async fn files_hashed_while_the_record_cannot_be_read_do_not_take_its_place() {
    let (_server, address) = modrinth(Known::default()).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/a.jar", &plugin("A", "1"));
    world.contents.recognise(ID).await.unwrap();
    let mut record: Value = serde_json::from_slice(&fs::read(world.record()).unwrap()).unwrap();
    record["pack"] = json!({ "name": "a pack" });
    fs::write(world.record(), record.to_string()).unwrap();

    let again = world.again(&address);
    let held = keep_unread(&world.record());
    world.put("plugins/b.jar", &plugin("B", "1"));
    again.recognise(ID).await.unwrap();
    drop(held);
    world.put("plugins/c.jar", &plugin("C", "1"));
    again.recognise(ID).await.unwrap();

    let written: Value = serde_json::from_slice(&fs::read(world.record()).unwrap()).unwrap();
    assert_eq!(written["pack"], record["pack"], "{written}");
    for file in ["a", "b", "c"] {
        let file = format!("plugins/{file}.jar");
        assert!(written["files"][&file].is_object(), "{file}: {written}");
    }
}

#[tokio::test]
async fn what_does_not_fit_the_server_says_so() {
    let (mine, theirs, older) = (
        plugin("Mine", "1"),
        plugin("Theirs", "1"),
        plugin("Older", "1"),
    );
    let mut velocity = version("proj1", "v1", "1", "release", 1);
    velocity["loaders"] = json!(["velocity"]);
    let mut old_game = version("proj2", "v2", "1", "release", 1);
    old_game["game_versions"] = json!(["1.20.1"]);
    let known = Known {
        files: [(hex(&theirs), velocity), (hex(&older), old_game)].into(),
        projects: vec![
            project("proj1", "theirs", "Theirs", &[]),
            project("proj2", "older", "Older", &[]),
        ],
        ..Known::default()
    };
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/mine.jar", &mine);
    world.put("plugins/theirs.jar", &theirs);
    world.put("plugins/older.jar", &older);
    world.put("plugins/fabric.jar", &fabric_mod("Fabric", "1"));
    world.contents.recognise(ID).await.unwrap();

    let items = world.list(Kind::Plugin).await;
    // A `plugin.yml` is what Spigot reads, and Paper reads it too.
    assert!(named(&items, "mine.jar").fits);
    assert!(!named(&items, "theirs.jar").fits);
    assert!(!named(&items, "older.jar").fits);
    assert!(!named(&items, "fabric.jar").fits);
}

#[tokio::test]
async fn a_plugin_made_for_paper_alone_does_not_fit_spigot() {
    let world = World::new(ServerKind::Spigot, NOWHERE);
    let paper = ("paper-plugin.yml", "name: New\nversion: 1\n");
    let spigot = ("plugin.yml", "name: Both\nversion: 1\n");
    world.put("plugins/paper.jar", &zipped(&[paper]));
    world.put("plugins/both.jar", &zipped(&[paper, spigot]));
    world.put("plugins/silent.jar", b"tells nothing");

    let items = world.list(Kind::Plugin).await;
    assert!(!named(&items, "paper.jar").fits);
    assert!(named(&items, "both.jar").fits);
    assert!(named(&items, "silent.jar").fits);
}

#[tokio::test]
async fn an_answer_that_cannot_be_used_does_not_keep_the_others_from_being_asked_about() {
    let (good, odd) = (plugin("Good", "1"), plugin("Odd", "1"));
    let known = Known {
        files: [
            (hex(&good), version("proj1", "v1", "1", "release", 1)),
            (hex(&odd), json!({ "nothing": "a version has" })),
        ]
        .into(),
        projects: vec![project("proj1", "good", "Good of Modrinth", &[])],
        releases: [(hex(&good), version("proj1", "v2", "2", "release", 5))].into(),
        ..Known::default()
    };
    let (server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/good.jar", &good);
    world.contents.recognise(ID).await.unwrap();
    world.put("plugins/odd.jar", &odd);

    let told = world.contents.look_for_updates(ID).await;
    assert!(matches!(told, Err(Error::BadAnswer { .. })), "{told:?}");
    let items = world.list(Kind::Plugin).await;
    assert_eq!(
        named(&items, "good.jar").newer.as_ref().unwrap().number,
        "2"
    );
    assert_eq!(world.contents.updates(ID), 1);
    let odd = named(&items, "odd.jar");
    assert_eq!((odd.name.as_str(), &odd.from), ("Odd", &From::Own));
    // It is not noted as unknown: after a new start it is asked about again.
    let before = asked(&server, "/v2/version_files").await.len();
    let again = world.again(&address).recognise(ID).await;
    assert!(matches!(again, Err(Error::BadAnswer { .. })), "{again:?}");
    let after = asked(&server, "/v2/version_files").await.len();
    assert_eq!(after, before + 1);
}

#[tokio::test]
async fn betas_that_cannot_be_read_do_not_lose_the_newer_releases() {
    let (stable, early) = (plugin("Stable", "1"), plugin("Early", "1"));
    let known = Known {
        files: [
            (hex(&stable), version("proj1", "s1", "1", "release", 1)),
            (hex(&early), version("proj2", "e1", "1", "beta", 1)),
        ]
        .into(),
        projects: vec![
            project("proj1", "stable", "Stable", &[]),
            project("proj2", "early", "Early", &[]),
        ],
        releases: [(hex(&stable), version("proj1", "s2", "2", "release", 5))].into(),
        betas: [(hex(&early), json!({ "nothing": "a version has" }))].into(),
    };
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/stable.jar", &stable);
    world.put("plugins/early.jar", &early);

    let told = world.contents.look_for_updates(ID).await;
    assert!(matches!(told, Err(Error::BadAnswer { .. })), "{told:?}");
    assert_eq!(world.contents.updates(ID), 1);
    let items = world.list(Kind::Plugin).await;
    assert_eq!(
        named(&items, "stable.jar").newer.as_ref().unwrap().number,
        "2"
    );
    assert_eq!(named(&items, "early.jar").newer, None);
}

#[tokio::test]
async fn what_needs_another_is_named_on_it_and_terrain_is_told_of() {
    let (needs, needed) = (fabric_mod("Needs", "1"), fabric_mod("Needed", "1"));
    let mut of_needs = version("proj1", "v1", "1", "release", 1);
    of_needs["loaders"] = json!(["fabric"]);
    of_needs["dependencies"] = json!([
        { "project_id": "proj2", "version_id": null, "dependency_type": "required" },
        { "project_id": "proj1", "version_id": null, "dependency_type": "required" }
    ]);
    let mut of_needed = version("proj2", "v2", "1", "release", 1);
    of_needed["loaders"] = json!(["fabric"]);
    let known = Known {
        files: [(hex(&needs), of_needs), (hex(&needed), of_needed)].into(),
        projects: vec![
            project("proj1", "needs", "Needs", &[]),
            project("proj2", "needed", "Needed", &["worldgen"]),
        ],
        ..Known::default()
    };
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Fabric, &address);
    let needing = world.put("mods/needs.jar", &needs);
    world.put("mods/needed.jar", &needed);
    world.contents.recognise(ID).await.unwrap();

    let items = world.list(Kind::Mod).await;
    assert_eq!(named(&items, "needed.jar").needed_by, ["Needs"]);
    assert!(named(&items, "needs.jar").needed_by.is_empty());
    assert!(named(&items, "needed.jar").makes_terrain);
    assert!(!named(&items, "needs.jar").makes_terrain);

    // One that is off needs nothing.
    fs::rename(&needing, world.server.join("mods/needs.jar.disabled")).unwrap();
    let items = world.list(Kind::Mod).await;
    assert!(named(&items, "needed.jar").needed_by.is_empty());
    // Turned off by its name alone, it is still known without asking.
    assert_eq!(named(&items, "needs.jar.disabled").name, "Needs");
}

#[tokio::test]
async fn a_hash_modrinth_does_not_know_is_not_asked_about_again_the_same_day() {
    let (server, address) = modrinth(Known::default()).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/own.jar", &plugin("Own", "1"));
    world.contents.recognise(ID).await.unwrap();
    world.again(&address).recognise(ID).await.unwrap();
    assert_eq!(asked(&server, "/v2/version_files").await.len(), 1);

    let mut record: Value = serde_json::from_slice(&fs::read(world.record()).unwrap()).unwrap();
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let yesterday = now.unwrap().as_secs() - 25 * 3600;
    record["files"]["plugins/own.jar"]["asked"] = json!(yesterday);
    fs::write(world.record(), record.to_string()).unwrap();
    world.again(&address).recognise(ID).await.unwrap();
    assert_eq!(asked(&server, "/v2/version_files").await.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_list_does_not_wait_for_a_slow_modrinth() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({}))
                .set_delay(Duration::from_secs(5)),
        )
        .mount(&server)
        .await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    world.put("plugins/a.jar", &plugin("A", "1"));
    let contents = world.contents.clone();
    let recognising = tokio::spawn(async move { contents.recognise(ID).await });
    while server.received_requests().await.unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let started = Instant::now();
    assert_eq!(world.list(Kind::Plugin).await.len(), 1);
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(!recognising.is_finished());
    recognising.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_question_to_modrinth_is_given_up_after_fifteen_seconds() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(120)))
        .mount(&server)
        .await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    world.put("plugins/a.jar", &plugin("A", "1"));

    // The clock of the test goes on by itself while there is nothing to do.
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let given_up = world.contents.recognise(ID).await;
    assert!(matches!(given_up, Err(Error::Offline)), "{given_up:?}");
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(15), "{waited:?}");
    assert!(waited < Duration::from_secs(20), "{waited:?}");
}

#[tokio::test]
async fn a_folder_that_is_a_link_is_not_looked_into() {
    let world = World::new(ServerKind::Fabric, NOWHERE);
    let elsewhere = world.server.parent().unwrap().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("a.jar"), fabric_mod("A", "1")).unwrap();
    junction(&world.server.join("mods"), &elsewhere);

    let refused = world.contents.list(ID, Kind::Mod).await;
    assert!(matches!(refused, Err(Error::Link { .. })), "{refused:?}");
    // Nothing is asked about what is not looked at, and nothing fails for it.
    world.contents.recognise(ID).await.unwrap();
}

#[tokio::test]
async fn what_is_noted_stays_while_a_restore_is_unfinished() {
    let (_server, address) = modrinth(Known::default()).await;
    let world = World::new(ServerKind::Paper, &address);
    let file = world.put("plugins/a.jar", &plugin("A", "1"));
    world.contents.recognise(ID).await.unwrap();
    // What a restore notes while it is at it. One that cannot be read may be one.
    let restoring = world.paths.state.join("restoring");
    fs::create_dir_all(&restoring).unwrap();
    fs::write(restoring.join(format!("{ID}.json")), b"at it").unwrap();

    let aside = world.server.join("a.aside");
    fs::rename(&file, &aside).unwrap();
    world.contents.recognise(ID).await.unwrap();
    let record: Value = serde_json::from_slice(&fs::read(world.record()).unwrap()).unwrap();
    assert!(record["files"]["plugins/a.jar"].is_object(), "{record}");

    fs::remove_file(restoring.join(format!("{ID}.json"))).unwrap();
    world.contents.recognise(ID).await.unwrap();
    let record: Value = serde_json::from_slice(&fs::read(world.record()).unwrap()).unwrap();
    assert_eq!(record["files"], json!({}));
}

#[tokio::test]
async fn a_server_that_is_forgotten_leaves_no_record() {
    let (_server, address) = modrinth(Known::default()).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/a.jar", &plugin("A", "1"));
    world.contents.recognise(ID).await.unwrap();
    assert!(world.record().is_file());

    world.store.forget(ID).unwrap();
    world.contents.forget(ID);
    assert!(!world.record().exists());
    assert_eq!(world.contents.updates(ID), 0);
    let gone = world.contents.list(ID, Kind::Plugin).await;
    assert!(matches!(gone, Err(Error::UnknownServer(_))), "{gone:?}");
    // The file that was in its folder is the user's, and stays.
    assert!(world.server.join("plugins/a.jar").is_file());
}

#[tokio::test]
async fn an_id_is_the_place_of_the_file_while_it_is_on() {
    let world = World::new(ServerKind::Arclight, NOWHERE);
    world.put("mods/a.jar.disabled", b"x");
    world.put("plugins/b.jar", b"x");
    let mods = world.list(Kind::Mod).await;
    assert_eq!(mods[0].at, world.list(Kind::Mod).await[0].at);
    let at: &ItemId = &mods[0].at;
    assert_eq!(at.as_str(), "mods/a.jar");
    assert_eq!(mods[0].name, "a.jar");
    assert_eq!(
        world.list(Kind::Plugin).await[0].at.as_str(),
        "plugins/b.jar"
    );
}

#[tokio::test]
async fn only_a_version_that_fits_by_the_rules_is_offered() {
    let release = |project: &str| version(project, &format!("{project}new"), "2", "release", 5);
    let changed = |project: &str, field: &str, value: Value| {
        let mut newer = release(project);
        newer[field] = value;
        newer
    };
    // The channel of the file that is there, and what is answered as its newest.
    let cases = [
        ("good", "release", release("good")),
        ("other", "release", release("another")),
        (
            "game",
            "release",
            changed("game", "game_versions", json!(["1.20.1"])),
        ),
        (
            "loader",
            "release",
            changed("loader", "loaders", json!(["velocity"])),
        ),
        (
            "client",
            "release",
            changed("client", "environment", json!("client_only")),
        ),
        ("empty", "release", changed("empty", "files", json!([]))),
        (
            "alpha",
            "release",
            changed("alpha", "version_type", json!("alpha")),
        ),
        (
            "beta",
            "release",
            changed("beta", "version_type", json!("beta")),
        ),
        (
            "tester",
            "beta",
            changed("tester", "version_type", json!("alpha")),
        ),
    ];
    let mut known = Known::default();
    for (name, channel, newer) in &cases {
        let bytes = plugin(name, "1");
        let there = version(name, &format!("{name}old"), "1", channel, 1);
        known.files.insert(hex(&bytes), there);
        known.releases.insert(hex(&bytes), newer.clone());
        known.projects.push(project(name, name, name, &[]));
    }
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    for (name, ..) in &cases {
        world.put(&format!("plugins/{name}.jar"), &plugin(name, "1"));
    }
    world.contents.look_for_updates(ID).await.unwrap();

    let items = world.list(Kind::Plugin).await;
    let offered: Vec<&str> = items
        .iter()
        .filter(|item| item.newer.is_some())
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(offered, ["good"]);
    assert_eq!(world.contents.updates(ID), 1);
}

#[tokio::test]
async fn with_no_date_of_the_file_only_one_that_does_not_fit_gets_another() {
    let (fits, unfit) = (plugin("Fits", "1"), plugin("Unfit", "1"));
    let mut old_game = version("proj2", "u1", "1", "release", 1);
    old_game["game_versions"] = json!(["1.20.1"]);
    let known = Known {
        files: [
            (hex(&fits), version("proj1", "f1", "1", "release", 1)),
            (hex(&unfit), old_game),
        ]
        .into(),
        projects: vec![
            project("proj1", "fits", "Fits", &[]),
            project("proj2", "unfit", "Unfit", &[]),
        ],
        releases: [
            (hex(&fits), version("proj1", "f2", "2", "release", 5)),
            (hex(&unfit), version("proj2", "u2", "2", "release", 5)),
        ]
        .into(),
        ..Known::default()
    };
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/fits.jar", &fits);
    world.put("plugins/unfit.jar", &unfit);
    world.contents.recognise(ID).await.unwrap();
    let mut record: Value = serde_json::from_slice(&fs::read(world.record()).unwrap()).unwrap();
    for file in ["plugins/fits.jar", "plugins/unfit.jar"] {
        record["files"][file]["published"] = Value::Null;
    }
    fs::write(world.record(), record.to_string()).unwrap();

    let again = world.again(&address);
    again.look_for_updates(ID).await.unwrap();
    let items = again.list(ID, Kind::Plugin).await.unwrap();
    assert_eq!(named(&items, "fits.jar").newer, None);
    assert_eq!(
        named(&items, "unfit.jar").newer.as_ref().unwrap().number,
        "2"
    );
}

/// Lets so much time pass for the contents, without waiting for it.
async fn later(by: Duration) {
    tokio::time::pause();
    tokio::time::advance(by).await;
    tokio::time::resume();
}

const FIVE_MINUTES: Duration = Duration::from_secs(5 * 60 + 1);

#[tokio::test]
async fn a_project_modrinth_does_not_name_is_asked_about_once_a_day() {
    let bytes = plugin("Gone", "1");
    let known = Known {
        files: [(hex(&bytes), version("proj1", "v1", "1", "release", 1))].into(),
        ..Known::default()
    };
    let (server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/gone.jar", &bytes);
    world.contents.recognise(ID).await.unwrap();
    world.contents.look_for_updates(ID).await.unwrap();
    later(FIVE_MINUTES).await;
    world.contents.recognise(ID).await.unwrap();
    assert_eq!(asked(&server, "/v2/projects").await.len(), 1);

    later(Duration::from_secs(24 * 3600)).await;
    world.contents.recognise(ID).await.unwrap();
    assert_eq!(asked(&server, "/v2/projects").await.len(), 2);
}

/// Asks with `ask` three times: at once again, and after five minutes. What gave
/// an unusable answer is asked about the first and the last time only.
async fn waits_five_minutes(known: Known, bytes: &[u8], at: &str) {
    let (server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/odd.jar", bytes);

    let first = world.contents.look_for_updates(ID).await;
    assert!(matches!(first, Err(Error::BadAnswer { .. })), "{first:?}");
    world.contents.look_for_updates(ID).await.unwrap();
    assert_eq!(asked(&server, at).await.len(), 1);

    later(FIVE_MINUTES).await;
    let after = world.contents.look_for_updates(ID).await;
    assert!(matches!(after, Err(Error::BadAnswer { .. })), "{after:?}");
    assert_eq!(asked(&server, at).await.len(), 2);
}

#[tokio::test]
async fn hashes_that_got_an_unusable_answer_wait_five_minutes() {
    let bytes = plugin("Odd", "1");
    let known = Known {
        files: [(hex(&bytes), json!({ "nothing": "a version has" }))].into(),
        ..Known::default()
    };
    waits_five_minutes(known, &bytes, "/v2/version_files").await;
}

#[tokio::test]
async fn projects_that_got_an_unusable_answer_wait_five_minutes() {
    let bytes = plugin("Odd", "1");
    let known = Known {
        files: [(hex(&bytes), version("proj1", "v1", "1", "release", 1))].into(),
        projects: vec![json!({ "nothing": "a project has" })],
        ..Known::default()
    };
    waits_five_minutes(known, &bytes, "/v2/projects").await;
}

#[tokio::test]
async fn newest_versions_that_got_an_unusable_answer_wait_five_minutes() {
    let bytes = plugin("Odd", "1");
    let known = Known {
        files: [(hex(&bytes), version("proj1", "v1", "1", "release", 1))].into(),
        projects: vec![project("proj1", "odd", "Odd", &[])],
        releases: [(hex(&bytes), json!({ "nothing": "a version has" }))].into(),
        ..Known::default()
    };
    waits_five_minutes(known, &bytes, "/v2/version_files/update").await;
}

/// So many plugins of their own, and what Modrinth knows each as.
fn many(count: usize, project_of: impl Fn(usize) -> String) -> (Vec<Vec<u8>>, Known) {
    let files: Vec<Vec<u8>> = (0..count)
        .map(|at| plugin(&format!("P{at}"), "1"))
        .collect();
    let mut known = Known::default();
    for (at, bytes) in files.iter().enumerate() {
        let project = project_of(at);
        let there = version(&project, &format!("v{at}"), "1", "release", 1);
        let newer = version(&project, &format!("n{at}"), "2", "release", 5);
        known.files.insert(hex(bytes), there);
        known.releases.insert(hex(bytes), newer);
    }
    (files, known)
}

/// The projects that were asked for.
fn ids(request: &Request) -> Vec<String> {
    let ids = request.url.query_pairs().find(|(key, _)| key == "ids");
    serde_json::from_str(&ids.unwrap().1).unwrap()
}

fn projects_of(request: &Request) -> ResponseTemplate {
    let projects: Vec<Value> = ids(request)
        .iter()
        .map(|id| project(id, id, &format!("Title of {id}"), &[]))
        .collect();
    ResponseTemplate::new(200).set_body_json(projects)
}

/// How many files of the record have this field.
fn noted(record: &Path, field: &str) -> usize {
    let record: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
    let files = record["files"].as_object().unwrap();
    files.values().filter(|file| !file[field].is_null()).count()
}

/// Answers at `at` with `answer`, but the second time with an error.
async fn failing_the_second_time(
    server: &MockServer,
    at: &str,
    answer: impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static,
) {
    let calls = AtomicUsize::new(0);
    Mock::given(path(at))
        .respond_with(
            move |request: &Request| match calls.fetch_add(1, Ordering::SeqCst) {
                1 => ResponseTemplate::new(500),
                _ => answer(request),
            },
        )
        .mount(server)
        .await;
}

#[tokio::test]
async fn projects_are_asked_in_parts_and_each_is_noted_before_the_next() {
    let (files, known) = many(101, |at| format!("proj{at}"));
    let server = MockServer::start().await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    for (at, bytes) in files.iter().enumerate() {
        world.put(&format!("plugins/{at}.jar"), bytes);
    }
    let versions = known.files;
    Mock::given(path("/v2/version_files"))
        .respond_with(move |request: &Request| {
            ResponseTemplate::new(200).set_body_json(of(&versions, &hashes(request)))
        })
        .mount(&server)
        .await;
    // How many titles the record had as each question came.
    let had = Arc::new(Mutex::new(Vec::new()));
    let (seen, record) = (had.clone(), world.record());
    failing_the_second_time(&server, "/v2/projects", move |request| {
        seen.lock()
            .unwrap()
            .push((ids(request).len(), noted(&record, "title")));
        projects_of(request)
    })
    .await;

    let refused = world.contents.recognise(ID).await;
    assert!(
        matches!(refused, Err(Error::HttpStatus(500))),
        "{refused:?}"
    );
    assert_eq!(noted(&world.record(), "title"), 100);
    world.contents.recognise(ID).await.unwrap();
    assert_eq!(noted(&world.record(), "title"), 101);
    assert_eq!(*had.lock().unwrap(), [(100, 0), (1, 100)]);
}

#[tokio::test]
async fn each_part_of_a_long_question_has_its_own_time() {
    let (files, known) = many(101, |at| format!("proj{at}"));
    let server = MockServer::start().await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    for (at, bytes) in files.iter().enumerate() {
        world.put(&format!("plugins/{at}.jar"), bytes);
    }
    let versions = known.files;
    Mock::given(path("/v2/version_files"))
        .respond_with(move |request: &Request| {
            ResponseTemplate::new(200).set_body_json(of(&versions, &hashes(request)))
        })
        .mount(&server)
        .await;
    // Together they take longer than one question may.
    Mock::given(path("/v2/projects"))
        .respond_with(|request: &Request| projects_of(request).set_delay(Duration::from_secs(8)))
        .mount(&server)
        .await;

    world.contents.recognise(ID).await.unwrap();
    assert_eq!(noted(&world.record(), "title"), 101);
}

#[tokio::test]
async fn hashes_are_asked_in_parts_and_what_a_part_gave_is_kept() {
    let (files, known) = many(501, |_| "proj".to_string());
    let server = MockServer::start().await;
    let world = World::new(ServerKind::Paper, &format!("{}/v2", server.uri()));
    for (at, bytes) in files.iter().enumerate() {
        world.put(&format!("plugins/{at}.jar"), bytes);
    }
    let (versions, releases) = (known.files, known.releases);
    failing_the_second_time(&server, "/v2/version_files", move |request| {
        ResponseTemplate::new(200).set_body_json(of(&versions, &hashes(request)))
    })
    .await;
    failing_the_second_time(&server, "/v2/version_files/update", move |request| {
        ResponseTemplate::new(200).set_body_json(of(&releases, &hashes(request)))
    })
    .await;
    Mock::given(path("/v2/projects"))
        .respond_with(projects_of)
        .mount(&server)
        .await;

    let refused = world.contents.recognise(ID).await;
    assert!(
        matches!(refused, Err(Error::HttpStatus(500))),
        "{refused:?}"
    );
    assert_eq!(noted(&world.record(), "version"), 500);

    // The one that was left is asked about, and the newest of 500 are kept.
    let refused = world.contents.look_for_updates(ID).await;
    assert!(
        matches!(refused, Err(Error::HttpStatus(500))),
        "{refused:?}"
    );
    assert_eq!(noted(&world.record(), "version"), 501);
    assert_eq!(world.contents.updates(ID), 500);
}

#[tokio::test]
async fn no_two_have_the_same_id() {
    let world = World::new(ServerKind::Vanilla, NOWHERE);
    let pack = data_pack("data/a/b.json");
    world.put("world/datapacks/foo.zip", &pack);
    world.put("world/datapacks/foo.zip.disabled", &pack);
    world.put(
        "world/datapacks-disabled/foo.zip.disabled/pack.mcmeta",
        PACK.as_bytes(),
    );

    let items = world.list(Kind::DataPack).await;
    let ids: HashSet<String> = items
        .iter()
        .map(|item| item.at.as_str().to_lowercase())
        .collect();
    assert_eq!((items.len(), ids.len()), (3, 3), "{items:?}");
}

#[tokio::test]
async fn one_file_in_two_folders_keeps_what_is_newer_for_each() {
    let bytes = plugin("Both", "1");
    let both = |id: &str, number: &str, day: u8| {
        let mut both = version("proj1", id, number, "release", day);
        both["loaders"] = json!(["forge", "spigot"]);
        both
    };
    let known = Known {
        files: [(hex(&bytes), both("v1", "1", 1))].into(),
        projects: vec![project("proj1", "both", "Both", &[])],
        releases: [(hex(&bytes), both("v2", "2", 5))].into(),
        ..Known::default()
    };
    let (server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Arclight, &address);
    world.put("mods/both.jar", &bytes);
    world.put("plugins/both.jar", &bytes);
    world.contents.look_for_updates(ID).await.unwrap();
    world.contents.look_for_updates(ID).await.unwrap();

    for kind in [Kind::Mod, Kind::Plugin] {
        assert!(world.list(kind).await[0].newer.is_some(), "{kind:?}");
    }
    assert_eq!(world.contents.updates(ID), 2);
    assert_eq!(asked(&server, "/v2/version_files/update").await.len(), 2);
}

#[tokio::test]
async fn the_updates_of_a_kind_the_server_has_no_more_are_gone() {
    let bytes = plugin("One", "1");
    let known = Known {
        files: [(hex(&bytes), version("proj1", "v1", "1", "release", 1))].into(),
        projects: vec![project("proj1", "one", "One", &[])],
        releases: [(hex(&bytes), version("proj1", "v2", "2", "release", 5))].into(),
        ..Known::default()
    };
    let (_server, address) = modrinth(known).await;
    let world = World::new(ServerKind::Paper, &address);
    world.put("plugins/one.jar", &bytes);
    for look in ["list", "recognise"] {
        world
            .store
            .change(ID, |config| config.kind = ServerKind::Paper)
            .unwrap();
        world.contents.look_for_updates(ID).await.unwrap();
        world.list(Kind::Plugin).await;
        assert_eq!(world.contents.updates(ID), 1);

        world
            .store
            .change(ID, |config| config.kind = ServerKind::Fabric)
            .unwrap();
        match look {
            "list" => drop(world.list(Kind::Mod).await),
            _ => world.contents.recognise(ID).await.unwrap(),
        }
        assert_eq!(world.contents.updates(ID), 0, "after {look}");
    }
}

#[tokio::test]
async fn the_settings_of_a_plugin_and_of_a_mod_are_found() {
    let world = World::new(ServerKind::Arclight, NOWHERE);
    world.put("plugins/essentials-2.jar", &plugin("Essentials", "2.21.0"));
    world.put("plugins/Essentials/config.yml", b"a: 1");
    world.put("plugins/vault.jar", &plugin("Vault", "1.7"));
    world.put("plugins/sly.jar", &plugin("..", "1"));
    world.put("mods/lithium.jar", &fabric_mod("Lithium", "1"));
    world.put("config/lithium.properties", b"a=1");
    world.put("mods/create.jar", &fabric_mod("Create", "1"));
    world.put("config/create-client.toml", b"a=1");
    world.put("config/create/common.toml", b"a=1");
    world.put("mods/iris.jar", &fabric_mod("Iris", "1"));
    world.put("config/iris-excluded.json", b"{}");
    world.put("mods/bare.jar", &fabric_mod("Bare", "1"));
    world.put("config/barely.toml", b"a=1");
    world.put("world/datapacks/a.zip", &data_pack("x"));

    let mut found = HashMap::new();
    for kind in [Kind::Plugin, Kind::Mod, Kind::DataPack] {
        for item in world.list(kind).await {
            let settings = world.contents.settings_of(ID, &item.at).await.unwrap();
            let shown = settings.map(|(dir, name)| (dir.as_str().to_string(), name));
            found.insert(item.file, shown);
        }
    }
    let at = |dir: &str, name: Option<&str>| Some((dir.to_string(), name.map(str::to_string)));
    assert_eq!(found["essentials-2.jar"], at("plugins/Essentials", None));
    assert_eq!(found["vault.jar"], None);
    // A name a file gives itself leads nowhere else.
    assert_eq!(found["sly.jar"], None);
    assert_eq!(
        found["lithium.jar"],
        at("config", Some("lithium.properties"))
    );
    // The folder of its name before a file that only begins with it.
    assert_eq!(found["create.jar"], at("config/create", None));
    assert_eq!(found["iris.jar"], at("config", Some("iris-excluded.json")));
    assert_eq!(found["bare.jar"], None);
    assert_eq!(found["a.zip"], None);
}

/// Writes down what waits for the next start, as the app does.
fn waits(world: &World, steps: Value) {
    let next = json!({ "schema": 1, "change": "c", "steps": steps });
    let file = world.record().with_file_name(format!("{ID}.next.json"));
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, next.to_string()).unwrap();
}

#[tokio::test]
async fn who_needs_another_is_told_as_it_will_be_once_all_that_waits_is_done() {
    let (needs, needed) = (fabric_mod("Needs", "1"), fabric_mod("Needed", "1"));
    let mut of_needs = version("proj1", "v1", "1", "release", 1);
    of_needs["loaders"] = json!(["fabric"]);
    of_needs["dependencies"] =
        json!([{ "project_id": "proj2", "version_id": null, "dependency_type": "required" }]);
    let mut of_needed = version("proj2", "v2", "1", "release", 1);
    of_needed["loaders"] = json!(["fabric"]);
    let known = Known {
        files: [(hex(&needs), of_needs), (hex(&needed), of_needed)].into(),
        projects: vec![
            project("proj1", "needs", "Needs", &[]),
            project("proj2", "needed", "Needed", &[]),
        ],
        ..Known::default()
    };
    let (_server, address) = modrinth(known).await;

    // One that waits to be turned off needs it no more.
    let world = World::new(ServerKind::Fabric, &address);
    world.put("mods/needs.jar", &needs);
    world.put("mods/needed.jar", &needed);
    world.contents.recognise(ID).await.unwrap();
    let was = json!({ "path": "mods/needs.jar", "sha512": hex(&needs) });
    let off = json!({ "path": "mods/needs.jar.disabled", "sha512": hex(&needs) });
    waits(
        &world,
        json!([{ "kind": "mod", "title": "Needs", "was": was, "then": off }]),
    );
    let items = world.list(Kind::Mod).await;
    assert!(named(&items, "needed.jar").needed_by.is_empty());

    // One that waits to be put in does.
    let world = World::new(ServerKind::Fabric, &address);
    world.put("mods/needed.jar", &needed);
    world.contents.recognise(ID).await.unwrap();
    let mut new = json!({ "path": "mods/needs.jar", "sha512": hex(&needs) });
    new["known"] = json!({
        "size": 0, "modified": 0, "sha512": hex(&needs), "project": "proj1",
        "needs": [{ "project": "proj2", "version": null, "how": "required" }],
    });
    waits(
        &world,
        json!([{ "kind": "mod", "title": "Needs", "was": null, "then": new }]),
    );
    let items = world.list(Kind::Mod).await;
    assert_eq!(named(&items, "needed.jar").needed_by, ["Needs"]);
}

/// Sets when every file below `folder` was written back by so many days.
fn age_all(folder: &Path, days: u64) {
    let then = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_type().unwrap().is_dir() {
            age_all(&entry.path(), days);
        } else {
            let file = fs::OpenOptions::new().write(true).open(entry.path());
            file.unwrap().set_modified(then).unwrap();
        }
    }
}

#[tokio::test]
async fn what_is_noted_of_a_server_off_the_list_stays_for_thirty_days() {
    let (_server, address) = modrinth(Known::default()).await;
    let world = World::new(ServerKind::Paper, &address);
    let bytes = plugin("A", "1");
    world.put("plugins/a.jar", &bytes);
    world.contents.recognise(ID).await.unwrap();
    let config = config(ServerKind::Paper);
    // What waits, and the file of the cache that it is to take.
    let fetched = world.paths.cache.join("content").join(hex(b"new"));
    fs::create_dir_all(fetched.parent().unwrap()).unwrap();
    fs::write(&fetched, b"new").unwrap();
    let then = json!({ "path": "plugins/b.jar", "sha512": hex(b"new") });
    waits(
        &world,
        json!([{ "kind": "plugin", "title": "B", "was": null, "then": then }]),
    );
    let next = world.record().with_file_name(format!("{ID}.next.json"));
    let kept = world.record().with_file_name(ID).join("old");
    fs::create_dir_all(&kept).unwrap();
    fs::write(kept.join(hex(b"old")), b"old").unwrap();

    let take_off = || {
        world.store.forget(ID).unwrap();
        world.contents.unlist(ID);
    };
    take_off();
    age_all(&world.paths.cache, 31);
    world.contents.expire();
    assert!(world.record().is_file() && next.is_file() && fetched.is_file());
    assert!(kept.join(hex(b"old")).is_file());

    // Added again, it has what it had, whatever time has passed since. The
    // app lists the folder by the file that is in it; `add` writes that file.
    fs::remove_file(world.server.join("server.json")).unwrap();
    world.store.add(&world.server, &config).unwrap();
    assert_eq!(world.contents.waiting(ID), 1);
    age_all(world.record().parent().unwrap(), 31);
    world.contents.expire();
    assert!(world.record().is_file() && next.is_file());

    // Taken off once more, the days count from that time, also where the app
    // did not look in between.
    take_off();
    age_all(world.record().parent().unwrap(), 31);
    fs::remove_file(world.server.join("server.json")).unwrap();
    world.store.add(&world.server, &config).unwrap();
    take_off();
    world.contents.expire();
    assert!(world.record().is_file() && next.is_file());

    age_all(world.record().parent().unwrap(), 31);
    world.contents.expire();
    assert!(!world.record().exists() && !next.exists() && !kept.exists());
    let left = fs::read_dir(world.record().parent().unwrap()).unwrap();
    assert_eq!(left.count(), 0);
}
