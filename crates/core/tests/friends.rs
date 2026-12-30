//! What a friend needs of a server, and what the host adds for friends only.
//! Modrinth is a service that runs on this computer, and in place of Java runs
//! `examples/fake_server.rs`: no real server is ever started.

// Not all of it is for these tests.
#[allow(dead_code)]
mod fake;

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use mcsm_core::content::modrinth::{Channel, Modrinth, Version, VersionFile};
use mcsm_core::content::{Contents, Edit, Fetching, Kind, Sha512 as Hash, Told};
use mcsm_core::friends::{
    Defaults, Friends, InTheWay, LoaderFor, NotSent, OfWhat, Own, Unsent, in_the_way,
    options_not_sent, recommended_memory,
};
use mcsm_core::http::Http;
use mcsm_core::model::{ArclightLoader, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::store::Store;
use mcsm_core::{CoreCtx, Error};
use mcsm_link::{Loader, LoaderKind, Pack, Place, Source};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// The one server of most tests.
const ID: &str = "a";
const PATIENCE: Duration = Duration::from_secs(30);

struct World {
    paths: Paths,
    store: Arc<Store>,
    http: Arc<Http>,
    server: PathBuf,
    contents: Arc<Contents>,
    friends: Friends,
    /// The Modrinth of this computer, which knows what it was told of.
    modrinth: MockServer,
    dir: TempDir,
}

impl World {
    /// A listed server of this kind with an empty folder, and a Modrinth that
    /// knows no file.
    async fn new(kind: ServerKind) -> World {
        World::knowing(kind, &[]).await
    }

    /// The same, with a Modrinth that knows these.
    async fn knowing(kind: ServerKind, known: &[Listed<'_>]) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let store = Arc::new(Store::open(&paths).unwrap());
        let server = dir.path().join("server");
        store.add(&server, &config(kind)).unwrap();
        let http = Http::new(&paths)
            .unwrap()
            .with_retry_delays([Duration::ZERO; 3]);
        let http = Arc::new(http);
        let modrinth = modrinth(known).await;
        let contents = contents(&paths, &store, &http, &modrinth);
        let friends = Friends::open(&paths);
        World {
            paths,
            store,
            http,
            server,
            contents,
            friends,
            modrinth,
            dir,
        }
    }

    /// The same as the app finds it when it is started again.
    fn again(&self) -> Arc<Contents> {
        contents(&self.paths, &self.store, &self.http, &self.modrinth)
    }

    fn put(&self, at: &str, bytes: &[u8]) -> PathBuf {
        let file = self.server.join(at);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        file
    }

    /// A file of the host's own, outside the server's folder.
    fn chosen(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let file = self.dir.path().join("chosen").join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        file
    }

    fn add(&self, place: Place, name: &str, bytes: &[u8]) {
        let own = Own::File(self.chosen(name, bytes));
        self.friends.put(ID, place, own).unwrap();
    }

    /// The list, which the other side has to take as it is.
    async fn pack(&self) -> Pack {
        pack_of(&self.contents).await
    }

    fn bytes(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        sent(&self.contents, bytes)
    }
}

async fn pack_of(contents: &Arc<Contents>) -> Pack {
    let (pack, _) = contents.for_a_friend(ID).await.unwrap();
    let frame = pack.frame().unwrap();
    let read = Pack::read(&frame[4..]).unwrap();
    // Nothing the other side does not take, and what was left out here is told.
    assert_eq!(read, pack);
    pack
}

/// What is sent for the file with these bytes.
fn sent(contents: &Contents, bytes: &[u8]) -> Option<Vec<u8>> {
    let (mut file, _) = contents.friends_bytes(sha512(bytes))?;
    let mut read = Vec::new();
    file.read_to_end(&mut read).unwrap();
    Some(read)
}

fn contents(
    paths: &Paths,
    store: &Arc<Store>,
    http: &Arc<Http>,
    modrinth: &MockServer,
) -> Arc<Contents> {
    let modrinth = Modrinth::at(http.clone(), format!("{}/v2", modrinth.uri()));
    Contents::new(paths, store.clone(), http.clone(), modrinth)
}

fn config(kind: ServerKind) -> ServerConfig {
    ServerConfig {
        kind,
        loader: (kind == ServerKind::Arclight).then_some(ArclightLoader::Forge),
        ..fake::config(ID, "")
    }
}

/// A file Modrinth has: these bytes, of the project of this id, with what it
/// says of where the mod has to be.
struct Listed<'a> {
    bytes: &'a [u8],
    project: &'a str,
    environment: &'a str,
}

fn of<'a>(bytes: &'a [u8], project: &'a str, environment: &'a str) -> Listed<'a> {
    Listed {
        bytes,
        project,
        environment,
    }
}

/// Where Modrinth has the file of a project.
fn address(project: &str) -> String {
    format!("https://cdn.modrinth.com/data/{project}/versions/{project}v1/{project}.jar")
}

fn version_json(listed: &Listed) -> Value {
    let project = listed.project;
    json!({
        "id": format!("{project}v1"),
        "project_id": project,
        "version_number": "1.0",
        "version_type": "release",
        "date_published": "2026-12-01T12:00:00Z",
        "game_versions": ["26.4.1"],
        "loaders": ["fabric"],
        "environment": listed.environment,
        "dependencies": [],
        "files": [{
            "filename": format!("{project}.jar"),
            "url": address(project),
            "hashes": { "sha512": Hash(sha512(listed.bytes)).hex() },
            "size": listed.bytes.len(),
            "primary": true
        }]
    })
}

async fn modrinth(known: &[Listed<'_>]) -> MockServer {
    let server = MockServer::start().await;
    let versions: HashMap<String, Value> = known
        .iter()
        .map(|listed| (Hash(sha512(listed.bytes)).hex(), version_json(listed)))
        .collect();
    Mock::given(method("POST"))
        .and(path("/v2/version_files"))
        .respond_with(move |request: &Request| {
            let asked: Value = serde_json::from_slice(&request.body).unwrap();
            let asked = asked["hashes"].as_array().unwrap().clone();
            let found: HashMap<String, Value> = asked
                .iter()
                .filter_map(|hash| {
                    let hash = hash.as_str()?;
                    Some((hash.to_string(), versions.get(hash)?.clone()))
                })
                .collect();
            ResponseTemplate::new(200).set_body_json(found)
        })
        .mount(&server)
        .await;
    let projects: Vec<Value> = known
        .iter()
        .map(|listed| {
            let id = listed.project;
            json!({
                "id": id,
                "slug": id,
                "title": format!("Title of {id}"),
                "categories": [],
            })
        })
        .collect();
    Mock::given(method("GET"))
        .and(path("/v2/projects"))
        .respond_with(ResponseTemplate::new(200).set_body_json(projects))
        .mount(&server)
        .await;
    server
}

fn sha512(bytes: &[u8]) -> [u8; 64] {
    Sha512::digest(bytes).into()
}

fn zipped(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn fabric(id: &str, name: &str, environment: &str) -> Vec<u8> {
    let text = json!({
        "schemaVersion": 1,
        "id": id,
        "name": name,
        "version": "1.2",
        "environment": environment,
    });
    zipped(&[("fabric.mod.json", &text.to_string())])
}

fn jar(id: &str) -> Vec<u8> {
    fabric(id, id, "*")
}

/// What Windows notes beside a file that a browser downloaded.
fn downloaded(file: &Path, referrer: &str, host: &str) {
    let stream = format!("{}:Zone.Identifier", file.display());
    let noted =
        format!("[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl={referrer}\r\nHostUrl={host}\r\n");
    fs::write(stream, noted).unwrap();
}

fn junction(link: &Path, to: &Path) {
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([link, to])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

fn names(pack: &Pack) -> Vec<&str> {
    pack.files.iter().map(|file| file.name.as_str()).collect()
}

fn named<'a>(pack: &'a Pack, name: &str) -> &'a mcsm_link::File {
    let found = pack.files.iter().find(|file| file.name == name);
    found.unwrap_or_else(|| panic!("{name} is not in {:?}", names(pack)))
}

#[tokio::test]
async fn a_mod_of_the_server_goes_to_friends_from_this_pc() {
    let world = World::new(ServerKind::Fabric).await;
    let bytes = fabric("menu", "Mod Menu", "*");
    world.put("mods/menu.jar", &bytes);

    let pack = world.pack().await;

    assert_eq!(names(&pack), ["menu.jar"]);
    let file = &pack.files[0];
    assert_eq!(file.place, Place::Mod);
    assert_eq!(file.title, "Mod Menu");
    assert_eq!(file.number.as_deref(), Some("1.2"));
    assert_eq!(file.size, bytes.len() as u64);
    assert_eq!(file.sha512, sha512(&bytes));
    assert!(file.must);
    assert_eq!(file.from, Source::Host);
    assert_eq!(pack.list, 1);
    assert_eq!(pack.modpack, None);
}

#[tokio::test]
async fn mods_that_are_off_plugins_and_data_packs_are_not_sent() {
    let world = World::new(ServerKind::Arclight).await;
    world.put("mods/on.jar", &jar("on"));
    world.put("mods/off.jar.disabled", &jar("off"));
    world.put("mods/notes.txt", b"not a mod");
    world.put(
        "plugins/plugin.jar",
        &zipped(&[("plugin.yml", "name: p\n")]),
    );
    world.put(
        "world/datapacks/data.zip",
        &zipped(&[("pack.mcmeta", "{}")]),
    );

    assert_eq!(names(&world.pack().await), ["on.jar"]);

    // A server that loads no mods sends none, whatever is in such a folder.
    let paper = World::new(ServerKind::Paper).await;
    paper.put("mods/a.jar", &jar("a"));
    assert_eq!(names(&paper.pack().await), [""; 0]);
}

#[tokio::test]
async fn what_modrinth_has_comes_from_there_and_what_it_calls_server_only_is_left_out() {
    let environments = [
        ("server", "server_only"),
        ("dedicated", "dedicated_server_only"),
        ("optional", "server_only_client_optional"),
        ("either", "client_or_server"),
        ("better", "client_or_server_prefers_both"),
        ("both", "client_and_server"),
        ("players", "client_only"),
        ("unsure", "unknown"),
    ];
    let files: Vec<(&str, &str, Vec<u8>)> = environments
        .iter()
        .map(|&(id, environment)| (id, environment, jar(id)))
        .collect();
    let known: Vec<Listed> = files
        .iter()
        .map(|(id, environment, bytes)| of(bytes, id, environment))
        .collect();
    let world = World::knowing(ServerKind::Fabric, &known).await;
    for (id, _, bytes) in &files {
        world.put(&format!("mods/{id}.jar"), bytes);
    }

    let pack = world.pack().await;

    let must: Vec<(&str, bool)> = pack
        .files
        .iter()
        .map(|file| (file.name.as_str(), file.must))
        .collect();
    assert_eq!(
        must,
        [
            ("better.jar", false),
            ("both.jar", true),
            ("either.jar", false),
            ("optional.jar", false),
            ("players.jar", true),
            ("unsure.jar", true),
        ]
    );
    let both = named(&pack, "both.jar");
    assert_eq!(both.title, "Title of both");
    assert_eq!(both.number.as_deref(), Some("1.0"));
    assert_eq!(
        both.from,
        Source::Modrinth {
            url: address("both"),
            project: "both".to_string(),
            version: "bothv1".to_string(),
        }
    );
    // It is taken from Modrinth, and not from this PC.
    assert_eq!(world.bytes(&files[5].2), None);
}

#[tokio::test]
async fn a_record_without_the_address_of_its_file_is_asked_about_once_more() {
    let bytes = jar("old");
    let known = [of(&bytes, "old", "client_and_server")];
    let world = World::knowing(ServerKind::Fabric, &known).await;
    let file = world.put("mods/old.jar", &bytes);
    let meta = fs::metadata(&file).unwrap();
    // As a version of the app before this one noted it.
    let record = json!({
        "schema": 1,
        "files": { "mods/old.jar": {
            "size": meta.len(),
            "modified": meta.last_write_time(),
            "sha512": Hash(sha512(&bytes)).hex(),
            "project": "old",
            "slug": "old",
            "version": "oldv1",
            "number": "1.0",
            "title": "Old",
            "asked": std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs(),
        }},
    });
    let folder = world.paths.state.join("content");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("a.json"), record.to_string()).unwrap();

    let pack = world.pack().await;

    assert!(
        matches!(&pack.files[0].from, Source::Modrinth { url, .. } if *url == address("old")),
        "{:?}",
        pack.files[0].from
    );
    let asked = world.modrinth.received_requests().await.unwrap().len();
    world.pack().await;
    assert_eq!(
        world.modrinth.received_requests().await.unwrap().len(),
        asked
    );
}

#[tokio::test]
async fn a_mod_that_calls_itself_server_only_is_left_out() {
    let toml = |test: &str| {
        format!("[[mods]]\nmodId = \"m\"\nversion = \"1\"\ndisplayTest = \"{test}\"\n")
    };
    let server_only = toml("IGNORE_SERVER_VERSION");
    let matched = toml("MATCH_VERSION");
    let quilt = |environment: &str| {
        let text = json!({
            "quilt_loader": { "id": "q", "version": "1" },
            "minecraft": { "environment": environment },
        });
        zipped(&[("quilt.mod.json", &text.to_string())])
    };
    for (kind, mods) in [
        (
            ServerKind::Fabric,
            vec![
                ("server.jar", fabric("s", "S", "server"), false),
                ("client.jar", fabric("c", "C", "client"), true),
                ("both.jar", jar("b"), true),
                // Judged by what this server reads of it.
                (
                    "multi-server.jar",
                    zipped(&[
                        ("fabric.mod.json", r#"{"id":"x","environment":"server"}"#),
                        ("META-INF/mods.toml", &matched),
                    ]),
                    false,
                ),
                (
                    "multi-fabric.jar",
                    zipped(&[
                        ("fabric.mod.json", r#"{"id":"y","environment":"*"}"#),
                        ("META-INF/mods.toml", &server_only),
                    ]),
                    true,
                ),
                // Nothing is told: it is sent.
                ("silent.jar", zipped(&[("readme.txt", "hello")]), true),
            ],
        ),
        (
            ServerKind::Quilt,
            vec![
                ("server.jar", quilt("dedicated_server"), false),
                ("both.jar", quilt("*"), true),
                ("fabric.jar", fabric("f", "F", "server"), false),
            ],
        ),
        (
            ServerKind::Forge,
            vec![
                (
                    "server.jar",
                    zipped(&[("META-INF/mods.toml", &server_only)]),
                    false,
                ),
                (
                    "both.jar",
                    zipped(&[("META-INF/mods.toml", &matched)]),
                    true,
                ),
            ],
        ),
        (
            ServerKind::NeoForge,
            vec![
                (
                    "server.jar",
                    zipped(&[("META-INF/neoforge.mods.toml", &server_only)]),
                    false,
                ),
                (
                    "both.jar",
                    zipped(&[("META-INF/neoforge.mods.toml", &matched)]),
                    true,
                ),
            ],
        ),
    ] {
        let world = World::new(kind).await;
        for (name, bytes, _) in &mods {
            world.put(&format!("mods/{name}"), bytes);
        }
        let pack = world.pack().await;
        for (name, _, sent) in &mods {
            let is_sent = names(&pack).contains(name);
            assert_eq!(is_sent, *sent, "{kind:?} {name}: {:?}", names(&pack));
        }
    }
}

#[tokio::test]
async fn a_file_from_curseforge_is_never_sent_from_this_pc() {
    let [paged, searched, listed] = ["paged", "searched", "listed"].map(jar);
    let known = [of(&listed, "listed", "client_and_server")];
    let world = World::knowing(ServerKind::Fabric, &known).await;
    let page = "https://www.curseforge.com/minecraft/mc-mods/jei/files/1";
    let files = "https://edge.forgecdn.net/files/1/a.jar";
    downloaded(&world.put("mods/paged.jar", &paged), page, files);
    let front = "https://www.curseforge.com/";
    downloaded(&world.put("mods/searched.jar", &searched), front, files);
    downloaded(&world.put("mods/listed.jar", &listed), page, files);

    let pack = world.pack().await;

    assert_eq!(
        named(&pack, "paged.jar").from,
        Source::Web {
            page: page.to_string()
        }
    );
    // Where no page is known, the search of the app's with the name.
    assert_eq!(
        named(&pack, "searched.jar").from,
        Source::Web {
            page: "https://www.curseforge.com/minecraft/search?class=mc-mods&search=searched"
                .to_string()
        }
    );
    // What Modrinth has too is taken from there.
    assert!(matches!(
        named(&pack, "listed.jar").from,
        Source::Modrinth { .. }
    ));
    for bytes in [&paged, &searched, &listed] {
        assert_eq!(world.bytes(bytes), None);
    }
}

#[tokio::test]
async fn files_under_names_that_would_not_do_are_left_out() {
    let world = World::new(ServerKind::Fabric).await;
    world.put(
        "mods/good.jar",
        &fabric("g", &format!("Line\none\u{202e} {}", "가".repeat(300)), "*"),
    );
    world.put("mods/SHORT~1.jar", &jar("short"));
    world.put("mods/turn\u{202e}ed.jar", &jar("turned"));
    world.put(&format!("mods/{}.jar", "n".repeat(200)), &jar("long"));

    let pack = world.pack().await;

    assert_eq!(names(&pack), ["good.jar"]);
    assert_eq!(
        (pack.left_out, pack.left_out_needed, pack.needed_out),
        (3, true, 3)
    );
    let title = &pack.files[0].title;
    assert_eq!(title.chars().count(), 200);
    assert!(title.starts_with("Lineone 가"), "{title}");
}

#[tokio::test]
async fn the_list_is_numbered_anew_only_when_what_friends_get_changes() {
    let world = World::new(ServerKind::Fabric).await;
    let file = world.put("mods/a.jar", &jar("a"));
    assert_eq!(world.pack().await.list, 1);
    assert_eq!(world.pack().await.list, 1);
    // Nothing that friends get is different.
    world.put("mods/b.jar.disabled", &jar("b"));
    world.put("plugins/c.jar", &jar("c"));
    let friends = &world.friends;
    friends.show(ID, false).unwrap();
    friends.show(ID, true).unwrap();
    assert_eq!(world.pack().await.list, 1);
    // Nor after the app was started again.
    let again = world.again();
    assert_eq!(pack_of(&again).await.list, 1);

    fs::rename(&file, world.server.join("mods/a.jar.disabled")).unwrap();
    assert_eq!(pack_of(&again).await.list, 2);
    fs::rename(world.server.join("mods/a.jar.disabled"), &file).unwrap();
    assert_eq!(pack_of(&again).await.list, 3);
    let defaults = Defaults {
        memory_mb: Some(8192),
        ..Defaults::default()
    };
    friends.set_defaults(ID, defaults).unwrap();
    assert_eq!(pack_of(&again).await.list, 4);
}

#[tokio::test]
async fn a_file_that_was_hashed_is_not_read_again() {
    let world = World::new(ServerKind::Fabric).await;
    let bytes = jar("a");
    let file = world.put("mods/a.jar", &bytes);
    assert_eq!(world.pack().await.files[0].sha512, sha512(&bytes));
    let modified = fs::metadata(&file).unwrap().modified().unwrap();
    // Other bytes of the same size and time, which nobody who goes by those
    // can tell apart.
    fs::write(&file, vec![0; bytes.len()]).unwrap();
    let written = File::options().write(true).open(&file).unwrap();
    written.set_modified(modified).unwrap();

    assert_eq!(world.pack().await.files[0].sha512, sha512(&bytes));
    assert_eq!(
        pack_of(&world.again()).await.files[0].sha512,
        sha512(&bytes)
    );
}

#[tokio::test]
async fn bytes_are_given_only_for_a_file_on_a_list_of_a_server_that_is_shown() {
    let world = World::new(ServerKind::Fabric).await;
    let bytes = jar("a");
    world.put("mods/a.jar", &bytes);
    // No list was given yet.
    assert_eq!(world.bytes(&bytes), None);
    world.pack().await;
    assert_eq!(world.bytes(&bytes), Some(bytes.clone()));
    assert_eq!(world.bytes(b"another file"), None);

    world.friends.show(ID, false).unwrap();
    assert_eq!(world.bytes(&bytes), None);
    world.friends.show(ID, true).unwrap();
    assert_eq!(world.bytes(&bytes), Some(bytes.clone()));

    // What the list no longer has is not sent for it.
    fs::remove_file(world.server.join("mods/a.jar")).unwrap();
    world.put("mods/b.jar.disabled", &bytes);
    world.pack().await;
    assert_eq!(world.bytes(&bytes), None);

    // Nor anything of a server that is listed no more.
    world.put("mods/c.jar", &bytes);
    world.pack().await;
    world.store.forget(ID).unwrap();
    assert_eq!(world.bytes(&bytes), None);
}

#[tokio::test]
async fn a_file_that_changed_since_it_was_listed_is_not_sent() {
    let world = World::new(ServerKind::Fabric).await;
    let bytes = jar("a");
    let file = world.put("mods/a.jar", &bytes);
    world.pack().await;

    let later = std::time::SystemTime::now() + Duration::from_secs(60);
    fs::write(&file, vec![0; bytes.len()]).unwrap();
    let written = File::options().write(true).open(&file).unwrap();
    written.set_modified(later).unwrap();
    drop(written);

    assert_eq!(world.bytes(&bytes), None);
}

#[tokio::test]
async fn no_link_is_followed_to_a_mod() {
    let world = World::new(ServerKind::Fabric).await;
    let bytes = jar("a");
    let file = world.put("mods/a.jar", &bytes);
    world.pack().await;

    // The folder is moved away and a link put in its place: the very file is
    // still reached by the same path.
    let elsewhere = world.dir.path().join("elsewhere");
    fs::rename(file.parent().unwrap(), &elsewhere).unwrap();
    junction(&world.server.join("mods"), &elsewhere);

    assert_eq!(world.bytes(&bytes), None);
    let listed = world.contents.for_friends(ID).await;
    assert!(matches!(listed, Err(Error::Link { .. })), "{listed:?}");
}

#[tokio::test]
async fn a_shader_that_was_saved_as_required_is_not_required() {
    let world = World::new(ServerKind::Fabric).await;
    world.add(Place::Shader, "shine.zip", &zipped(&[("shaders/a", "2")]));
    // As an earlier build could write it.
    let record = world.paths.state.join("friends").join(format!("{ID}.json"));
    let mut kept: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    kept["own"][0]["must"] = json!(true);
    fs::write(&record, kept.to_string()).unwrap();

    assert!(!world.friends.own(ID).unwrap()[0].must);
    assert!(!world.pack().await.files[0].must);
}

#[tokio::test]
async fn why_a_chosen_file_is_not_sent_is_told() {
    let world = World::new(ServerKind::Fabric).await;
    let server = fabric("menu", "Server Menu", "*");
    let shared = fabric("shared", "Shared", "*");
    world.put("mods/menu.jar", &server);
    world.put("mods/shared.jar", &shared);
    // The same mod in another file, the very file, and one whose copy goes.
    let mine = fabric("menu", "My Menu", "client");
    let fresh = zipped(&[("pack.mcmeta", "{}")]);
    world.add(Place::Mod, "menu-mine.jar", &mine);
    // Another mod, under the name of one of the server's.
    let other = fabric("other", "Other", "client");
    world.add(Place::Mod, "menu.jar", &other);
    world.add(Place::Mod, "shared.jar", &shared);
    world.add(Place::ResourcePack, "fresh.zip", &fresh);
    world.add(
        Place::Mod,
        "sodium.jar",
        &fabric("sodium", "Sodium", "client"),
    );
    fs::remove_file(copy_of(&world, &fresh)).unwrap();

    let (pack, unsent) = world.contents.for_friends_told(ID).await.unwrap();

    assert_eq!(names(&pack), ["menu.jar", "shared.jar", "sodium.jar"]);
    let unsent: Vec<(Place, [u8; 64], NotSent)> = unsent
        .into_iter()
        .map(|one| (one.place, one.sha512, one.why))
        .collect();
    assert_eq!(
        unsent,
        [
            (Place::Mod, sha512(&mine), NotSent::OnServer),
            (Place::Mod, sha512(&other), NotSent::NameTaken),
            (Place::Mod, sha512(&shared), NotSent::OnServer),
            (Place::ResourcePack, sha512(&fresh), NotSent::Gone),
        ]
    );
    assert_eq!(pack, world.pack().await);
}

#[tokio::test]
async fn files_for_friends_only_are_kept_by_the_app_and_sent() {
    let world = World::new(ServerKind::Fabric).await;
    let menu = fabric("menu", "Mod Menu", "client");
    let [fresh, shine] = [
        zipped(&[("pack.mcmeta", "{}"), ("a", "1")]),
        zipped(&[("shaders/a", "2")]),
    ];
    world.add(Place::Mod, "menu.jar", &menu);
    world.add(Place::ResourcePack, "fresh.zip", &fresh);
    world.add(Place::Shader, "shine.zip", &shine);
    // Copies: what the host chose may go, and nothing is in the server.
    fs::remove_dir_all(world.dir.path().join("chosen")).unwrap();
    assert!(!world.server.join("mods").exists());

    let pack = world.pack().await;

    let listed: Vec<(Place, &str, &str, bool)> = pack
        .files
        .iter()
        .map(|file| (file.place, &*file.name, &*file.title, file.must))
        .collect();
    assert_eq!(
        listed,
        [
            (Place::Mod, "menu.jar", "Mod Menu", true),
            (Place::ResourcePack, "fresh.zip", "fresh.zip", true),
            (Place::Shader, "shine.zip", "shine.zip", false),
        ]
    );
    assert!(pack.files.iter().all(|file| file.from == Source::Host));
    assert_eq!(world.bytes(&menu), Some(menu.clone()));
    assert_eq!(world.bytes(&fresh), Some(fresh.clone()));

    let friends = &world.friends;
    friends.must(ID, Place::Mod, "menu.jar", false).unwrap();
    // A shader is never required, whatever is asked for.
    friends.must(ID, Place::Shader, "SHINE.zip", true).unwrap();
    friends
        .take_out(ID, Place::ResourcePack, "fresh.zip")
        .unwrap();

    let own: Vec<(String, bool)> = friends
        .own(ID)
        .unwrap()
        .into_iter()
        .map(|added| (added.name, added.must))
        .collect();
    assert_eq!(
        own,
        [
            ("menu.jar".to_string(), false),
            ("shine.zip".to_string(), false)
        ]
    );
    let changed = world.pack().await;
    assert_eq!(names(&changed), ["menu.jar", "shine.zip"]);
    assert_eq!(changed.list, pack.list + 1);
    assert_eq!(world.bytes(&fresh), None);
    let gone = friends.take_out(ID, Place::ResourcePack, "fresh.zip");
    assert!(gone.is_err(), "{gone:?}");
}

#[tokio::test]
async fn a_file_of_a_name_that_is_there_takes_its_place() {
    let world = World::new(ServerKind::Fabric).await;
    world.add(Place::Mod, "menu.jar", &fabric("menu", "Old", "client"));
    world
        .friends
        .must(ID, Place::Mod, "menu.jar", false)
        .unwrap();

    world.add(Place::Mod, "Menu.jar", &fabric("menu", "New", "client"));

    let pack = world.pack().await;
    assert_eq!(names(&pack), ["Menu.jar"]);
    assert_eq!(pack.files[0].title, "New");
    assert!(!pack.files[0].must, "what was chosen for it stays");
}

#[tokio::test]
async fn what_the_server_has_too_is_one_entry() {
    let same = jar("same");
    let server_menu = fabric("menu", "Menu 1", "*");
    let known = [of(&same, "same", "client_or_server")];
    let world = World::knowing(ServerKind::Fabric, &known).await;
    world.put("mods/same.jar", &same);
    world.put("mods/menu-1.jar", &server_menu);
    world.put("mods/other.jar", &jar("other"));
    // The very file under another name, the same mod in another version, and
    // another file under a name the server has.
    world.add(Place::Mod, "copy.jar", &same);
    world.add(Place::Mod, "menu-2.jar", &fabric("menu", "Menu 2", "*"));
    world.add(Place::Mod, "other.jar", &jar("unlike"));

    let pack = world.pack().await;

    assert_eq!(names(&pack), ["menu-1.jar", "other.jar", "same.jar"]);
    assert_eq!(named(&pack, "other.jar").sha512, sha512(&jar("other")));
    // The host said friends must have it.
    assert!(named(&pack, "same.jar").must);
    world
        .friends
        .must(ID, Place::Mod, "copy.jar", false)
        .unwrap();
    assert!(!named(&world.pack().await, "same.jar").must);
}

#[tokio::test]
async fn a_file_for_friends_from_curseforge_is_not_sent_from_this_pc() {
    let world = World::new(ServerKind::Fabric).await;
    let bytes = zipped(&[("a", "1")]);
    let file = world.chosen("Fresh Animations.zip", &bytes);
    let front = "https://www.curseforge.com/";
    downloaded(&file, front, "https://edge.forgecdn.net/a.zip");
    world
        .friends
        .put(ID, Place::ResourcePack, Own::File(file))
        .unwrap();

    let pack = world.pack().await;

    assert_eq!(
        pack.files[0].from,
        Source::Web {
            page: "https://www.curseforge.com/minecraft/search?class=texture-packs&search=Fresh+Animations.zip"
                .to_string()
        }
    );
    assert_eq!(world.bytes(&bytes), None);
}

#[tokio::test]
async fn a_version_of_modrinth_can_be_added_for_friends() {
    let world = World::new(ServerKind::Fabric).await;
    let version = Version {
        id: "v1".to_string(),
        project: "sodium".to_string(),
        number: "0.8".to_string(),
        channel: Channel::Release,
        published: std::time::SystemTime::UNIX_EPOCH,
        games: Vec::new(),
        loaders: Vec::new(),
        environment: Some("client_only".to_string()),
        needs: Vec::new(),
        files: vec![VersionFile {
            name: "sodium.jar".to_string(),
            url: address("sodium"),
            sha512: Hash([7; 64]),
            size: 10,
        }],
    };
    let title = "Sodium".to_string();
    let own = Own::Modrinth { title, version };

    world.friends.put(ID, Place::Mod, own).unwrap();

    let pack = world.pack().await;
    let file = named(&pack, "sodium.jar");
    assert_eq!(
        (&*file.title, file.number.as_deref()),
        ("Sodium", Some("0.8"))
    );
    assert_eq!((file.size, file.sha512), (10, [7; 64]));
    assert_eq!(
        file.from,
        Source::Modrinth {
            url: address("sodium"),
            project: "sodium".to_string(),
            version: "v1".to_string(),
        }
    );
}

/// A version of Modrinth's with one file, which is not that of any test.
fn found(project: &str, title: &str) -> Own {
    let version = Version {
        id: format!("{project}v2"),
        project: project.to_string(),
        number: "2".to_string(),
        channel: Channel::Release,
        published: std::time::SystemTime::UNIX_EPOCH,
        games: Vec::new(),
        loaders: Vec::new(),
        environment: None,
        needs: Vec::new(),
        files: vec![VersionFile {
            name: format!("{project}-2.jar"),
            url: address(project),
            sha512: Hash([7; 64]),
            size: 10,
        }],
    };
    let title = title.to_string();
    Own::Modrinth { title, version }
}

#[tokio::test]
async fn a_mod_from_curseforge_and_the_same_one_from_modrinth_are_one() {
    // Modrinth calls the project otherwise than the mod calls itself.
    let menu = fabric("menu-both", "Mod Menu", "client");
    let listed = [of(&menu, "menuproject", "client_only")];
    for file_first in [true, false] {
        let world = World::knowing(ServerKind::Fabric, &listed).await;
        let file = world.chosen("menu.jar", &menu);
        // As the manager does it: it asks about each file before that goes in.
        let put_file = async || {
            let (contents, file) = (&world.contents, file.clone());
            let asks = contents.asks_for_friends(ID, Place::Mod, file.clone());
            let asks = asks.await.unwrap().map(|asks| (asks.unfit, asks.replaces));
            let there = world.friends.own(ID).unwrap();
            assert_eq!(asks, (!file_first).then_some((false, there)));
            // Another one than the one that asked, as the manager opens one each time.
            let friends = Friends::open(&world.paths);
            friends.put_over(ID, Place::Mod, Own::File(file)).unwrap()
        };
        let put_found = || {
            let own = found("menuproject", "Menu of the shop");
            world.friends.put_over(ID, Place::Mod, own).unwrap()
        };
        let (added, replaced) = match file_first {
            true => {
                put_file().await;
                put_found()
            }
            false => {
                put_found();
                put_file().await
            }
        };

        let left = match file_first {
            true => "menuproject-2.jar",
            false => "menu.jar",
        };
        assert_eq!(names(&world.pack().await), [left], "{file_first}");
        // It is told, and can be taken back.
        assert_eq!(replaced.len(), 1, "{file_first}");
        world.friends.unput(ID, &added, &replaced).unwrap();
        let own = world.friends.own(ID).unwrap();
        assert_eq!(own, replaced, "{file_first}");
    }
}

#[tokio::test]
async fn what_is_asked_about_is_replaced_also_where_modrinth_does_not_answer() {
    let menu = fabric("joinedmenu", "Joined Menu", "client");
    let listed = [of(&menu, "joinedproject", "client_only")];
    let first = World::knowing(ServerKind::Fabric, &listed).await;
    let file = first.chosen("joined.jar", &menu);
    let asks = first.contents.asks_for_friends(ID, Place::Mod, file);
    asks.await.unwrap();
    // Another server, where the same file is looked at while nothing is known.
    let world = World::new(ServerKind::Fabric).await;
    let own = found("joinedproject", "Menu of the shop");
    world.friends.put(ID, Place::Mod, own).unwrap();
    let file = world.chosen("joined.jar", &menu);

    let asks = world
        .contents
        .asks_for_friends(ID, Place::Mod, file.clone());
    let asks = asks.await.unwrap();

    let friends = &world.friends;
    let (_, gone) = friends.put_over(ID, Place::Mod, Own::File(file)).unwrap();
    assert_eq!(gone.len(), 1);
    assert_eq!(asks.map(|asks| asks.replaces), Some(gone));
}

#[tokio::test]
async fn where_modrinth_does_not_know_a_file_the_title_tells_the_same_mod() {
    let world = World::new(ServerKind::Fabric).await;
    world.add(
        Place::Mod,
        "menu.jar",
        &fabric("menu-alone", "Mod Menu", "client"),
    );
    world.add(Place::Mod, "other.jar", &fabric("other", "Other", "client"));
    let friends = &world.friends;

    let own = found("menuproject", "mod menu");
    let (_, replaced) = friends.put_over(ID, Place::Mod, own).unwrap();

    let gone: Vec<&str> = replaced.iter().map(|one| &*one.name).collect();
    assert_eq!(gone, ["menu.jar"]);
    assert_eq!(
        names(&world.pack().await),
        ["menuproject-2.jar", "other.jar"]
    );
    // Two files that say what they are are told apart by that, whatever their titles.
    let like = fabric("unlike", "Other", "client");
    world.add(Place::Mod, "like-other.jar", &like);
    assert_eq!(world.friends.own(ID).unwrap().len(), 3);
}

#[tokio::test]
async fn a_file_that_modrinth_knows_is_not_taken_for_another_project_of_its_title() {
    let menu = fabric("menu-known", "Mod Menu", "client");
    let listed = [of(&menu, "one", "client_only")];
    let world = World::knowing(ServerKind::Fabric, &listed).await;
    let file = world.chosen("menu.jar", &menu);
    let asks = world
        .contents
        .asks_for_friends(ID, Place::Mod, file.clone());
    asks.await.unwrap();
    let friends = &world.friends;
    friends.put(ID, Place::Mod, Own::File(file)).unwrap();

    friends
        .put(ID, Place::Mod, found("two", "Mod Menu"))
        .unwrap();

    assert_eq!(names(&world.pack().await), ["menu.jar", "two-2.jar"]);
}

#[tokio::test]
async fn a_file_that_cannot_be_given_to_friends_is_not_added() {
    let world = World::new(ServerKind::Fabric).await;
    let friends = &world.friends;
    let zip = zipped(&[("a", "1")]);
    let put = |place, name: &str| friends.put(ID, place, Own::File(world.chosen(name, &zip)));

    for (place, name) in [
        (Place::Mod, "a.zip"),
        (Place::ResourcePack, "a.jar"),
        (Place::Shader, "a.txt"),
    ] {
        let refused = put(place, name);
        assert!(
            matches!(refused, Err(Error::NotContent)),
            "{name}: {refused:?}"
        );
    }
    for name in ["SHORT~1.jar", "a\u{202e}b.jar"] {
        let refused = put(Place::Mod, name);
        assert!(
            matches!(refused, Err(Error::BadName(_))),
            "{name}: {refused:?}"
        );
    }
    let folder = world.dir.path().join("chosen/folder.jar");
    fs::create_dir_all(&folder).unwrap();
    assert!(friends.put(ID, Place::Mod, Own::File(folder)).is_err());

    assert_eq!(friends.own(ID).unwrap(), []);
}

#[tokio::test]
async fn the_recommended_settings_are_sieved_before_they_are_sent() {
    let world = World::new(ServerKind::Fabric).await;
    let pack = world.pack().await;
    assert_eq!((pack.memory_mb, pack.jvm), (2048, Vec::new()));
    world.put("mods/a.jar", &jar("a"));
    assert_eq!(world.pack().await.memory_mb, 4096);
    assert_eq!(recommended_memory(101), 6144);

    let chosen = Defaults {
        loader: None,
        memory_mb: Some(100),
        jvm: " -XX:+UseZGC  -javaagent:a.jar\n-XX:-UseNUMA -Xss1M -Xmx9G".to_string(),
        ..Defaults::default()
    };
    world.friends.set_defaults(ID, chosen.clone()).unwrap();

    assert_eq!(world.friends.defaults(ID).unwrap(), chosen);
    let pack = world.pack().await;
    assert_eq!(pack.memory_mb, 512);
    assert_eq!(pack.jvm, ["-XX:+UseZGC", "-XX:-UseNUMA"]);
}

#[tokio::test]
async fn the_loader_of_a_server_without_mods_is_fabric_once_friends_are_given_a_mod() {
    let loader = |kind, version: Option<&str>| {
        Some(Loader {
            kind,
            version: version.map(str::to_string),
        })
    };
    let paper = World::new(ServerKind::Paper).await;
    let of_paper = || paper.contents.friends_loader(ID).unwrap();
    assert_eq!(of_paper(), None);
    paper.add(Place::ResourcePack, "a.zip", &zipped(&[("a", "1")]));
    assert_eq!(of_paper(), None);
    paper.add(Place::Mod, "a.jar", &jar("a"));
    assert_eq!(of_paper(), loader(LoaderKind::Fabric, None));
    paper
        .friends
        .set_defaults(ID, chosen_for(LoaderKind::Fabric, "26.4.1", "0.18.4"))
        .unwrap();
    assert_eq!(of_paper(), loader(LoaderKind::Fabric, Some("0.18.4")));

    // A server with mods has its own, of the version it has.
    for (kind, of_link) in [
        (ServerKind::Fabric, LoaderKind::Fabric),
        (ServerKind::Quilt, LoaderKind::Quilt),
        (ServerKind::Forge, LoaderKind::Forge),
        (ServerKind::NeoForge, LoaderKind::NeoForge),
    ] {
        let world = World::new(kind).await;
        let found = world.contents.friends_loader(ID).unwrap();
        assert_eq!(found, loader(of_link, Some("7")), "{kind:?}");
        let chosen = chosen_for(of_link, "26.4.1", "0.18.4");
        world.friends.set_defaults(ID, chosen).unwrap();
        let found = world.contents.friends_loader(ID).unwrap();
        assert_eq!(found, loader(of_link, Some("0.18.4")), "{kind:?}");
    }
    // The build of Arclight is not that of its mod loader.
    let arclight = World::new(ServerKind::Arclight).await;
    let found = arclight.contents.friends_loader(ID).unwrap();
    assert_eq!(found, loader(LoaderKind::Forge, None));
}

/// A version of a loader that was chosen for friends, of this game.
fn chosen_for(kind: LoaderKind, game: &str, version: &str) -> Defaults {
    Defaults {
        loader: Some(version.to_string()),
        loader_for: Some(LoaderFor {
            kind,
            game: game.to_string(),
        }),
        ..Defaults::default()
    }
}

/// Another core for the one server, whose build this is.
fn change_core(world: &World, kind: ServerKind, game: &str, build: &str) {
    let change = |config: &mut ServerConfig| {
        config.kind = kind;
        config.game = game.to_string();
        config.build = build.to_string();
    };
    world.store.change(ID, change).unwrap();
}

#[tokio::test]
async fn a_build_chosen_for_friends_counts_only_for_the_core_it_was_chosen_for() {
    let world = World::new(ServerKind::Forge).await;
    change_core(&world, ServerKind::Forge, "1.20.1", "47.4.0");
    let chosen = Defaults {
        memory_mb: Some(8192),
        jvm: "-XX:+UseZGC".to_string(),
        ..chosen_for(LoaderKind::Forge, "1.20.1", "47.3.0")
    };
    world.friends.set_defaults(ID, chosen.clone()).unwrap();
    let now = || {
        let loader = world.contents.friends_loader(ID).unwrap().unwrap();
        (loader.kind, loader.version.unwrap())
    };
    assert_eq!(now(), (LoaderKind::Forge, "47.3.0".to_string()));

    // Another kind, another game, and both.
    for (kind, game, build, of_link) in [
        (
            ServerKind::NeoForge,
            "1.20.1",
            "47.1.106",
            LoaderKind::NeoForge,
        ),
        (ServerKind::Forge, "26.4.1", "68.0.2", LoaderKind::Forge),
        (
            ServerKind::NeoForge,
            "26.4.1",
            "26.4.1.5",
            LoaderKind::NeoForge,
        ),
    ] {
        change_core(&world, kind, game, build);
        assert_eq!(now(), (of_link, build.to_string()));
        let pack = world.pack().await;
        assert_eq!(pack.memory_mb, 8192);
        assert_eq!(pack.jvm, ["-XX:+UseZGC"]);
    }

    // Another build of the same core leaves it, and so does the way back.
    change_core(&world, ServerKind::Forge, "1.20.1", "47.4.1");
    assert_eq!(now(), (LoaderKind::Forge, "47.3.0".to_string()));
    assert_eq!(world.friends.defaults(ID).unwrap(), chosen);
}

#[tokio::test]
async fn a_build_chosen_before_its_core_was_noted_stays_only_where_it_fits() {
    use ServerKind::{Fabric, Forge, NeoForge, Quilt};
    for (kind, game, build, chosen, stays) in [
        (Fabric, "26.4.1", "0.18.4", "0.18.3", true),
        (Quilt, "26.4.1", "0.29.2", "0.29.1", true),
        (Forge, "1.20.1", "47.4.0", "47.3.0", true),
        (NeoForge, "26.4.1", "26.4.1.5", "26.4.1.4-beta", true),
        (Fabric, "26.4.1", "0.18.4", "47.3.0", false),
        (Forge, "26.4.1", "68.0.2", "47.3.0", false),
        (Forge, "1.20.1", "47.4.0", "0.18.3", false),
        (NeoForge, "26.4.1", "26.4.1.5", "47.3.0", false),
        (NeoForge, "26.4.1", "26.4.1.5", "21.1.268", false),
    ] {
        let world = World::new(kind).await;
        change_core(&world, kind, game, build);
        let old = Defaults {
            loader: Some(chosen.to_string()),
            memory_mb: Some(8192),
            ..Defaults::default()
        };
        world.friends.set_defaults(ID, old).unwrap();
        let now = || {
            let loader = world.contents.friends_loader(ID).unwrap().unwrap();
            loader.version.unwrap()
        };

        let taken = if stays { chosen } else { build };
        assert_eq!(now(), taken, "{kind:?} {game} {chosen}");
        // From then on it is one of this core, or gone.
        let defaults = world.friends.defaults(ID).unwrap();
        assert_eq!(defaults.loader.is_some(), stays);
        assert_eq!(defaults.loader_for.is_some(), stays);
        assert_eq!(defaults.memory_mb, Some(8192));
        change_core(&world, kind, "1.19.2", "9");
        assert_eq!(now(), "9");
    }
}

#[tokio::test]
async fn what_is_told_not_to_be_for_friends_is_asked_about_before_it_goes_in() {
    let asked = async |world: &World, place, name: &str, bytes: &[u8]| {
        let file = world.chosen(name, bytes);
        let asks = world.contents.asks_for_friends(ID, place, file).await;
        let asks = asks.unwrap().filter(|asks| asks.unfit);
        asks.map(|asks| asks.title)
    };
    let forge = zipped(&[("META-INF/mods.toml", "[[mods]]\nmodId = \"f\"")]);
    let plugin = zipped(&[("plugin.yml", "name: Vault\nversion: 1")]);
    let pack = zipped(&[("data/a/b.json", "{}"), ("pack.mcmeta", "{\"pack\": {}}")]);
    let silent = zipped(&[("assets/a.txt", "1")]);
    let known = jar("known");
    let listed = of(&known, "known", "client_and_server");
    let world = World::knowing(ServerKind::Fabric, &[listed]).await;

    // Another loader, and another kind than the tab, each by what it calls itself.
    let other = asked(&world, Place::Mod, "forge.jar", &forge).await;
    assert_eq!(other.as_deref(), Some("forge.jar"));
    let other = asked(&world, Place::Mod, "vault.jar", &plugin).await;
    assert_eq!(other.as_deref(), Some("Vault"));
    for place in [Place::ResourcePack, Place::Shader] {
        let other = asked(&world, place, "pack.zip", &pack).await;
        assert_eq!(other.as_deref(), Some("pack.zip"), "{place:?}");
        assert_eq!(asked(&world, place, "a.zip", &silent).await, None);
    }
    // What fits, what says nothing, and what the putting itself refuses.
    assert_eq!(asked(&world, Place::Mod, "a.jar", &jar("a")).await, None);
    assert_eq!(asked(&world, Place::Mod, "b.jar", &silent).await, None);
    assert_eq!(asked(&world, Place::Mod, "known.jar", &known).await, None);
    assert_eq!(asked(&world, Place::Mod, "forge.zip", &forge).await, None);
    assert_eq!(
        asked(&world, Place::Mod, "no.jar", b"not a zip").await,
        None
    );

    // Another version of the game, which Modrinth tells of a file.
    world
        .store
        .change(ID, |config| config.game = "26.5".to_string())
        .unwrap();
    let other = asked(&world, Place::Mod, "known.jar", &known).await;
    assert_eq!(other.as_deref(), Some("known"));
    // Looking puts nothing in.
    assert_eq!(world.friends.own(ID).unwrap(), []);
}

#[tokio::test]
async fn what_a_file_would_take_the_place_of_is_told_before_and_stays_required() {
    let world = World::new(ServerKind::Fabric).await;
    let friends = &world.friends;
    world.add(Place::Mod, "sodium.jar", &jar("sodium"));
    world.add(Place::Mod, "other.jar", &jar("other"));
    friends.must(ID, Place::Mod, "other.jar", false).unwrap();
    world.add(
        Place::ResourcePack,
        "sodium.zip",
        &zipped(&[("pack.mcmeta", "{}")]),
    );
    let told = async |name: &str, bytes: &[u8]| {
        let file = world.chosen(name, bytes);
        let asks = world.contents.asks_for_friends(ID, Place::Mod, file).await;
        let replaces = asks.unwrap().map(|asks| asks.replaces).unwrap_or_default();
        let names = replaces.into_iter().map(|one| (one.name, one.must));
        names.collect::<Vec<_>>()
    };
    let sodium = || ("sodium.jar".to_string(), true);
    let other = || ("other.jar".to_string(), false);

    // By its name, as Windows compares it, and by what the mod calls itself.
    assert_eq!(told("SODIUM.jar", &jar("new")).await, [sodium()]);
    assert_eq!(told("sodium-2.jar", &jar("sodium")).await, [sodium()]);
    assert_eq!(told("new.jar", &jar("new")).await, []);
    // One of each: what was required stays so, whichever comes first.
    let both = jar("sodium");
    assert_eq!(told("other.jar", &both).await, [other(), sodium()]);
    assert_eq!(friends.own(ID).unwrap().len(), 3, "looking changes nothing");

    world.add(Place::Mod, "other.jar", &both);

    let own = friends.own(ID).unwrap();
    let mods: Vec<_> = own.iter().filter(|one| one.place == Place::Mod).collect();
    assert_eq!(mods.len(), 1);
    assert_eq!((mods[0].name.as_str(), mods[0].must), ("other.jar", true));
}

#[tokio::test]
async fn what_was_chosen_goes_with_a_server_that_is_removed() {
    let world = World::new(ServerKind::Fabric).await;
    world.add(Place::Mod, "a.jar", &jar("a"));
    world.friends.show(ID, false).unwrap();
    let chosen = Defaults {
        memory_mb: Some(8192),
        ..Defaults::default()
    };
    world.friends.set_defaults(ID, chosen).unwrap();
    world.pack().await;

    // As the manager does it.
    world.store.forget(ID).unwrap();
    world.contents.forget(ID);

    assert_eq!(world.friends.own(ID).unwrap(), []);
    assert!(world.friends.shown(ID));
    assert_eq!(world.friends.defaults(ID).unwrap(), Defaults::default());
    let kept = world.paths.state.join("friends");
    let left: Vec<_> = fs::read_dir(&kept).into_iter().flatten().collect();
    assert!(left.is_empty(), "{left:?}");
    let listed = world.contents.for_friends(ID).await;
    assert!(matches!(listed, Err(Error::UnknownServer(_))), "{listed:?}");
}

#[tokio::test]
async fn what_was_chosen_waits_thirty_days_for_a_server_off_the_list() {
    let world = World::new(ServerKind::Fabric).await;
    world.add(Place::Mod, "a.jar", &jar("a"));
    world.friends.show(ID, false).unwrap();
    world.friends.invite().unwrap();
    let now = std::time::SystemTime::now();
    let who = mcsm_core::people::Account {
        name: "Alex".to_string(),
        uuid: Default::default(),
    };
    world.friends.came(ID, [1; 32], &who, now).unwrap();
    let mark = world.paths.state.join("content").join("a.unlisted");
    let age = |days: u64| {
        let file = File::options().write(true).open(&mark).unwrap();
        let then = now - Duration::from_secs(days * 24 * 60 * 60);
        file.set_modified(then).unwrap();
    };

    // As the manager does it.
    world.store.forget(ID).unwrap();
    world.contents.unlist(ID);

    // Who waits for it does so no longer.
    assert_eq!(world.friends.asked(ID, now).unwrap(), []);
    age(29);
    world.contents.expire();
    assert!(!world.friends.shown(ID), "what was hidden is not shown");
    assert_eq!(world.friends.own(ID).unwrap().len(), 1);

    age(31);
    world.contents.expire();
    assert_eq!(world.friends.own(ID).unwrap(), []);
    let kept = world.paths.state.join("friends");
    let left: Vec<_> = fs::read_dir(&kept).into_iter().flatten().collect();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn a_record_of_the_choices_that_cannot_be_read_hides_the_server() {
    let world = World::new(ServerKind::Fabric).await;
    world.add(Place::Mod, "a.jar", &jar("a"));
    let record = world.paths.state.join("friends/a.json");
    fs::write(&record, "not a record").unwrap();

    let friends = &world.friends;
    assert!(!friends.shown(ID));
    assert!(friends.own(ID).is_err());
    assert!(friends.show(ID, true).is_err());
    assert!(world.contents.for_friends(ID).await.is_err());
    // Nothing was written over what the host chose.
    assert_eq!(fs::read_to_string(&record).unwrap(), "not a record");
}

#[tokio::test(flavor = "multi_thread")]
async fn with_changes_that_wait_on_a_running_server_the_list_is_of_what_runs() {
    let world = World::new(ServerKind::Fabric).await;
    let [off, out] = [jar("off"), jar("out")];
    world.put("mods/off.jar", &off);
    world.put("mods/out.jar", &out);
    let running = Running::start(&world).await;
    let before = world.pack().await;

    let listed = world.contents.list(ID, Kind::Mod).await.unwrap();
    let at = |name: &str| {
        let item = listed.iter().find(|item| item.file == name).unwrap();
        item.at.clone()
    };
    let new = jar("new");
    let edits = vec![
        Edit::Off(at("off.jar")),
        Edit::Out(at("out.jar")),
        Edit::PutFile {
            from: world.chosen("new.jar", &new),
            name: "new.jar".to_string(),
            kind: Kind::Mod,
            page: None,
            curseforge: false,
            over: None,
            seen: None,
        },
    ];
    let done = world
        .contents
        .change(
            &running.backups,
            ID,
            edits,
            Arc::new(|_, _| {}),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(done.told, Told::AtNextStart);

    let during = world.pack().await;
    assert_eq!(names(&during), ["off.jar", "out.jar"]);
    assert_eq!(during.list, before.list);
    assert_eq!(world.bytes(&off), Some(off.clone()));
    assert_eq!(world.bytes(&out), Some(out.clone()));
    // What waits to be put in is not there yet.
    assert_eq!(world.bytes(&new), None);

    running.stop().await;
    world.contents.apply(&running.backups, ID).await.unwrap();
    let after = world.pack().await;
    assert_eq!(names(&after), ["new.jar"]);
    assert_eq!(after.list, before.list + 1);
}

/// The server of a world, running a program in the place of Java.
struct Running {
    supervisor: Arc<mcsm_core::run::Supervisor>,
    backups: Arc<mcsm_core::backup::Backups>,
    server: PathBuf,
    java: PathBuf,
}

impl Running {
    async fn start(world: &World) -> Running {
        use mcsm_core::run::{Options, RunState, Supervisor};
        let (paths, http) = (&world.paths, &world.http);
        let ctx = CoreCtx {
            paths: paths.clone(),
            contents: world.contents.clone(),
            store: world.store.clone(),
            java: Arc::new(mcsm_core::java::JavaStore::new(paths)),
            catalog: mcsm_core::catalog::Catalog::open(paths, http.clone()),
            jobs: Arc::new(mcsm_core::jobs::Jobs::new()),
            layout: Arc::new(mcsm_core::layout::LayoutStore::open(paths)),
            plans: Arc::new(mcsm_core::plans::PlanStore::open(paths)),
            cores: mcsm_core::cores::Cores::open(paths),
            reach: mcsm_core::reach::Reach::open(paths),
            http: http.clone(),
        };
        let options = Options {
            stop_limit: PATIENCE,
            free_memory_mb: Arc::new(|| Some(64_000)),
            look_interval: Duration::from_millis(20),
            count_interval: 20 * PATIENCE,
            program_data: None,
            ..Options::default()
        };
        let supervisor = Supervisor::with_options(ctx.clone(), options);
        let backups = mcsm_core::backup::Backups::new(ctx, supervisor.clone());

        let server = world.server.clone();
        fs::write(server.join("server.jar"), "").unwrap();
        // For the fake server, which holds nothing of the game: nobody agrees
        // to anything here.
        fs::write(server.join("eula.txt"), "eula=true\n").unwrap();
        let settings = format!("server-ip=127.0.0.1\nserver-port={}\n", fake::free_port());
        fs::write(server.join("server.properties"), settings).unwrap();
        let java = fake::java_exe(paths);
        fs::create_dir_all(java.parent().unwrap()).unwrap();
        fs::write(&java, fake::fake_server()).unwrap();
        supervisor.start(ID, false).await.unwrap();
        let mut state = supervisor.state(ID);
        let reached = state.wait_for(|now| matches!(now.state, RunState::Running { .. }));
        tokio::time::timeout(PATIENCE, reached)
            .await
            .expect("it does not come to run")
            .unwrap();
        Running {
            supervisor,
            backups,
            server,
            java,
        }
    }

    async fn stop(&self) {
        self.supervisor.stop(ID).await.unwrap();
        let mut state = self.supervisor.state(ID);
        let off = state.wait_for(|now| now.state.is_off());
        tokio::time::timeout(PATIENCE, off)
            .await
            .expect("it does not end")
            .unwrap();
    }
}

impl Drop for Running {
    /// Ends the server, also when the test failed.
    fn drop(&mut self) {
        let _ = fs::write(self.server.join("end-of-test"), "");
        let start = std::time::Instant::now();
        // The file of a running program cannot be removed.
        while self.java.exists() && fs::remove_file(&self.java).is_err() {
            if start.elapsed() > PATIENCE {
                assert!(std::thread::panicking(), "a fake server is still running");
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[tokio::test]
async fn the_players_mods_of_a_pack_are_sent_as_far_as_they_fit_the_server() {
    let server_mod = fabric("shared", "Shared", "*");
    let optional = jar("optional");
    let server_side = jar("admin");
    let world = World::new(ServerKind::Fabric).await;
    world.put("mods/shared.jar", &server_mod);
    world.put("mods/optional.jar", &optional);
    world.put("mods/admin.jar", &server_side);
    let file = |at: &str, project: &str, optional: bool| {
        json!({
            "at": at,
            "url": format!("https://cdn.modrinth.com/data/{project}/versions/v/x.jar"),
            "sha512": Hash([project.len() as u8; 64]).hex(),
            "size": 5,
            "optional": optional,
        })
    };
    let mut files = vec![
        file("mods/sodium.jar", "sodium", false),
        file("mods/maybe.jar", "maybe", true),
        file("resourcepacks/pretty.zip", "prettier", false),
        // Not marked as optional, and a shader all the same.
        file("shaderpacks/shine.zip", "shines", false),
        // Named as a mod of the server is, and nowhere a friend can take it.
        file("mods/SHARED.jar", "another", false),
        file("config/a.toml", "configs", false),
    ];
    files.push(json!({
        "at": "mods/elsewhere.jar",
        "url": "https://github.com/a/elsewhere.jar",
        "sha512": Hash([9; 64]).hex(),
        "size": 5,
        "optional": false,
    }));
    let pack = |game: &str| {
        json!({ "schema": 1, "files": {}, "pack": {
            "project": null, "slug": null, "name": "Cobble", "version": null,
            "number": "1.2", "files": {},
            "players": {
                "game": game,
                "kind": ServerKind::Fabric,
                "size": 5,
                "sha512": Hash([1; 64]).hex(),
                "url": null,
                "not_for_players": [Hash(sha512(&server_side)).hex()],
                "optional": [Hash(sha512(&optional)).hex()],
                "files": files,
            },
        }})
    };
    let folder = world.paths.state.join("content");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("a.json"), pack("26.4.1").to_string()).unwrap();

    let told = world.pack().await;

    let listed: Vec<(Place, &str, bool)> = told
        .files
        .iter()
        .map(|file| (file.place, file.name.as_str(), file.must))
        .collect();
    assert_eq!(
        listed,
        [
            (Place::Mod, "maybe.jar", false),
            (Place::Mod, "optional.jar", false),
            (Place::Mod, "shared.jar", true),
            (Place::Mod, "sodium.jar", true),
            (Place::ResourcePack, "pretty.zip", true),
            (Place::Shader, "shine.zip", false),
        ]
    );
    // Its file was a file of the user's, of which no copy is there: that is
    // told as missing, and so is the file whose name another has.
    assert_eq!(told.modpack, None);
    // With them what only the pack would have brought.
    assert_eq!(
        (told.left_out, told.left_out_needed, told.needed_out),
        (4, true, 3)
    );

    // The server has another game by now: nothing of the pack is for it, so
    // nothing of it is missing.
    fs::write(folder.join("a.json"), pack("1.20.1").to_string()).unwrap();
    let older = pack_of(&world.again()).await;
    assert_eq!(
        (older.left_out, older.left_out_needed, older.needed_out),
        (0, false, 0)
    );
    assert_eq!(names(&older), ["optional.jar", "shared.jar"]);
}

/// Writes what is noted of the modpack of the one server.
fn note_pack(world: &World, more: Value) {
    let mut pack = json!({
        "project": null, "slug": null, "name": "Cobble", "version": null,
        "number": null, "files": {},
    });
    for (key, value) in more.as_object().unwrap() {
        pack[key] = value.clone();
    }
    let folder = world.paths.state.join("content");
    fs::create_dir_all(&folder).unwrap();
    let record = json!({ "schema": 1, "files": {}, "pack": pack });
    fs::write(folder.join("a.json"), record.to_string()).unwrap();
}

fn hex(bytes: &[u8]) -> String {
    Hash(sha512(bytes)).hex()
}

#[tokio::test]
async fn a_mod_that_came_in_a_pack_from_curseforge_is_not_sent_from_this_pc() {
    let [packed, known, added, kept] = ["packed", "known", "added", "kept"].map(jar);
    let listed = [of(&known, "known", "client_and_server")];
    let world = World::knowing(ServerKind::Fabric, &listed).await;
    world.put("mods/packed.jar", &packed);
    world.put("mods/known.jar", &known);
    world.put("mods/added.jar", &added);
    let of_curseforge = [hex(&packed), hex(&known), hex(&kept)];
    note_pack(
        &world,
        json!({ "sided": true, "curseforge": of_curseforge }),
    );
    // The very bytes of a mod of the pack, added for friends only.
    world.add(Place::Mod, "kept.jar", &kept);

    let pack = world.pack().await;

    for name in ["packed.jar", "kept.jar"] {
        let from = &named(&pack, name).from;
        assert!(matches!(from, Source::Web { .. }), "{name}: {from:?}");
    }
    let known = &named(&pack, "known.jar").from;
    assert!(matches!(known, Source::Modrinth { .. }), "{known:?}");
    assert_eq!(named(&pack, "added.jar").from, Source::Host);
    assert_eq!(world.bytes(&packed), None);
    assert_eq!(world.bytes(&kept), None);
}

/// Where Modrinth has the file of the pack below.
const PACK_AT: &str = "https://cdn.modrinth.com/data/PROJECT/versions/VERSION/Cobble.mrpack";

/// Has Modrinth know a version of a modpack with these bytes, and expect to be
/// asked about it this often.
async fn has_the_pack(world: &World, bytes: &[u8], asked: u64) {
    has_a_pack_for(world, &["26.4.1"], &["fabric"], PACK_AT, bytes, asked).await;
}

/// The same with a version that names these games and loaders, and its file there.
async fn has_a_pack_for(
    world: &World,
    games: &[&str],
    loaders: &[&str],
    at: &str,
    bytes: &[u8],
    asked: u64,
) {
    let version = json!({
        "id": "VERSION",
        "project_id": "PROJECT",
        "version_number": "1.2",
        "version_type": "release",
        "date_published": "2026-12-01T12:00:00Z",
        "game_versions": games,
        "loaders": loaders,
        "dependencies": [],
        "files": [{
            "filename": "Cobble.mrpack",
            "url": at,
            "hashes": { "sha512": hex(bytes) },
            "size": bytes.len(),
            "primary": true
        }]
    });
    Mock::given(method("GET"))
        .and(path("/v2/versions"))
        .respond_with(ResponseTemplate::new(200).set_body_json([version]))
        .expect(asked)
        .mount(&world.modrinth)
        .await;
}

#[tokio::test]
async fn a_pack_noted_before_the_players_side_is_asked_about_once() {
    let world = World::new(ServerKind::Fabric).await;
    let bytes = b"the file of the pack";
    has_the_pack(&world, bytes, 1).await;
    let noted = json!({ "project": "PROJECT", "version": "VERSION", "number": "1.2" });
    note_pack(&world, noted);

    let pack = world.pack().await;

    let modpack = pack.modpack.clone().unwrap();
    let from = Source::Modrinth {
        url: PACK_AT.to_string(),
        project: "PROJECT".to_string(),
        version: "VERSION".to_string(),
    };
    assert_eq!((modpack.from, modpack.size), (from, bytes.len() as u64));
    assert_eq!(modpack.sha512, sha512(bytes));
    assert_eq!(pack.left_out, 0);
    // It is noted: nobody is asked again.
    assert_eq!(world.pack().await.modpack, pack.modpack);
    assert_eq!(pack_of(&world.again()).await.modpack, pack.modpack);
}

#[tokio::test]
async fn an_old_pack_is_checked_by_the_game_and_loader_of_its_own_version() {
    let noted = json!({ "project": "PROJECT", "version": "VERSION", "number": "1.2" });
    for (kind, game) in [
        (ServerKind::Fabric, "1.21.11"),
        (ServerKind::NeoForge, "26.4.1"),
        (ServerKind::Paper, "26.4.1"),
    ] {
        let world = World::new(ServerKind::Fabric).await;
        has_the_pack(&world, b"the file of the pack", 1).await;
        note_pack(&world, noted.clone());
        change_core(&world, kind, game, "1");
        assert_eq!(world.pack().await.modpack, None, "{kind:?} {game}");

        // With the core it is for it is sent, and nobody is asked again.
        change_core(&world, ServerKind::Fabric, "26.4.1", "1");
        let pack = world.pack().await;
        assert!(pack.modpack.is_some(), "{kind:?} {game}");
    }
}

const PACK_NOTED: &str = "/data/Cobble.mrpack";

/// A server with a pack of an earlier version of the app. The version of the pack
/// names several games and loaders, and is asked about this often. With it, the
/// file of the pack, which is for Fabric and the game 26.4.1.
async fn with_an_unclear_pack(kind: ServerKind, game: &str, asked: u64) -> (World, Vec<u8>) {
    let index = json!({
        "formatVersion": 1, "game": "minecraft", "versionId": "1.2", "name": "Cobble",
        "files": [],
        "dependencies": { "minecraft": "26.4.1", "fabric-loader": "0.17.2" },
    });
    let bytes = zipped(&[("modrinth.index.json", &index.to_string())]);
    let world = World::new(ServerKind::Fabric).await;
    let at = format!("{}{PACK_NOTED}", world.modrinth.uri());
    let (games, loaders) = (["1.21.11", "26.4.1"], ["fabric", "quilt"]);
    has_a_pack_for(&world, &games, &loaders, &at, &bytes, asked).await;
    let noted = json!({ "project": "PROJECT", "version": "VERSION", "number": "1.2" });
    note_pack(&world, noted);
    change_core(&world, kind, game, "1");
    (world, bytes)
}

async fn gives_the_file(world: &World, answer: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(PACK_NOTED))
        .respond_with(answer)
        .mount(&world.modrinth)
        .await;
}

/// How often the file of the pack was asked for.
async fn file_asked(world: &World) -> usize {
    let requests = world.modrinth.received_requests().await.unwrap();
    let of_file = requests.iter().filter(|one| one.url.path() == PACK_NOTED);
    of_file.count()
}

/// What is noted of the side of the players.
fn players_noted(world: &World) -> Value {
    let record = world.paths.state.join("content").join("a.json");
    let record: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
    record["pack"]["players"].clone()
}

/// The download of the pack's own file, as the manager has it for friends.
async fn fetching(contents: &Arc<Contents>, id: &str) -> Fetching {
    let archive = contents.archive_of(id).await.unwrap().expect("it is read");
    contents.fetch_archive(&archive, PATIENCE)
}

async fn is_awaited(contents: &Arc<Contents>, id: &str) -> bool {
    let archive = contents.archive_of(id).await.unwrap();
    let awaited = archive.is_some_and(|archive| archive.awaited);
    assert_eq!(contents.for_a_friend(id).await.unwrap().1, awaited);
    awaited
}

/// The server has another of those its version names by now.
#[tokio::test]
async fn an_old_pack_whose_version_names_several_is_for_what_its_own_file_says() {
    for (kind, game) in [
        (ServerKind::Fabric, "1.21.11"),
        (ServerKind::Quilt, "26.4.1"),
    ] {
        let (world, bytes) = with_an_unclear_pack(kind, game, 1).await;
        gives_the_file(&world, ResponseTemplate::new(200).set_body_bytes(bytes)).await;

        let fetch = fetching(&world.contents, ID).await;
        tokio::time::timeout(PATIENCE, fetch).await.unwrap();

        // It is kept for the core it is for, and nothing is missing until then.
        assert_eq!(world.pack().await.left_out, 0, "{kind:?} {game}");
        assert!(world.contents.archive_of(ID).await.unwrap().is_none());
        let noted = players_noted(&world);
        assert_eq!(
            (&noted["game"], &noted["kind"]),
            (&json!("26.4.1"), &json!("fabric"))
        );
    }
}

/// A list is made without the file, and the file is asked for once however many
/// ask. The list is another one when it has come, which is told.
#[tokio::test]
async fn a_list_does_not_wait_for_the_file_of_an_old_pack() {
    let (world, bytes) = with_an_unclear_pack(ServerKind::Fabric, "1.21.11", 1).await;
    let slow = ResponseTemplate::new(200).set_body_bytes(bytes);
    gives_the_file(&world, slow.set_delay(Duration::from_secs(5))).await;
    // Nothing is fetched by the making of a list.
    world.contents.for_friends_told(ID).await.unwrap();
    assert!(is_awaited(&world.contents, ID).await);
    assert_eq!(file_asked(&world).await, 0);
    let mut changed = world.contents.changed();
    let holds = tokio::spawn(fetching(&world.contents, ID).await);

    let lists = async {
        let first = world.pack().await;
        assert_eq!(world.pack().await, first);
        first
    };
    let first = tokio::time::timeout(Duration::from_secs(4), lists).await;
    let first = first.expect("a list waits for the file");
    assert_eq!((first.left_out, first.left_out_needed), (1, false));
    assert!(is_awaited(&world.contents, ID).await);
    changed.borrow_and_update();

    fetching(&world.contents, ID).await.await;
    holds.await.unwrap();
    assert!(changed.has_changed().unwrap(), "it is told");
    let then = world.pack().await;
    assert_eq!(then.left_out, 0);
    assert!(then.list > first.list, "a launcher takes the new one");
    assert_eq!(file_asked(&world).await, 1);
}

/// Only what names others, and nothing that is not known, says that the pack is for
/// another game or mod loader. As long as that is open a game may need the pack.
#[tokio::test]
async fn friends_wait_for_an_old_pack_unless_its_version_proves_it_for_another() {
    let both = ["1.21.11", "26.4.1"];
    let cases: [(&[&str], &[&str], ServerKind, bool); 13] = [
        (&both, &["fabric", "quilt"], ServerKind::Fabric, true),
        (&both, &["fabric", "quilt"], ServerKind::Forge, false),
        (&both, &["fabric", "quilt"], ServerKind::Paper, false),
        (
            &["1.20.1", "1.20.2"],
            &["fabric"],
            ServerKind::Fabric,
            false,
        ),
        // Nothing, or not all, is said.
        (&[], &["fabric"], ServerKind::Fabric, true),
        (&[], &["fabric"], ServerKind::Forge, false),
        (&["26.4.1"], &[], ServerKind::Fabric, true),
        (&["1.20.1"], &[], ServerKind::Fabric, false),
        (&[], &[], ServerKind::Paper, true),
        (&["26.4.1"], &["new-loader"], ServerKind::Fabric, true),
        (&both, &["quilt", "new-loader"], ServerKind::Fabric, true),
        // One that is known beside one that is not settles nothing either.
        (
            &["26.4.1"],
            &["quilt", "new-loader"],
            ServerKind::Fabric,
            true,
        ),
        (
            &["26.4.1"],
            &["new-loader", "fabric"],
            ServerKind::Fabric,
            true,
        ),
    ];
    for (games, loaders, kind, waits) in cases {
        let world = World::new(ServerKind::Fabric).await;
        let at = format!("{}{PACK_NOTED}", world.modrinth.uri());
        has_a_pack_for(&world, games, loaders, &at, b"a pack", 1).await;
        let noted = json!({ "project": "PROJECT", "version": "VERSION", "number": "1.2" });
        note_pack(&world, noted);
        change_core(&world, kind, "26.4.1", "1");
        let said = format!("{games:?} {loaders:?} {kind:?}");
        assert_eq!(is_awaited(&world.contents, ID).await, waits, "{said}");
        // What it is for is still to be read, for when that core is back.
        assert!(world.contents.archive_of(ID).await.unwrap().is_some());
    }
}

/// Also one that comes too slowly: what cannot be had is not waited for again.
#[tokio::test]
async fn a_file_of_an_old_pack_that_cannot_be_had_is_waited_for_once() {
    for slow in [false, true] {
        let (world, _) = with_an_unclear_pack(ServerKind::Fabric, "1.21.11", 1).await;
        let answer = ResponseTemplate::new(404);
        let answer = match slow {
            true => answer.set_delay(PATIENCE),
            false => answer,
        };
        gives_the_file(&world, answer).await;
        let contents = &world.contents;
        let archive = contents.archive_of(ID).await.unwrap().unwrap();
        let within = Duration::from_secs(1);

        // All who wait have the one result, and one who comes right after that too.
        let all = [(); 3].map(|()| contents.fetch_archive(&archive, within));
        let all = futures_util::future::join_all(all);
        tokio::time::timeout(PATIENCE / 2, all).await.unwrap();
        contents.fetch_archive(&archive, within).await;

        assert_eq!(file_asked(&world).await, 1, "{slow}");
        assert!(!is_awaited(contents, ID).await, "{slow}");
        assert_eq!(world.pack().await.left_out, 1);
    }
}

#[tokio::test]
async fn a_download_of_an_old_pack_ends_with_the_last_who_holds_it() {
    let (world, bytes) = with_an_unclear_pack(ServerKind::Fabric, "1.21.11", 1).await;
    let slow = ResponseTemplate::new(200).set_body_bytes(bytes);
    gives_the_file(&world, slow.set_delay(Duration::from_secs(2))).await;
    let begins = Duration::from_secs(1);
    let mut one = fetching(&world.contents, ID).await;
    let mut other = fetching(&world.contents, ID).await;
    let both = async { tokio::join!(&mut one, &mut other) };
    assert!(tokio::time::timeout(begins, both).await.is_err());
    drop(one);
    // It goes on for the other.
    assert!(tokio::time::timeout(begins / 2, &mut other).await.is_err());
    assert_eq!(file_asked(&world).await, 1);
    drop(other);

    tokio::time::sleep(begins * 2).await;
    assert!(is_awaited(&world.contents, ID).await, "nobody had it");
    fetching(&world.contents, ID).await.await;
    assert_eq!(file_asked(&world).await, 2);
    assert!(!is_awaited(&world.contents, ID).await);
}

/// The file of the pack that a server had when it was removed comes, or fails, once
/// a server of the same id has another pack: that one is waited for as before.
#[tokio::test]
async fn what_comes_late_of_a_pack_changes_nothing_for_the_one_after_it() {
    for comes in [true, false] {
        let world = World::new(ServerKind::Fabric).await;
        let (old, new) = (a_pack_file("old"), a_pack_file("new"));
        let versions =
            [("old", &old), ("new", &new)].map(|(name, bytes)| a_version(&world, name, bytes));
        Mock::given(method("GET"))
            .and(path("/v2/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(versions))
            .mount(&world.modrinth)
            .await;
        let answer = match comes {
            true => ResponseTemplate::new(200).set_body_bytes(old),
            false => ResponseTemplate::new(404),
        };
        Mock::given(method("GET"))
            .and(path("/data/old.mrpack"))
            .respond_with(answer.set_delay(Duration::from_secs(1)))
            .mount(&world.modrinth)
            .await;
        note_pack(&world, json!({ "project": "PROJECT", "version": "old" }));
        assert!(is_awaited(&world.contents, ID).await);
        let late = tokio::spawn(fetching(&world.contents, ID).await);

        let config = world
            .store
            .with_server(ID, |server| Ok(server.config.clone()));
        world.store.forget(ID).unwrap();
        world.contents.forget(ID);
        let dir = world.dir.path().join("again");
        world.store.add(&dir, &config.unwrap()).unwrap();
        note_pack(&world, json!({ "project": "PROJECT", "version": "new" }));
        assert!(is_awaited(&world.contents, ID).await);
        late.await.unwrap();

        assert!(is_awaited(&world.contents, ID).await, "{comes}");
        assert_eq!(world.pack().await.left_out, 1);
        assert_eq!(players_noted(&world), Value::Null, "{comes}");
    }
}

/// The file of a pack for the game 26.4.1 and Fabric.
fn a_pack_file(name: &str) -> Vec<u8> {
    let index = json!({
        "formatVersion": 1, "game": "minecraft", "versionId": "1.2", "name": name,
        "files": [],
        "dependencies": { "minecraft": "26.4.1", "fabric-loader": "0.17.2" },
    });
    zipped(&[("modrinth.index.json", &index.to_string())])
}

/// The version of a pack with this file, which names two games.
fn a_version(world: &World, name: &str, bytes: &[u8]) -> Value {
    json!({
        "id": name, "project_id": "PROJECT", "version_number": "1.2",
        "version_type": "release", "date_published": "2026-12-01T12:00:00Z",
        "game_versions": ["1.21.11", "26.4.1"], "loaders": ["fabric"],
        "dependencies": [],
        "files": [{
            "filename": "Cobble.mrpack", "primary": true,
            "url": format!("{}/data/{name}.mrpack", world.modrinth.uri()),
            "hashes": { "sha512": hex(bytes) }, "size": bytes.len(),
        }],
    })
}

/// Two servers of one pack fetch its file once, and one of another pack waits for
/// neither of them.
#[tokio::test]
async fn the_file_of_an_old_pack_is_fetched_once_and_waits_for_no_other() {
    let world = World::new(ServerKind::Fabric).await;
    let mut versions = Vec::new();
    for (name, wait) in [("slow", 3), ("quick", 0)] {
        let (bytes, at) = (a_pack_file(name), format!("/data/{name}.mrpack"));
        versions.push(a_version(&world, name, &bytes));
        let answer = ResponseTemplate::new(200).set_body_bytes(bytes);
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(answer.set_delay(Duration::from_secs(wait)))
            .expect(1)
            .mount(&world.modrinth)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/v2/versions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(versions))
        .mount(&world.modrinth)
        .await;
    let records = world.paths.state.join("content");
    fs::create_dir_all(&records).unwrap();
    let servers = [(ID, "slow"), ("b", "slow"), ("c", "quick")];
    for (id, version) in servers {
        if id != ID {
            let config = ServerConfig {
                kind: ServerKind::Fabric,
                ..fake::config(id, "")
            };
            world
                .store
                .add(&world.dir.path().join(id), &config)
                .unwrap();
        }
        let pack = json!({
            "project": "PROJECT", "slug": null, "name": "Cobble", "version": version,
            "number": "1.2", "files": {},
        });
        let record = json!({ "schema": 1, "files": {}, "pack": pack });
        fs::write(records.join(format!("{id}.json")), record.to_string()).unwrap();
    }

    let contents = &world.contents;
    let mut comes = Vec::new();
    for (id, _) in servers {
        assert!(is_awaited(contents, id).await);
        comes.push(tokio::spawn(fetching(contents, id).await));
    }
    let quick = comes.pop().unwrap();
    tokio::time::timeout(PATIENCE, quick)
        .await
        .unwrap()
        .unwrap();
    assert!(!is_awaited(contents, "c").await);
    for id in [ID, "b"] {
        assert!(is_awaited(contents, id).await, "it waited for another pack");
    }
    for one in comes {
        tokio::time::timeout(PATIENCE, one).await.unwrap().unwrap();
    }
    for id in [ID, "b"] {
        assert!(!is_awaited(contents, id).await);
        let record = fs::read(records.join(format!("{id}.json"))).unwrap();
        let record: Value = serde_json::from_slice(&record).unwrap();
        assert!(!record["pack"]["players"].is_null(), "{id}");
    }
}

#[tokio::test]
async fn the_file_of_an_old_pack_that_failed_is_asked_for_again_later() {
    let (world, bytes) = with_an_unclear_pack(ServerKind::Fabric, "1.21.11", 1).await;
    let fails = Mock::given(method("GET"))
        .and(path(PACK_NOTED))
        .respond_with(ResponseTemplate::new(404))
        .mount_as_scoped(&world.modrinth)
        .await;
    for _ in 0..3 {
        fetching(&world.contents, ID).await.await;
        assert_eq!(world.pack().await.left_out, 1);
    }
    assert_eq!(file_asked(&world).await, 1, "not at each request");
    assert_eq!(players_noted(&world), Value::Null);

    drop(fails);
    gives_the_file(&world, ResponseTemplate::new(200).set_body_bytes(bytes)).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(6 * 60)).await;
    tokio::time::resume();
    fetching(&world.contents, ID).await.await;
    assert_eq!(world.pack().await.left_out, 0);
}

#[tokio::test]
async fn what_cannot_be_known_of_an_old_pack_is_said_to_be_missing() {
    // Modrinth does not answer for it, a file of the user's with a version of
    // its own and one without, of which the note does not say what it was.
    let cases = [
        (
            json!({ "project": "PROJECT", "version": "VERSION", "number": "1.2" }),
            1,
        ),
        (json!({ "number": "1.2" }), 1),
        (json!({}), 1),
        // And one noted by now without a players side is a server pack.
        (json!({ "sided": true, "number": "1.2" }), 0),
    ];
    for (noted, missing) in cases {
        let world = World::new(ServerKind::Fabric).await;
        note_pack(&world, noted.clone());

        let pack = world.pack().await;

        assert_eq!(pack.modpack, None, "{noted}");
        assert_eq!(pack.left_out, missing, "{noted}");
        assert!(!pack.left_out_needed, "{noted}");
    }
}

/// It says what is never sent from this PC, so an empty one must not stand in for it.
#[tokio::test]
async fn while_what_is_noted_cannot_be_read_there_is_no_list_and_it_stays_as_it_is() {
    use std::os::windows::fs::OpenOptionsExt;
    let world = World::new(ServerKind::Fabric).await;
    // Something to hash, which is noted then.
    world.put("mods/menu.jar", &jar("menu"));
    note_pack(&world, json!({ "number": "1.2" }));
    let record = world.paths.state.join("content").join("a.json");
    let before = fs::read(&record).unwrap();

    let alone = File::options().read(true).share_mode(0).open(&record);
    let alone = alone.unwrap();
    let contents = world.again();
    let refused = contents.for_friends(ID).await;
    assert!(refused.is_err(), "{refused:?}");
    drop(alone);
    assert_eq!(fs::read(&record).unwrap(), before);

    // Then the pack is known still, of which something is missing.
    let pack = pack_of(&contents).await;
    assert_eq!(names(&pack), ["menu.jar"]);
    assert_eq!(pack.left_out, 1);
}

#[tokio::test]
async fn what_waits_to_be_noted_is_waited_for() {
    let world = World::new(ServerKind::Fabric).await;
    world.put("mods/menu.jar", &jar("menu"));
    let restored = world.paths.state.join("content").join("a.restored.json");
    let undo = world.paths.state.join("undo");
    fs::create_dir_all(&undo).unwrap();
    // Of a core: that is no matter of the contents.
    let update = undo.join("a.next");
    fs::write(&update, "{").unwrap();
    assert_eq!(names(&world.pack().await), ["menu.jar"]);
    fs::remove_file(&update).unwrap();

    note_pack(&world, json!({ "number": "1.2" }));
    // What a backup said that was put back, and an update of the pack.
    for waits in [&restored, &update] {
        fs::write(waits, "{").unwrap();
        let contents = world.again();
        let refused = contents.for_friends(ID).await;
        assert!(
            matches!(&refused, Err(Error::PackUnsettled(id)) if id == ID),
            "{refused:?}"
        );
        fs::remove_file(waits).unwrap();
        assert_eq!(names(&pack_of(&contents).await), ["menu.jar"]);
    }
}

#[tokio::test]
async fn a_name_that_another_has_is_told_as_left_out() {
    let world = World::new(ServerKind::Fabric).await;
    world.put("mods/menu.jar", &jar("menu"));
    world.add(Place::Mod, "Menu.jar", &jar("another"));
    let pack = world.pack().await;
    assert_eq!(names(&pack), ["menu.jar"]);
    assert_eq!(
        (pack.left_out, pack.left_out_needed, pack.needed_out),
        (1, true, 1)
    );

    // One that need not be there.
    world
        .friends
        .must(ID, Place::Mod, "Menu.jar", false)
        .unwrap();
    let pack = world.pack().await;
    assert_eq!(
        (pack.left_out, pack.left_out_needed, pack.needed_out),
        (1, false, 0)
    );
}

/// A file for players of a pack, at an address of this length.
fn for_players(at: usize, length: usize, optional: bool) -> Value {
    let long = "x".repeat(length);
    json!({
        "at": format!("mods/m{at:04}.jar"),
        "url": format!("https://cdn.modrinth.com/data/p{at}/versions/v/{long}.jar"),
        "sha512": hex(format!("{at}").as_bytes()),
        "size": 5,
        "optional": optional,
    })
}

/// Notes a pack with these files for players, whose own file Modrinth has.
fn note_players(world: &World, files: Vec<Value>) {
    note_players_at(world, files, json!(PACK_AT), false);
}

/// The same with its own file at `url`, or for the friend to download.
fn note_players_at(world: &World, files: Vec<Value>, url: Value, curseforge: bool) {
    note_pack(
        world,
        json!({
            "sided": true,
            "project": "PROJECT", "version": "VERSION",
            "players": {
                "game": "26.4.1", "kind": ServerKind::Fabric, "size": 5,
                "sha512": hex(b"pack"), "url": url, "files": files,
                "curseforge": curseforge,
            },
        }),
    );
}

#[tokio::test]
async fn a_list_is_held_to_what_can_be_sent_and_tells_what_is_not_on_it() {
    // Longer together than one message may be. Those the game may not be
    // without are the last by their names.
    let world = World::new(ServerKind::Fabric).await;
    let all = 3000;
    let files = |needed_from| {
        let one = |at| for_players(at, 1500, at < needed_from);
        (0..all).map(one).collect::<Vec<_>>()
    };
    note_players_at(&world, files(2000), json!(null), false);

    let pack = world.pack().await;

    // With the pack itself, which is not to be had.
    assert!(pack.files.len() < all);
    assert_eq!(pack.left_out, all - pack.files.len() + 1);
    assert!(!pack.left_out_needed);
    assert_eq!(pack.files.iter().filter(|file| file.must).count(), 1000);

    // With all of them needed, one of them is what is not on it.
    note_players_at(&world, files(0), json!(null), false);
    let told = pack_of(&world.again()).await;
    assert_eq!(told.needed_out, all - told.files.len());
    assert!(told.needed_out > 0 && told.left_out_needed);
    assert_eq!(told.left_out, told.needed_out + 1);
}

/// What the list has no room for comes with the pack, if that is sent.
#[tokio::test]
async fn a_pack_is_needed_where_the_list_has_no_room_for_what_it_brings() {
    let files = |optional| {
        (0..3000)
            .map(|at| for_players(at, 1500, optional))
            .collect::<Vec<_>>()
    };
    for (url, by_hand, optional, must) in [
        (json!(null), true, false, true),
        (json!(null), true, true, false),
        // Fetched with the rest.
        (json!(PACK_AT), false, false, false),
    ] {
        let world = World::new(ServerKind::Fabric).await;
        note_players_at(&world, files(optional), url, by_hand);

        let (pack, unsent) = world.contents.for_friends_told(ID).await.unwrap();

        assert!(pack.files.len() < 3000);
        assert_eq!(pack.modpack.as_ref().unwrap().must, must);
        assert_eq!((pack.left_out, pack.needed_out), (0, 0));
        assert_eq!(unsent, []);
        pack.frame().unwrap();
    }
}

#[tokio::test]
async fn a_list_has_no_more_files_than_one_may() {
    let world = World::new(ServerKind::Fabric).await;
    let files = (0..=mcsm_link::MAX_FILES).map(|at| for_players(at, 1, true));
    note_players_at(&world, files.collect(), json!(null), false);

    let pack = world.pack().await;

    assert_eq!(pack.files.len(), mcsm_link::MAX_FILES);
    // It, and the pack itself.
    assert_eq!(
        (pack.left_out, pack.left_out_needed, pack.needed_out),
        (2, false, 0)
    );
}

#[tokio::test]
async fn a_chosen_file_that_is_one_too_many_is_told() {
    let world = World::new(ServerKind::Fabric).await;
    let mine = fabric("own", "Own", "client");
    world.add(Place::Mod, "own.jar", &mine);
    world
        .friends
        .must(ID, Place::Mod, "own.jar", false)
        .unwrap();
    let files = (0..mcsm_link::MAX_FILES).map(|at| for_players(at, 1, false));
    note_players(&world, files.collect());

    let (pack, unsent) = world.contents.for_friends_told(ID).await.unwrap();

    assert_eq!(pack.files.len(), mcsm_link::MAX_FILES);
    let unsent: Vec<_> = unsent.into_iter().map(|one| one.why).collect();
    assert_eq!(unsent, [NotSent::TooMany]);
}

#[tokio::test]
async fn a_chosen_file_that_no_longer_fits_the_list_is_told() {
    let world = World::new(ServerKind::Fabric).await;
    // Long enough a name that it is larger than what is left over.
    let name = format!("{}.jar", "z".repeat(120));
    world.add(
        Place::Mod,
        &name,
        &fabric("own", &"z".repeat(120), "client"),
    );
    // Longer together than one message may be, the last ones short, so that
    // next to nothing is left over.
    let long = (0..3000).map(|at| for_players(at, 1500, false));
    let short = (3000..3040).map(|at| for_players(at, 1, false));
    note_players(&world, long.chain(short).collect());

    let (pack, unsent) = world.contents.for_friends_told(ID).await.unwrap();

    assert!(!names(&pack).contains(&name.as_str()));
    // And so do some of the pack.
    let unsent = unsent.into_iter().filter(|one| one.of == OfWhat::Own);
    let unsent: Vec<_> = unsent.map(|one| one.why).collect();
    assert_eq!(unsent, [NotSent::TooLarge]);
}

#[tokio::test]
async fn putting_in_and_taking_out_at_once_loses_no_copy() {
    let world = World::new(ServerKind::Fabric).await;
    // Long enough that taking it in takes a moment.
    let bytes = zipped(&[("a", &"a".repeat(1 << 20))]);
    let first = world.chosen("a.zip", &bytes);
    let second = world.chosen("b.zip", &bytes);
    let paths = &world.paths;
    let copy = paths.state.join("friends/a").join(hex(&bytes));
    let friends = &world.friends;
    for round in 0..300 {
        let own = |file: &Path| Own::File(file.to_path_buf());
        friends.put(ID, Place::ResourcePack, own(&first)).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                // It may be gone already, in the place of the other.
                let friends = Friends::open(paths);
                let _ = friends.take_out(ID, Place::ResourcePack, "a.zip");
            });
            scope.spawn(|| {
                let friends = Friends::open(paths);
                friends.put(ID, Place::ResourcePack, own(&second)).unwrap();
            });
        });
        let listed = friends.own(ID).unwrap();
        assert!(listed.is_empty() || copy.is_file(), "round {round}");
        for one in listed {
            friends.take_out(ID, one.place, &one.name).unwrap();
        }
    }
}

#[tokio::test]
async fn an_own_file_that_is_no_archive_is_not_taken() {
    let world = World::new(ServerKind::Fabric).await;
    let friends = &world.friends;
    let whole = jar("a");
    for (place, name, bytes) in [
        (Place::Mod, "a.jar", &b"a text"[..]),
        (Place::ResourcePack, "b.zip", &b"a text"[..]),
        (Place::Shader, "c.zip", &b""[..]),
        // One that is cut short.
        (Place::Mod, "d.jar", &whole[..whole.len() - 8]),
    ] {
        let own = Own::File(world.chosen(name, bytes));
        let refused = friends.put(ID, place, own);
        assert!(
            matches!(refused, Err(Error::NotContent)),
            "{name}: {refused:?}"
        );
    }
    assert_eq!(friends.own(ID).unwrap(), []);
    let copies = world.paths.state.join("friends/a");
    let left = fs::read_dir(copies).map_or(0, |entries| entries.count());
    assert_eq!(left, 0);

    // A jar that says nothing of itself is one.
    world.add(Place::Mod, "plain.jar", &zipped(&[("a/b.class", "x")]));
    assert_eq!(friends.own(ID).unwrap().len(), 1);
}

#[tokio::test]
async fn an_old_note_that_could_not_be_asked_about_is_asked_again_later() {
    let world = World::new(ServerKind::Fabric).await;
    let bytes = b"the file of the pack";
    Mock::given(method("GET"))
        .and(path("/v2/versions"))
        .respond_with(ResponseTemplate::new(404))
        .up_to_n_times(1)
        .mount(&world.modrinth)
        .await;
    has_the_pack(&world, bytes, 1).await;
    let noted = json!({ "project": "PROJECT", "version": "VERSION", "number": "1.2" });
    note_pack(&world, noted);

    let pack = world.pack().await;
    assert_eq!((pack.modpack, pack.left_out), (None, 1));
    // Not at once again.
    assert_eq!(world.pack().await.left_out, 1);

    // At the next start of the app.
    let pack = pack_of(&world.again()).await;
    assert_eq!(pack.left_out, 0);
    assert!(pack.modpack.is_some());
}

#[tokio::test]
async fn two_files_of_one_project_are_both_sent() {
    let server_mod = fabric("shared", "Shared", "*");
    let listed = [of(&server_mod, "shared", "client_and_server")];
    let world = World::knowing(ServerKind::Fabric, &listed).await;
    world.put("mods/shared.jar", &server_mod);
    // A file for players of the very project, as the pack lists it, and one
    // that was added for friends from there.
    let mut client = for_players(1, 1, false);
    client["at"] = json!("mods/shared-client.jar");
    client["url"] = json!("https://cdn.modrinth.com/data/shared/versions/v/x.jar");
    note_players(&world, vec![client]);
    let version = Version {
        id: "v2".to_string(),
        project: "shared".to_string(),
        number: "2".to_string(),
        channel: Channel::Release,
        published: std::time::SystemTime::UNIX_EPOCH,
        games: Vec::new(),
        loaders: Vec::new(),
        environment: None,
        needs: Vec::new(),
        files: vec![VersionFile {
            name: "shared-extra.jar".to_string(),
            url: address("shared"),
            sha512: Hash([7; 64]),
            size: 10,
        }],
    };
    let title = "Shared".to_string();
    let own = Own::Modrinth { title, version };
    world.friends.put(ID, Place::Mod, own).unwrap();

    let pack = world.pack().await;

    assert_eq!(
        names(&pack),
        ["shared-client.jar", "shared-extra.jar", "shared.jar"]
    );
    assert_eq!(pack.left_out, 0);
}

/// A friend goes on without a pack they have to download, unless only that
/// brings what the game may not be without.
#[tokio::test]
async fn a_pack_of_curseforge_is_needed_where_only_it_has_what_is_needed() {
    let elsewhere = |at: &str, optional: bool| {
        json!({
            "at": at, "url": "https://github.com/a/b", "sha512": hex(at.as_bytes()),
            "size": 5, "optional": optional,
        })
    };
    let cases = [
        (vec![elsewhere("mods/a.jar", false)], vec![], true),
        (vec![elsewhere("mods/a.jar", true)], vec![], false),
        (vec![for_players(1, 1, false)], vec![], false),
        (vec![], vec![hex(b"both")], true),
        (vec![], vec![], false),
    ];
    for (files, both, needed) in cases {
        let world = World::new(ServerKind::Fabric).await;
        let players = json!({
            "game": "26.4.1", "kind": ServerKind::Fabric, "size": 5, "curseforge": true,
            "sha512": hex(b"pack"), "url": null, "files": files, "needed_by_both": both,
        });
        note_pack(&world, json!({ "sided": true, "players": players }));

        let pack = world.pack().await;

        let modpack = pack.modpack.expect("the pack");
        assert!(matches!(modpack.from, Source::Web { .. }));
        assert_eq!(modpack.must, needed, "{files:?} {both:?}");
        assert_eq!(pack.left_out, 0);
    }
}

#[tokio::test]
async fn what_players_must_have_of_a_pack_that_cannot_be_sent_is_told() {
    // What the list itself cannot name: a file Modrinth does not have, and
    // one outside the folders of the list.
    let elsewhere = |at: &str, optional: bool| {
        json!({
            "at": at,
            "url": "https://github.com/a/b",
            "sha512": hex(at.as_bytes()),
            "size": 5,
            "optional": optional,
        })
    };
    let cases = [
        // Its own file is gone: the pack and all three.
        (
            vec![
                ("mods/a.jar", false),
                ("resourcepacks/b.zip", true),
                ("config/c", false),
            ],
            4,
            2,
        ),
        (vec![("resourcepacks/b.zip", true)], 2, 0),
        // What the copy would leave out anyway.
        (vec![("datapacks/d.zip", false)], 1, 0),
        (Vec::new(), 1, 0),
    ];
    for (files, missing, needed) in cases {
        let world = World::new(ServerKind::Fabric).await;
        let files: Vec<Value> = files
            .into_iter()
            .map(|(at, optional)| elsewhere(at, optional))
            .collect();
        let players = json!({
            "game": "26.4.1", "kind": ServerKind::Fabric, "size": 5,
            "sha512": hex(b"pack"), "url": null, "files": files,
        });
        note_pack(&world, json!({ "sided": true, "players": players }));

        let pack = world.pack().await;

        assert_eq!(pack.modpack, None);
        assert_eq!((pack.left_out, pack.needed_out), (missing, needed));
        assert_eq!(pack.left_out_needed, needed > 0);
    }
}

#[tokio::test]
async fn an_own_file_that_cannot_be_read_through_is_not_taken() {
    let world = World::new(ServerKind::Fabric).await;
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("a.class", stored).unwrap();
    zip.write_all(b"what was written").unwrap();
    let good = zip.finish().unwrap().into_inner();
    // Changes the field at this place of the only entry, in both of its heads.
    let patched = |local: usize, central: usize, value: &[u8]| {
        let mut zip = good.clone();
        for (mark, at) in [(b"PK\x03\x04", local), (b"PK\x01\x02", central)] {
            let start = zip.windows(4).position(|four| four == mark).unwrap() + at;
            zip[start..start + value.len()].copy_from_slice(value);
        }
        zip
    };
    // Two entries of one name, of which the reader sees only the last.
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for name in ["a.class", "b.class"] {
        zip.start_file(name, stored).unwrap();
        zip.write_all(b"what was written").unwrap();
    }
    let mut twice = zip.finish().unwrap().into_inner();
    while let Some(at) = twice.windows(7).position(|seven| seven == b"b.class") {
        twice[at] = b'a';
    }
    let mut changed = good.clone();
    let text = changed.windows(4).position(|four| four == b"what").unwrap();
    changed[text] ^= 1;
    for (name, bytes) in [
        ("checksum.jar", changed),
        // Bzip2, which the app does not read.
        ("compression.jar", patched(8, 10, &12u16.to_le_bytes())),
        ("encrypted.jar", patched(6, 8, &1u16.to_le_bytes())),
        ("length.jar", patched(22, 24, &15u32.to_le_bytes())),
        ("huge.jar", patched(22, 24, &(3u32 << 30).to_le_bytes())),
        ("twice.jar", twice),
    ] {
        let own = Own::File(world.chosen(name, &bytes));
        let refused = world.friends.put(ID, Place::Mod, own);
        assert!(
            matches!(refused, Err(Error::NotContent)),
            "{name}: {refused:?}"
        );
    }
    assert_eq!(world.friends.own(ID).unwrap(), []);
    world.add(Place::Mod, "good.jar", &good);
}

/// Where the copies of the files for friends of the one server are.
fn copy_of(world: &World, bytes: &[u8]) -> PathBuf {
    let copies = world.paths.state.join("friends").join(ID);
    copies.join(Hash(sha512(bytes)).hex())
}

#[tokio::test]
async fn what_was_set_aside_can_be_put_back_as_it_was() {
    let world = World::new(ServerKind::Fabric).await;
    let fresh = zipped(&[("pack.mcmeta", "{}")]);
    world.add(Place::ResourcePack, "fresh.zip", &fresh);
    let friends = &world.friends;
    friends
        .must(ID, Place::ResourcePack, "fresh.zip", false)
        .unwrap();

    let gone = friends
        .set_aside(ID, Place::ResourcePack, "fresh.zip")
        .unwrap();
    assert!(friends.own(ID).unwrap().is_empty());
    assert!(copy_of(&world, &fresh).exists(), "the copy waits");

    friends.put_back(ID, gone.clone()).unwrap();
    assert_eq!(friends.own(ID).unwrap(), [gone]);
    assert_eq!(names(&world.pack().await), ["fresh.zip"]);
    assert_eq!(world.bytes(&fresh), Some(fresh.clone()));
}

#[tokio::test]
async fn what_an_earlier_run_left_is_removed_before_the_first_change() {
    let world = World::new(ServerKind::Fabric).await;
    let one = zipped(&[("pack.mcmeta", "1")]);
    let left = zipped(&[("pack.mcmeta", "left")]);
    world.add(Place::ResourcePack, "one.zip", &one);
    fs::write(copy_of(&world, &left), &left).unwrap();

    let friends = &world.friends;
    friends
        .set_aside(ID, Place::ResourcePack, "one.zip")
        .unwrap();

    assert!(!copy_of(&world, &left).exists());
    assert!(copy_of(&world, &one).exists());
}

#[tokio::test]
async fn what_can_still_be_brought_back_outlives_what_is_done_after_it() {
    let world = World::new(ServerKind::Fabric).await;
    let old = fabric("menu", "Old", "client");
    let new = fabric("menu", "New", "client");
    let other = fabric("other", "Other", "client");
    world.add(Place::Mod, "menu.jar", &old);
    let friends = &world.friends;
    let own = Own::File(world.chosen("menu.jar", &new));
    let (added, replaced) = friends.put_over(ID, Place::Mod, own).unwrap();

    // The next file of the same putting in, and then one that is taken out.
    let next = Own::File(world.chosen("other.jar", &other));
    friends.put_over(ID, Place::Mod, next).unwrap();
    friends.set_aside(ID, Place::Mod, "other.jar").unwrap();
    friends.unput(ID, &added, &replaced).unwrap();

    assert_eq!(friends.own(ID).unwrap()[0].title, "Old");
    assert_eq!(names(&world.pack().await), ["menu.jar"]);
    assert_eq!(world.bytes(&old), Some(old.clone()));
}

#[tokio::test]
async fn nothing_is_noted_as_back_where_a_copy_is_gone() {
    let world = World::new(ServerKind::Fabric).await;
    let old = fabric("menu", "Old", "client");
    let new = fabric("menu", "New", "client");
    world.add(Place::Mod, "menu.jar", &old);
    let friends = &world.friends;
    let own = Own::File(world.chosen("menu.jar", &new));
    let (added, replaced) = friends.put_over(ID, Place::Mod, own).unwrap();
    fs::remove_file(copy_of(&world, &old)).unwrap();
    let gone = |result: mcsm_core::Result<()>| {
        let Err(Error::Io { source, .. }) = result else {
            panic!("{result:?}");
        };
        assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
    };

    gone(friends.unput(ID, &added, &replaced));
    assert_eq!(friends.own(ID).unwrap(), std::slice::from_ref(&added));

    // Nor what was taken out.
    let taken = friends.set_aside(ID, Place::Mod, "menu.jar").unwrap();
    fs::remove_file(copy_of(&world, &new)).unwrap();
    gone(friends.put_back(ID, taken));
    assert!(friends.own(ID).unwrap().is_empty());
}

#[tokio::test]
async fn what_is_put_back_does_not_take_the_place_of_what_was_put_since() {
    let world = World::new(ServerKind::Fabric).await;
    let old = zipped(&[("pack.mcmeta", "old")]);
    let new = zipped(&[("pack.mcmeta", "new")]);
    world.add(Place::ResourcePack, "a.zip", &old);
    let friends = &world.friends;
    let gone = friends.set_aside(ID, Place::ResourcePack, "a.zip").unwrap();
    world.add(Place::ResourcePack, "a.zip", &new);

    friends.put_back(ID, gone).unwrap();

    let own = friends.own(ID).unwrap();
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].sha512, Hash(sha512(&new)));
}

#[tokio::test]
async fn what_a_new_file_took_the_place_of_can_be_brought_back() {
    let world = World::new(ServerKind::Fabric).await;
    let old = fabric("menu", "Old", "client");
    let new = fabric("menu", "New", "client");
    world.add(Place::Mod, "menu.jar", &old);
    let friends = &world.friends;

    let own = Own::File(world.chosen("menu.jar", &new));
    let (added, replaced) = friends.put_over(ID, Place::Mod, own).unwrap();
    assert_eq!(replaced.len(), 1);
    assert!(copy_of(&world, &old).exists(), "it can still come back");

    friends.unput(ID, &added, &replaced).unwrap();

    let own = friends.own(ID).unwrap();
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].title, "Old");
}

/// A version of Modrinth's of the project of this id, that needs these.
fn needing(project: &str, needs: &[&str]) -> Value {
    let dependencies: Vec<Value> = needs
        .iter()
        .map(|need| json!({ "project_id": need, "dependency_type": "required" }))
        .collect();
    let mut version = version_json(&of(project.as_bytes(), project, "client_only"));
    version["dependencies"] = dependencies.into();
    version
}

/// A Modrinth that has one version of each of these projects, with what it
/// needs, and the names of them all.
async fn has_versions(world: &World, projects: &[(&str, &[&str])]) {
    for (project, needs) in projects {
        Mock::given(method("GET"))
            .and(path(format!("/v2/project/{project}/version")))
            .respond_with(ResponseTemplate::new(200).set_body_json([needing(project, needs)]))
            .mount(&world.modrinth)
            .await;
    }
    let listed: Vec<Value> = projects
        .iter()
        .map(|(id, _)| json!({ "id": id, "slug": id, "title": format!("Title of {id}"), "categories": [] }))
        .collect();
    // In front of the one that knows nothing.
    Mock::given(method("GET"))
        .and(path("/v2/projects"))
        .respond_with(ResponseTemplate::new(200).set_body_json(listed))
        .with_priority(1)
        .mount(&world.modrinth)
        .await;
}

fn chosen_titles(chosen: &[(String, Version)]) -> Vec<&str> {
    chosen.iter().map(|(title, _)| title.as_str()).collect()
}

#[tokio::test]
async fn a_mod_for_friends_comes_with_what_it_needs() {
    let world = World::new(ServerKind::Fabric).await;
    let needs: &[(&str, &[&str])] = &[
        ("wanted", &["library"]),
        ("library", &["deeper"]),
        ("deeper", &["wanted"]),
    ];
    has_versions(&world, needs).await;

    let chosen = world
        .contents
        .choose_for_friends(ID, Place::Mod, "wanted", "Wanted")
        .await
        .unwrap();

    assert_eq!(
        chosen_titles(&chosen),
        ["Wanted", "Title of library", "Title of deeper"]
    );
}

#[tokio::test]
async fn what_the_server_or_friends_have_is_not_brought_along() {
    let library = jar("library");
    let known = [of(&library, "library", "client_and_server")];
    let world = World::knowing(ServerKind::Fabric, &known).await;
    world.put("mods/library.jar", &library);
    has_versions(&world, &[("wanted", &["library"])]).await;
    // The list of the server notes what Modrinth knows the file as.
    world.pack().await;

    let chosen = world
        .contents
        .choose_for_friends(ID, Place::Mod, "wanted", "Wanted")
        .await
        .unwrap();

    assert_eq!(chosen_titles(&chosen), ["Wanted"]);
}

#[tokio::test]
async fn what_is_off_on_the_server_is_brought_along() {
    let library = jar("library");
    let known = [of(&library, "library", "client_and_server")];
    let world = World::knowing(ServerKind::Fabric, &known).await;
    world.put("mods/library.jar.disabled", &library);
    has_versions(&world, &[("wanted", &["library"]), ("library", &[])]).await;
    world.pack().await;

    let chosen = world
        .contents
        .choose_for_friends(ID, Place::Mod, "wanted", "Wanted")
        .await
        .unwrap();

    assert_eq!(chosen_titles(&chosen), ["Wanted", "Title of library"]);
}

#[tokio::test]
async fn a_project_with_nothing_that_fits_is_not_chosen() {
    let world = World::new(ServerKind::Fabric).await;
    Mock::given(method("GET"))
        .and(path("/v2/project/old/version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&world.modrinth)
        .await;

    let chosen = world
        .contents
        .choose_for_friends(ID, Place::Mod, "old", "Old")
        .await;

    assert!(chosen.unwrap().is_empty());
}

#[tokio::test]
async fn what_keeps_friends_out_of_a_server_is_read_from_its_settings() {
    let world = World::new(ServerKind::Fabric).await;
    let looked = || in_the_way(&world.server, "26.3");
    // As the game begins: nothing of it, and the whitelist on.
    assert_eq!(looked(), InTheWay::default());

    world.put(
        "server.properties",
        b"white-list=false\nprevent-proxy-connections=TRUE\n",
    );
    world.put(
        "config/voicechat/voicechat-server.properties",
        b"voice_host=example.org\n",
    );
    let found = InTheWay {
        open_to_all: true,
        refuses_proxies: true,
        voice_host: true,
    };
    assert_eq!(looked(), found);

    world.put(
        "server.properties",
        b"white-list=true\nprevent-proxy-connections=false\n",
    );
    world.put(
        "config/voicechat/voicechat-server.properties",
        b"voice_host=\n",
    );
    assert_eq!(looked(), InTheWay::default());
    // Where a plugin keeps its settings.
    world.put(
        "plugins/voicechat/voicechat-server.properties",
        b"voice_host=10.0.0.1:24454\n",
    );
    assert!(looked().voice_host);
}

#[test]
fn the_options_that_are_not_sent_are_named() {
    assert!(options_not_sent("-XX:+UseG1GC  -XX:+UseZGC").is_empty());
    let one = options_not_sent("-XX:+UseG1GC -javaagent:a.jar -XX:+UseZGC");
    assert_eq!(one, ["-javaagent:a.jar"]);
    // No more than the other side takes.
    let many = vec!["-XX:+UseG1GC"; mcsm_link::MAX_OPTIONS + 1].join(" ");
    assert_eq!(options_not_sent(&many), ["-XX:+UseG1GC"]);
}

/// Why friends do not get what comes with the server, by the name of the file.
fn why_not(unsent: &[Unsent], of: OfWhat) -> Vec<(Place, &str, NotSent)> {
    let unsent = unsent.iter().filter(|one| one.of == of);
    unsent
        .map(|one| (one.place, one.name.as_str(), one.why))
        .collect()
}

#[tokio::test]
async fn what_friends_lack_of_the_server_and_its_pack_is_told_to_the_owner() {
    let world = World::new(ServerKind::Fabric).await;
    world.put("mods/SHORT~1.jar", &jar("short"));
    world.put("mods/taken.jar", &jar("taken"));
    let elsewhere = |at: &str| {
        json!({
            "at": at, "url": "https://github.com/a/b", "sha512": hex(at.as_bytes()),
            "size": 5, "optional": false,
        })
    };
    let taken = json!({
        "at": "mods/Taken.jar", "url": "https://cdn.modrinth.com/data/t/versions/v/t.jar",
        "sha512": hex(b"t"), "size": 5, "optional": false,
    });
    let files = [
        elsewhere("mods/only.jar"),
        elsewhere("shaderpacks/shine.zip"),
        // The pack itself says it of this one.
        elsewhere("config/c"),
        taken,
    ];
    let players = json!({
        "game": "26.4.1", "kind": ServerKind::Fabric, "size": 5,
        "sha512": hex(b"pack"), "url": null, "files": files,
    });
    note_pack(&world, json!({ "sided": true, "players": players }));

    let (_, unsent) = world.contents.for_friends_told(ID).await.unwrap();

    assert_eq!(
        why_not(&unsent, OfWhat::Server),
        [
            (Place::Mod, "SHORT~1.jar", NotSent::BadName),
            (Place::Mod, "Taken.jar", NotSent::NameTaken),
            (Place::Mod, "only.jar", NotSent::PackGone),
            (Place::Shader, "shine.zip", NotSent::PackGone),
        ]
    );
    let [(Place::Mod, _, NotSent::Gone)] = why_not(&unsent, OfWhat::Modpack)[..] else {
        panic!("{unsent:?}");
    };
}

#[tokio::test]
async fn a_file_that_modrinth_has_no_more_is_told_only_where_that_is_clear() {
    let [listed, own] = ["listed", "own"].map(jar);
    let known = [of(&listed, "listed", "client_and_server")];
    let world = World::knowing(ServerKind::Fabric, &known).await;
    world.put("mods/listed.jar", &listed);
    world.put("mods/own.jar", &own);
    // As the app is started again, which looks anew.
    let look = async || {
        let contents = world.again();
        let _ = contents.look_for_updates(ID).await;
        let (pack, unsent) = contents.for_friends_told(ID).await.unwrap();
        assert_eq!(names(&pack), ["listed.jar", "own.jar"]);
        assert_eq!((pack.list, pack.left_out), (1, 0));
        unsent
    };
    assert_eq!(look().await, []);
    let before = world.modrinth.received_requests().await.unwrap().len();

    // Modrinth knows it no more, and it is there under its address all the same,
    // or nobody can say.
    let forgets = Mock::given(method("POST")).and(path("/v2/version_files"));
    let forgets = forgets.respond_with(ResponseTemplate::new(200).set_body_json(json!({})));
    forgets.with_priority(1).mount(&world.modrinth).await;
    let at = "/data/listed/versions/listedv1/listed.jar";
    for (status, is_lost) in [(200, false), (503, false), (404, true), (410, true)] {
        let answers = Mock::given(method("HEAD")).and(path(at));
        let answers = answers.respond_with(ResponseTemplate::new(status));
        let _answers = answers.mount_as_scoped(&world.modrinth).await;
        let unsent = look().await;
        let lost = [(Place::Mod, "listed.jar", NotSent::LeftModrinth)];
        let lost = if is_lost { &lost[..] } else { &[] };
        assert_eq!(why_not(&unsent, OfWhat::Server), lost, "{status}");
    }
    // Modrinth is not asked about what only this PC has.
    let asked = world.modrinth.received_requests().await.unwrap();
    let own = Hash(sha512(&own)).hex();
    for request in &asked[before..] {
        assert!(!String::from_utf8_lossy(&request.body).contains(&own));
    }

    // Friends do not see the server: nothing is asked for them.
    world.friends.show(ID, false).unwrap();
    let before = asked.len();
    look().await;
    let asked = world.modrinth.received_requests().await.unwrap();
    let mut asked = asked[before..].iter();
    assert!(asked.all(|request| request.url.path() != "/v2/version_files"));
}

/// A mod of the friends' own from Modrinth, with a file at this address.
fn own_at(url: String) -> Own {
    let Own::Modrinth { title, mut version } = found("menu", "Menu") else {
        unreachable!();
    };
    version.files[0].url = url;
    Own::Modrinth { title, version }
}

#[tokio::test]
async fn what_is_known_of_an_address_is_not_said_of_another() {
    let world = World::new(ServerKind::Fabric).await;
    let put = |version: &str| {
        let url = format!("https://cdn.modrinth.com/data/menu/versions/{version}/menu.jar");
        world.friends.put_over(ID, Place::Mod, own_at(url)).unwrap()
    };
    put("old");
    // Nothing is there.
    let _ = world.contents.look_for_updates(ID).await;
    let unsent = world.contents.for_friends_told(ID).await.unwrap().1;
    assert_eq!(
        why_not(&unsent, OfWhat::Own),
        [(Place::Mod, "menu-2.jar", NotSent::LeftModrinth)]
    );
    put("new");
    let unsent = world.contents.for_friends_told(ID).await.unwrap().1;
    assert_eq!(unsent, []);
}

#[tokio::test]
async fn one_look_at_a_time_and_one_answer_says_nothing_of_the_others() {
    let jars = ["one", "two", "three", "four"].map(jar);
    let known = ["one", "two", "three", "four"];
    let known: Vec<_> = known
        .iter()
        .zip(&jars)
        .map(|(id, jar)| of(jar, id, "client_and_server"))
        .collect();
    let world = World::knowing(ServerKind::Fabric, &known).await;
    for (listed, jar) in known.iter().zip(&jars) {
        world.put(&format!("mods/{}.jar", listed.project), jar);
    }
    world.pack().await;
    let forgets = Mock::given(method("POST")).and(path("/v2/version_files"));
    let forgets = forgets.respond_with(ResponseTemplate::new(200).set_body_json(json!({})));
    forgets.with_priority(1).mount(&world.modrinth).await;
    // All but one are gone, and of that nobody can say.
    let odd = Mock::given(method("HEAD")).and(path("/data/two/versions/twov1/two.jar"));
    let odd = odd.respond_with(ResponseTemplate::new(403));
    odd.mount(&world.modrinth).await;

    let contents = world.again();
    let look = || contents.look_for_updates(ID);
    let _ = tokio::join!(look(), look());

    let (_, unsent) = contents.for_friends_told(ID).await.unwrap();
    let mut lost: Vec<&str> = unsent.iter().map(|one| one.name.as_str()).collect();
    lost.sort_unstable();
    assert_eq!(lost, ["four.jar", "one.jar", "three.jar"]);
    let asked = world.modrinth.received_requests().await.unwrap();
    let heads = asked.iter().filter(|one| one.method.as_str() == "HEAD");
    assert_eq!(heads.count(), 4, "the second look had nothing left to ask");
}

#[tokio::test]
async fn a_slow_look_at_an_older_list_does_not_undo_a_newer_one() {
    let world = World::new(ServerKind::Fabric).await;
    let put = |version: &str| {
        let url = format!("https://cdn.modrinth.com/data/menu/versions/{version}/menu.jar");
        world.friends.put_over(ID, Place::Mod, own_at(url)).unwrap()
    };
    put("old");
    let slow = Mock::given(method("HEAD")).and(path("/data/menu/versions/old/menu.jar"));
    let slow = slow.respond_with(ResponseTemplate::new(404).set_delay(Duration::from_secs(2)));
    slow.mount(&world.modrinth).await;
    let is_asked = async || {
        let asked = world.modrinth.received_requests().await.unwrap();
        asked.iter().any(|one| one.method.as_str() == "HEAD")
    };
    let newer = async {
        while !is_asked().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        put("new");
        let _ = world.contents.look_for_updates(ID).await;
    };
    let _ = tokio::join!(world.contents.look_for_updates(ID), newer);

    let unsent = world.contents.for_friends_told(ID).await.unwrap().1;
    assert_eq!(
        why_not(&unsent, OfWhat::Own),
        [(Place::Mod, "menu-2.jar", NotSent::LeftModrinth)]
    );
}

/// Who has the pack already gets nothing of it any more but its mods.
#[tokio::test]
async fn what_the_list_has_no_room_for_is_lacking_unless_it_is_a_mod_of_the_pack() {
    let world = World::new(ServerKind::Fabric).await;
    let look = zipped(&[("pack.mcmeta", "{}")]);
    // Longer than what the short mods below leave of the room.
    let name = format!("{}.zip", "z".repeat(120));
    world.add(Place::ResourcePack, &name, &look);
    let long = (0..3000).map(|at| for_players(at, 1500, false));
    let short = (3000..3040).map(|at| for_players(at, 1, false));
    let mut files: Vec<Value> = long.chain(short).collect();
    files.push(json!({
        "at": format!("resourcepacks/{name}"),
        "url": "https://cdn.modrinth.com/data/look/versions/v/look.zip",
        "sha512": hex(&look), "size": look.len(), "optional": false,
    }));
    note_players(&world, files);

    let (pack, unsent) = world.contents.for_friends_told(ID).await.unwrap();

    assert!(pack.files.len() < 3000);
    assert_eq!((pack.left_out, pack.needed_out), (1, 1));
    assert_eq!(
        why_not(&unsent, OfWhat::Own),
        [(Place::ResourcePack, name.as_str(), NotSent::TooLarge)]
    );
    // Of the mods, which the pack brings, nothing is said.
    assert_eq!(why_not(&unsent, OfWhat::Server), []);
}

/// The same bytes can be there under more than one address, and each goes for itself.
#[tokio::test]
async fn each_address_of_one_file_has_its_own_verdict() {
    for is_gone in [Place::ResourcePack, Place::Shader] {
        let world = World::new(ServerKind::Fabric).await;
        for place in [Place::ResourcePack, Place::Shader] {
            let url =
                |place| format!("https://cdn.modrinth.com/data/menu/versions/{place:?}/a.zip");
            let Own::Modrinth { title, mut version } = own_at(url(place)) else {
                unreachable!();
            };
            version.files[0].name = "a.zip".to_string();
            let own = Own::Modrinth { title, version };
            world.friends.put_over(ID, place, own).unwrap();
            if place != is_gone {
                let at = format!("/data/menu/versions/{place:?}/a.zip");
                let there = Mock::given(method("HEAD")).and(path(at));
                let there = there.respond_with(ResponseTemplate::new(200));
                there.mount(&world.modrinth).await;
            }
        }
        let _ = world.contents.look_for_updates(ID).await;
        let unsent = world.contents.for_friends_told(ID).await.unwrap().1;
        assert_eq!(
            why_not(&unsent, OfWhat::Own),
            [(is_gone, "a.zip", NotSent::LeftModrinth)]
        );
    }
}

/// The names that a look finds gone, and how many addresses it asked, where these of
/// `all` mods do not answer in time.
async fn looked_with_slow(all: usize, slow: usize) -> (Vec<String>, usize) {
    let ids: Vec<String> = (0..all).map(|at| format!("mod{at}")).collect();
    let jars: Vec<_> = ids.iter().map(|id| jar(id)).collect();
    let known: Vec<_> = ids
        .iter()
        .zip(&jars)
        .map(|(id, jar)| of(jar, id, "client_and_server"))
        .collect();
    let world = World::knowing(ServerKind::Fabric, &known).await;
    for (id, jar) in ids.iter().zip(&jars) {
        world.put(&format!("mods/{id}.jar"), jar);
    }
    world.pack().await;
    let forgets = Mock::given(method("POST")).and(path("/v2/version_files"));
    let forgets = forgets.respond_with(ResponseTemplate::new(200).set_body_json(json!({})));
    forgets.with_priority(1).mount(&world.modrinth).await;
    for id in &ids[..slow] {
        let late = Mock::given(method("HEAD"));
        let late = late.and(path(format!("/data/{id}/versions/{id}v1/{id}.jar")));
        let late = late.respond_with(ResponseTemplate::new(404).set_delay(Duration::from_secs(12)));
        late.mount(&world.modrinth).await;
    }
    let contents = world.again();
    let _ = contents.look_for_updates(ID).await;
    let (_, unsent) = contents.for_friends_told(ID).await.unwrap();
    let mut lost: Vec<String> = unsent.into_iter().map(|one| one.name).collect();
    lost.sort_unstable();
    let asked = world.modrinth.received_requests().await.unwrap();
    let heads = asked.iter().filter(|one| one.method.as_str() == "HEAD");
    (lost, heads.count())
}

#[tokio::test]
async fn an_address_that_does_not_answer_does_not_end_the_look() {
    let (lost, asked) = looked_with_slow(6, 2).await;
    assert_eq!(lost, ["mod2.jar", "mod3.jar", "mod4.jar", "mod5.jar"]);
    assert_eq!(asked, 6);
}

#[tokio::test]
async fn three_addresses_in_a_row_that_do_not_answer_end_the_look() {
    let (lost, asked) = looked_with_slow(5, 5).await;
    assert_eq!((lost.len(), asked), (0, 3));
}
