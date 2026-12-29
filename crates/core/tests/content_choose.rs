//! Which versions are chosen to be put into a server, and what comes along, with
//! a Modrinth that runs on this computer.

use std::collections::HashMap;
use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mcsm_core::content::choose::{Choice, Clash, best};
use mcsm_core::content::modrinth::{Channel, Modrinth, Version};
use mcsm_core::content::{Contents, ItemId, Kind};
use mcsm_core::http::{Fetch, Http};
use mcsm_core::model::{ArclightLoader, JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::store::Store;
use mcsm_core::{Error, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use tempfile::TempDir;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

const ID: &str = "a";

struct World {
    server: PathBuf,
    /// Where the app keeps what waits.
    state: PathBuf,
    contents: Arc<Contents>,
    _dir: TempDir,
}

impl World {
    /// A listed server of this kind with an empty folder, whose `Contents` asks
    /// through `modrinth`.
    fn with(kind: ServerKind, modrinth: impl FnOnce(Arc<Http>) -> Modrinth) -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let store = Arc::new(Store::open(&paths).unwrap());
        let server = dir.path().join("server");
        store.add(&server, &config(kind)).unwrap();
        let http = Arc::new(Http::new(&paths).unwrap());
        let contents = Contents::new(&paths, store, http.clone(), modrinth(http));
        World {
            server,
            state: paths.state.clone(),
            contents,
            _dir: dir,
        }
    }

    fn new(kind: ServerKind, shop: &MockServer) -> World {
        let base = format!("{}/v2", shop.uri());
        World::with(kind, |http| Modrinth::at(http, base))
    }

    fn put(&self, path: &str, bytes: &[u8]) {
        let file = self.server.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
    }

    async fn choose(&self, kind: Kind, project: &str) -> Choice {
        let chosen = self.contents.choose(ID, kind, project, None).await;
        chosen.unwrap()
    }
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

/// The bytes of a file that stands for this version.
fn jar(id: &str) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.yml", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(format!("name: {id}\nversion: 1\n").as_bytes())
        .unwrap();
    zip.finish().unwrap().into_inner()
}

fn hex(bytes: &[u8]) -> String {
    let digest = Sha512::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A version as Modrinth gives it, of a plugin. Later `day`s are published
/// later.
fn version(project: &str, id: &str, channel: &str, day: u8) -> Value {
    json!({
        "id": id,
        "project_id": project,
        "version_number": id,
        "version_type": channel,
        "date_published": format!("2026-12-{day:02}T12:00:00Z"),
        "game_versions": ["1.21.1"],
        "loaders": ["paper"],
        "environment": "server_only",
        "dependencies": [],
        "files": [{
            "filename": format!("{id}.jar"),
            "url": format!("https://cdn.modrinth.com/data/{project}/versions/{id}/{id}.jar"),
            "hashes": { "sha512": hex(&jar(id)) },
            "size": 1,
            "primary": true
        }]
    })
}

fn with(mut version: Value, field: &str, value: Value) -> Value {
    version[field] = value;
    version
}

fn on(how: &str, project: impl Into<Value>, version: impl Into<Value>) -> Value {
    json!({
        "project_id": project.into(),
        "version_id": version.into(),
        "dependency_type": how
    })
}

fn needs(of: Value, projects: &[&str]) -> Value {
    let all = projects
        .iter()
        .map(|project| on("required", *project, Value::Null));
    with(of, "dependencies", all.collect())
}

/// What a Modrinth of a test knows. The title of a project is its id in
/// capitals, and it is listed if it has a version.
#[derive(Default)]
struct Shop {
    versions: Vec<Value>,
    /// What is told as the newest of the project of the file of this version.
    newest: Vec<(&'static str, Value)>,
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn list(request: &Request, name: &str) -> Option<Vec<String>> {
    let mut pairs = request.url.query_pairs();
    let value = pairs.find(|(key, _)| key == name)?.1;
    Some(serde_json::from_str(&value).unwrap())
}

/// Whether the version is to be given to who asks for one of `wanted`. One that
/// names none is given as well, as a Modrinth that is wrong might.
fn shares(version: &Value, field: &str, wanted: Option<&[String]>) -> bool {
    let has = version[field].as_array().unwrap();
    wanted.is_none_or(|wanted| {
        has.is_empty() || has.iter().any(|one| wanted.iter().any(|w| w == text(one)))
    })
}

async fn modrinth(shop: Shop) -> MockServer {
    let server = MockServer::start().await;
    let files: HashMap<String, Value> = shop
        .versions
        .iter()
        .map(|version| (hex(&jar(text(&version["id"]))), version.clone()))
        .collect();
    let newest: HashMap<String, Value> = shop
        .newest
        .into_iter()
        .map(|(of, version)| (hex(&jar(of)), version))
        .collect();
    for (at, known) in [
        ("/v2/version_files", files),
        ("/v2/version_files/update", newest),
    ] {
        Mock::given(method("POST"))
            .and(path(at))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let asked = body["hashes"].as_array().unwrap().iter();
                let found = asked.filter_map(|hash| {
                    Some((text(hash).to_string(), known.get(text(hash))?.clone()))
                });
                ResponseTemplate::new(200).set_body_json(Value::Object(found.collect()))
            })
            .mount(&server)
            .await;
    }

    let listed: Vec<String> = shop
        .versions
        .iter()
        .map(|version| text(&version["project_id"]).to_string())
        .collect();
    Mock::given(method("GET"))
        .and(path("/v2/projects"))
        .respond_with(move |request: &Request| {
            let projects: Vec<Value> = list(request, "ids")
                .unwrap()
                .into_iter()
                // Modrinth takes a slug for an id here.
                .map(|asked| asked.trim_end_matches("-slug").to_string())
                .filter(|id| listed.contains(id))
                .map(|id| {
                    json!({
                        "id": id,
                        "slug": format!("{id}-slug"),
                        "title": id.to_uppercase(),
                        "icon_url": null,
                        "categories": [],
                    })
                })
                .collect();
            ResponseTemplate::new(200).set_body_json(projects)
        })
        .mount(&server)
        .await;

    let versions = shop.versions;
    Mock::given(method("GET"))
        .and(path_regex("^/v2/project/[^/]+/version$"))
        .respond_with(move |request: &Request| {
            let project = request.url.path_segments().unwrap().nth(2).unwrap();
            let (loaders, games) = (list(request, "loaders"), list(request, "game_versions"));
            let fitting: Vec<&Value> = versions
                .iter()
                .filter(|version| text(&version["project_id"]) == project)
                .filter(|version| shares(version, "loaders", loaders.as_deref()))
                .filter(|version| shares(version, "game_versions", games.as_deref()))
                .collect();
            ResponseTemplate::new(200).set_body_json(fitting)
        })
        .mount(&server)
        .await;
    server
}

/// How often the versions of the project were asked for.
async fn asked(server: &MockServer, project: &str) -> usize {
    let at = format!("/v2/project/{project}/version");
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .filter(|request| request.url.path() == at)
        .count()
}

fn ids(choice: &Choice) -> Vec<&str> {
    let puts = choice.puts.iter();
    puts.map(|put| put.version.id.as_str()).collect()
}

fn turned_on(choice: &Choice) -> Vec<&str> {
    choice.on.iter().map(ItemId::as_str).collect()
}

fn clash(new: &str, has: &str) -> Clash {
    Clash {
        new: new.to_string(),
        has: has.to_string(),
    }
}

/// The screens ask from other threads.
fn sends<T: Send>(asked: T) -> T {
    asked
}

/// The id of the item that is the file at `path`.
async fn item(world: &World, kind: Kind, path: &str) -> ItemId {
    let items = world.contents.list(ID, kind).await.unwrap();
    let found = items.into_iter().find(|item| item.at.as_str() == path);
    found.unwrap().at
}

fn parsed(id: &str, channel: Channel, day: u64) -> Version {
    Version {
        id: id.to_string(),
        project: "p".to_string(),
        number: id.to_string(),
        channel,
        published: std::time::UNIX_EPOCH + Duration::from_secs(day * 86_400),
        games: Vec::new(),
        loaders: Vec::new(),
        environment: None,
        needs: Vec::new(),
        files: Vec::new(),
    }
}

#[tokio::test]
async fn the_newest_release_that_fits_is_chosen_and_a_beta_only_without_one() {
    use Channel::{Alpha, Beta, Release};
    let all = [
        parsed("alpha", Alpha, 9),
        parsed("old", Release, 1),
        parsed("beta", Beta, 5),
        parsed("new", Release, 3),
    ];
    let chosen = |versions: &[Version], betas| best(versions, betas).map(|v| v.id.clone());
    assert_eq!(chosen(&all, false).as_deref(), Some("new"));
    assert_eq!(chosen(&all, true).as_deref(), Some("beta"));
    let no_release = [parsed("alpha", Alpha, 9), parsed("beta", Beta, 5)];
    assert_eq!(chosen(&no_release, false).as_deref(), Some("beta"));
    assert_eq!(chosen(&no_release[..1], false).as_deref(), Some("alpha"));
    assert_eq!(chosen(&[], false), None);
    // Of two of one second the release, however they are listed.
    let at_once = [parsed("release", Release, 5), parsed("beta", Beta, 5)];
    assert_eq!(chosen(&at_once, true).as_deref(), Some("release"));

    let elsewhere = with(
        version("a", "a9", "release", 9),
        "game_versions",
        json!(["1.20.1"]),
    );
    let for_players = with(
        version("a", "a8", "release", 8),
        "environment",
        json!("client_only"),
    );
    let shop = modrinth(Shop {
        versions: vec![
            version("a", "a1", "release", 1),
            version("a", "a2", "release", 2),
            version("a", "a3", "beta", 3),
            elsewhere,
            for_players,
            version("b", "b1", "beta", 1),
            version("b", "b2", "alpha", 2),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);

    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!(ids(&choice), ["a2"]);
    let put = &choice.puts[0];
    assert_eq!(
        (put.kind, put.title.as_str(), put.slug.as_str(), &put.over),
        (Kind::Plugin, "A", "a-slug", &None)
    );
    assert!(choice.along.is_empty() && choice.missing.is_empty());
    assert_eq!(ids(&world.choose(Kind::Plugin, "b").await), ["b1"]);

    // One that was picked is taken, beta or not, and one that does not fit not.
    let picked = sends(world.contents.choose(ID, Kind::Plugin, "a", Some("a3")));
    assert_eq!(ids(&picked.await.unwrap()), ["a3"]);
    let unfit = world.contents.choose(ID, Kind::Plugin, "a", Some("a9"));
    let unfit = unfit.await.unwrap();
    assert!(unfit.puts.is_empty());
    assert_eq!(unfit.missing, ["A"]);
}

#[tokio::test]
async fn what_is_needed_comes_along_once_also_in_a_circle() {
    let shop = modrinth(Shop {
        versions: vec![
            needs(version("a", "a1", "release", 1), &["b", "c"]),
            needs(version("b", "b1", "release", 1), &["c", "a"]),
            needs(version("c", "c1", "release", 1), &["a", "c"]),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);

    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!(ids(&choice), ["a1", "b1", "c1"]);
    assert_eq!(choice.along, ["B", "C"]);
    assert!(choice.missing.is_empty() && choice.clashes.is_empty());
    for project in ["a", "b", "c"] {
        assert_eq!(asked(&shop, project).await, 1, "{project}");
    }
}

#[tokio::test]
async fn a_needed_version_is_taken_if_it_fits_and_the_best_one_if_not() {
    let root = with(
        version("a", "a1", "release", 1),
        "dependencies",
        json!([
            on("required", "b", "b1"),
            on("required", "c", "c0"),
            on("optional", "d", Value::Null),
            on("embedded", "d", Value::Null),
        ]),
    );
    let old_game = with(
        version("c", "c0", "release", 9),
        "game_versions",
        json!(["1.20.1"]),
    );
    let shop = modrinth(Shop {
        versions: vec![
            root,
            version("b", "b1", "beta", 1),
            version("b", "b2", "release", 2),
            old_game,
            version("c", "c1", "release", 1),
            version("d", "d1", "release", 1),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);

    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!(ids(&choice), ["a1", "b1", "c1"]);
}

#[tokio::test]
async fn what_is_there_already_is_not_put_again() {
    let shop = modrinth(Shop {
        versions: vec![
            needs(version("a", "a1", "release", 1), &["b", "c"]),
            version("a", "a2", "beta", 2),
            version("b", "b1", "release", 1),
            version("c", "c1", "release", 1),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/b.jar", &jar("b1"));
    world.put("plugins/c.jar.disabled", &jar("c1"));

    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!(ids(&choice), ["a1"]);
    assert_eq!(turned_on(&choice), ["plugins/c.jar"]);
    assert_eq!(choice.along, ["C"]);
    assert!(choice.missing.is_empty());
    assert_eq!(asked(&shop, "b").await + asked(&shop, "c").await, 0);

    // What is there is not put again for being asked for, also by its slug.
    for project in ["b", "b-slug"] {
        assert!(world.choose(Kind::Plugin, project).await.puts.is_empty());
    }
    // Another version of it takes its place.
    world.put("plugins/a.jar", &jar("a1"));
    let other = world.contents.choose(ID, Kind::Plugin, "a", Some("a2"));
    let other = other.await.unwrap();
    assert_eq!(ids(&other), ["a2"]);
    assert_eq!(
        other.puts[0].over.as_ref().unwrap().as_str(),
        "plugins/a.jar"
    );
    // The one that is there needs no change.
    let same = world.contents.choose(ID, Kind::Plugin, "a", Some("a1"));
    assert!(same.await.unwrap().puts.is_empty());
}

#[tokio::test]
async fn what_does_not_go_together_is_told_from_both_sides() {
    let new = with(
        version("new", "n1", "release", 1),
        "dependencies",
        json!([
            on("incompatible", "mine", Value::Null),
            // Not the version that is there.
            on("incompatible", "other", "o9"),
            on("incompatible", "off", Value::Null),
            on("incompatible", "absent", Value::Null),
        ]),
    );
    let theirs = with(
        version("theirs", "t1", "release", 1),
        "dependencies",
        json!([on("incompatible", "new", Value::Null)]),
    );
    let by_version = with(
        version("strict", "s1", "release", 1),
        "dependencies",
        json!([on("incompatible", Value::Null, "n1")]),
    );
    let both = with(
        version("both", "b1", "release", 1),
        "dependencies",
        json!([on("incompatible", "new", "n1")]),
    );
    let shop = modrinth(Shop {
        versions: vec![
            new,
            version("mine", "m1", "release", 1),
            version("mine", "m2", "release", 2),
            theirs,
            by_version,
            both,
            version("other", "o1", "release", 1),
            version("off", "f1", "release", 1),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    // Two files of one mod make one line.
    for id in ["m1", "m2", "t1", "s1", "b1", "o1"] {
        world.put(&format!("plugins/{id}.jar"), &jar(id));
    }
    // One that is off stands in nobody's way.
    world.put("plugins/f1.jar.disabled", &jar("f1"));

    let choice = world.choose(Kind::Plugin, "new").await;
    let mut clashes = choice.clashes.clone();
    clashes.sort_by(|a, b| a.has.cmp(&b.has));
    assert_eq!(
        clashes,
        [
            clash("NEW", "BOTH"),
            clash("NEW", "MINE"),
            clash("NEW", "STRICT"),
            clash("NEW", "THEIRS"),
        ]
    );
    assert_eq!(ids(&choice), ["n1"]);
}

#[tokio::test]
async fn two_that_are_chosen_and_do_not_go_together_are_told_once() {
    let needed = with(
        version("b", "b1", "release", 1),
        "dependencies",
        json!([on("incompatible", "a", Value::Null)]),
    );
    let root = with(
        version("a", "a1", "release", 1),
        "dependencies",
        json!([
            on("required", "b", Value::Null),
            on("incompatible", "b", Value::Null),
        ]),
    );
    let shop = modrinth(Shop {
        versions: vec![root, needed],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);

    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!(choice.clashes, [clash("A", "B")]);
}

#[tokio::test]
async fn what_is_needed_but_has_nothing_that_fits_is_told() {
    let root = with(
        version("a", "a1", "release", 1),
        "dependencies",
        json!([
            on("required", "old", Value::Null),
            on("required", "players", Value::Null),
            // Nothing Modrinth lists any more.
            on("required", "gone", Value::Null),
            // Only a file name is told of such a one.
            { "project_id": null, "version_id": null, "file_name": "x.jar",
              "dependency_type": "required" },
        ]),
    );
    let shop = modrinth(Shop {
        versions: vec![
            root,
            with(
                version("old", "o1", "release", 1),
                "game_versions",
                json!(["1.20.1"]),
            ),
            with(
                version("players", "p1", "release", 1),
                "environment",
                json!("client_only"),
            ),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);

    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!(ids(&choice), ["a1"]);
    let mut missing = choice.missing;
    missing.sort();
    // Those without a name are counted by an empty one each.
    assert_eq!(missing, ["", "", "OLD", "PLAYERS"]);
}

#[tokio::test]
async fn a_need_of_another_kind_goes_to_its_own_kind() {
    let root = with(
        needs(version("a", "a1", "release", 1), &["data", "both"]),
        "loaders",
        json!(["fabric"]),
    );
    let pack = |project: &str, id: &str| {
        with(
            version(project, id, "release", 1),
            "loaders",
            json!(["datapack"]),
        )
    };
    let as_mod = with(
        version("both", "m1", "release", 1),
        "loaders",
        json!(["fabric"]),
    );
    let shop = modrinth(Shop {
        versions: vec![root, pack("data", "d1"), pack("both", "p1"), as_mod],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Fabric, &shop);
    // The pack of it is there, but it is a mod that is needed.
    world.put("world/datapacks/both.zip", &jar("p1"));

    let choice = world.choose(Kind::Mod, "a").await;
    let puts: Vec<(&str, Kind)> = choice
        .puts
        .iter()
        .map(|put| (put.version.id.as_str(), put.kind))
        .collect();
    assert_eq!(
        puts,
        [("a1", Kind::Mod), ("d1", Kind::DataPack), ("m1", Kind::Mod)]
    );
    // One that is there as the kind it is of is not put again.
    world.put("world/datapacks/data.zip", &jar("d1"));
    let choice = world.choose(Kind::Mod, "a").await;
    assert_eq!(ids(&choice), ["a1", "m1"]);
}

#[tokio::test]
async fn what_is_needed_is_followed_only_so_deep() {
    let versions = (0..30).map(|n| {
        let of = version(&format!("p{n}"), &format!("v{n}"), "release", 1);
        needs(of, &[&format!("p{}", n + 1)])
    });
    let shop = modrinth(Shop {
        versions: versions.collect(),
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);

    let choice = world.choose(Kind::Plugin, "p0").await;
    assert_eq!(choice.puts.len(), 21);
    assert_eq!(choice.missing, ["P21"]);
    assert_eq!(asked(&shop, "p21").await, 0);
}

#[tokio::test]
async fn no_more_than_a_hundred_come_in_at_once() {
    let many: Vec<String> = (0..150).map(|n| format!("p{n}")).collect();
    let names: Vec<&str> = many.iter().map(String::as_str).collect();
    let mut versions = vec![needs(version("a", "a1", "release", 1), &names)];
    versions.extend(
        names
            .iter()
            .map(|name| version(name, &format!("v-{name}"), "release", 1)),
    );
    let shop = modrinth(Shop {
        versions,
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);

    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!(choice.puts.len(), 100);
    assert_eq!(choice.missing.len(), 51);
    assert_eq!(choice.missing[0], "P99");
}

#[tokio::test]
async fn an_update_brings_what_it_newly_needs() {
    let newer = needs(version("a", "a2", "release", 5), &["b", "c"]);
    let shop = modrinth(Shop {
        versions: vec![
            version("a", "a1", "release", 1),
            newer.clone(),
            version("b", "b1", "release", 1),
            version("c", "c1", "release", 1),
            version("d", "d1", "release", 1),
        ],
        newest: vec![("a1", newer), ("d1", version("d", "d1", "release", 1))],
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/a.jar", &jar("a1"));
    world.put("plugins/c.jar", &jar("c1"));
    world.put("plugins/d.jar", &jar("d1"));
    let a = item(&world, Kind::Plugin, "plugins/a.jar").await;
    let d = item(&world, Kind::Plugin, "plugins/d.jar").await;

    let all = [a.clone(), d, a.clone()];
    let choice = sends(world.contents.choose_updates(ID, &all));
    let choice = choice.await.unwrap();
    assert_eq!(ids(&choice), ["a2", "b1"]);
    assert_eq!(choice.puts[0].over, Some(a));
    assert_eq!(choice.puts[0].title, "A");
    assert_eq!(choice.puts[1].over, None);
    assert_eq!(choice.along, ["B"]);
}

#[tokio::test]
async fn an_update_that_cannot_be_used_is_not_offered() {
    let for_players = with(
        version("a", "a2", "release", 5),
        "environment",
        json!("client_only"),
    );
    let shop = modrinth(Shop {
        versions: vec![
            version("a", "a1", "release", 1),
            version("b", "b1", "release", 1),
            version("c", "c1", "release", 1),
            version("d", "d2", "release", 2),
            version("e", "e1", "release", 1),
            version("f", "f1", "release", 1),
            version("g", "g1", "release", 1),
        ],
        newest: vec![
            ("a1", for_players),
            // Published before what is there.
            ("d2", version("d", "d1", "release", 1)),
            // A beta for a release that fits.
            ("e1", version("e", "e2", "beta", 5)),
            // Naming no game, and no loader.
            (
                "f1",
                with(version("f", "f2", "release", 5), "game_versions", json!([])),
            ),
            (
                "g1",
                with(version("g", "g2", "release", 5), "loaders", json!([])),
            ),
            // Of another project than the file is.
            ("b1", version("z", "z9", "release", 5)),
            // For another game than the server's.
            (
                "c1",
                with(
                    version("c", "c2", "release", 5),
                    "game_versions",
                    json!(["1.20.1"]),
                ),
            ),
        ],
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    for id in ["a1", "b1", "c1", "d2", "e1", "f1", "g1"] {
        world.put(&format!("plugins/{id}.jar"), &jar(id));
    }
    world.contents.look_for_updates(ID).await.unwrap();

    let items = world.contents.list(ID, Kind::Plugin).await.unwrap();
    assert!(items.iter().all(|item| item.newer.is_none()), "{items:?}");
    let all: Vec<ItemId> = items.into_iter().map(|item| item.at).collect();
    let choice = world.contents.choose_updates(ID, &all).await.unwrap();
    assert!(choice.puts.is_empty());
}

#[tokio::test]
async fn an_update_that_was_not_answered_is_an_error() {
    let shop = modrinth(Shop {
        versions: vec![version("a", "a1", "release", 1)],
        newest: vec![("a1", json!({ "nothing": "a version has" }))],
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/a.jar", &jar("a1"));
    let a = item(&world, Kind::Plugin, "plugins/a.jar").await;

    let asked = [a];
    let chosen = world.contents.choose_updates(ID, &asked).await;
    assert!(matches!(chosen, Err(Error::BadAnswer { .. })), "{chosen:?}");
    // Nothing is asked again for a while, and that is no answer either.
    let chosen = world.contents.choose_updates(ID, &asked).await;
    assert!(matches!(chosen, Err(Error::BadAnswer { .. })), "{chosen:?}");
}

#[tokio::test]
async fn the_versions_of_an_item_are_those_that_fit_the_newest_first() {
    let shop = modrinth(Shop {
        versions: vec![
            version("a", "a1", "release", 1),
            version("a", "a3", "beta", 3),
            version("a", "a2", "release", 2),
            with(
                version("a", "a4", "release", 4),
                "environment",
                json!("client_only"),
            ),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/a.jar", &jar("a1"));
    world.put("plugins/own.jar", &jar("unknown"));
    world.contents.recognise(ID).await.unwrap();

    let a = item(&world, Kind::Plugin, "plugins/a.jar").await;
    let versions = sends(world.contents.versions(ID, &a));
    let versions = versions.await.unwrap();
    let listed: Vec<&str> = versions.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(listed, ["a3", "a2", "a1"]);
    let own = item(&world, Kind::Plugin, "plugins/own.jar").await;
    assert!(world.contents.versions(ID, &own).await.unwrap().is_empty());
}

/// A Modrinth that takes fourteen seconds over every list of versions, each
/// project needing the next.
struct Slow;

#[async_trait]
impl Fetch for Slow {
    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        let answer = if let Some((_, rest)) = url.split_once("/project/p") {
            tokio::time::sleep(Duration::from_secs(14)).await;
            let n: u32 = rest.split('/').next().unwrap().parse().unwrap();
            let of = version(&format!("p{n}"), &format!("v{n}"), "release", 1);
            json!([needs(of, &[&format!("p{}", n + 1)])])
        } else {
            let asked = url.split("%22").nth(1).unwrap();
            json!([{ "id": asked, "slug": asked, "title": asked, "categories": [] }])
        };
        Ok(answer.to_string().into_bytes())
    }

    async fn post_json(&self, _: &str, _: &Value) -> Result<Vec<u8>> {
        Ok(b"{}".to_vec())
    }
}

#[tokio::test(start_paused = true)]
async fn the_whole_choosing_is_given_up_after_a_minute() {
    let world = World::with(ServerKind::Paper, |_| Modrinth::new(Arc::new(Slow)));

    let started = tokio::time::Instant::now();
    let chosen = world.contents.choose(ID, Kind::Plugin, "p0", None).await;
    assert!(matches!(chosen, Err(Error::Offline)), "{chosen:?}");
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(60), "{waited:?}");
    assert!(waited < Duration::from_secs(61), "{waited:?}");
}

/// Answers every question at `at` with what cannot be used.
async fn garble(shop: &MockServer, at: &str) {
    shop.reset().await;
    Mock::given(path(at))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!("nothing")))
        .mount(shop)
        .await;
}

#[tokio::test]
async fn an_old_answer_does_not_stand_for_one_that_cannot_be_used() {
    let newer = version("a", "a2", "release", 5);
    let shop = modrinth(Shop {
        versions: vec![version("a", "a1", "release", 1), newer.clone()],
        newest: vec![("a1", newer)],
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/a.jar", &jar("a1"));
    world.contents.look_for_updates(ID).await.unwrap();
    let a = item(&world, Kind::Plugin, "plugins/a.jar").await;

    garble(&shop, "/v2/version_files/update").await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(6 * 60)).await;
    tokio::time::resume();
    let chosen = world.contents.choose_updates(ID, &[a]).await;
    assert!(matches!(chosen, Err(Error::BadAnswer { .. })), "{chosen:?}");
}

#[tokio::test]
async fn a_file_that_cannot_be_recognised_is_one_of_ones_own_but_has_no_update() {
    let shop = modrinth(Shop {
        versions: vec![version("b", "b1", "release", 1)],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/a.jar", &jar("a1"));
    let a = item(&world, Kind::Plugin, "plugins/a.jar").await;
    Mock::given(path("/v2/version_files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!("nothing")))
        .with_priority(1)
        .mount(&shop)
        .await;

    let asked = [a];
    // Asked for the first time, and then while that waits.
    for _ in 0..2 {
        let chosen = world.contents.choose_updates(ID, &asked).await;
        assert!(matches!(chosen, Err(Error::BadAnswer { .. })), "{chosen:?}");
    }
    assert_eq!(ids(&world.choose(Kind::Plugin, "b").await), ["b1"]);
}

#[tokio::test]
async fn a_version_that_names_no_game_or_no_loader_is_not_taken() {
    let silent = |project: &str, id: &str, field: &str| {
        with(version(project, id, "release", 9), field, json!([]))
    };
    let shop = modrinth(Shop {
        versions: vec![
            needs(version("a", "a1", "release", 1), &["b"]),
            silent("a", "a2", "game_versions"),
            silent("a", "a3", "loaders"),
            silent("b", "b1", "game_versions"),
            silent("b", "b2", "loaders"),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);

    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!(ids(&choice), ["a1"]);
    assert_eq!(choice.missing, ["B"]);
    world.put("plugins/a.jar", &jar("a1"));
    world.contents.recognise(ID).await.unwrap();
    let a = item(&world, Kind::Plugin, "plugins/a.jar").await;
    let versions = world.contents.versions(ID, &a).await.unwrap();
    let listed: Vec<&str> = versions.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(listed, ["a1"]);
}

/// The version as one made for these.
fn made_for(version: Value, loader: &str) -> Value {
    with(version, "loaders", json!([loader]))
}

#[tokio::test]
async fn a_library_with_nothing_for_this_game_yet_is_not_met_by_its_data_pack() {
    let root = made_for(needs(version("a", "a1", "release", 1), &["lib"]), "fabric");
    let as_mod = with(
        made_for(version("lib", "old", "release", 1), "fabric"),
        "game_versions",
        json!(["1.20.1"]),
    );
    let as_pack = made_for(version("lib", "pack", "release", 1), "datapack");
    let shop = modrinth(Shop {
        versions: vec![root, as_mod, as_pack],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Fabric, &shop);

    let choice = world.choose(Kind::Mod, "a").await;
    assert_eq!(ids(&choice), ["a1"]);
    assert_eq!(choice.missing, ["LIB"]);
    // Nor by the pack that is there already.
    world.put("world/datapacks/lib.zip", &jar("pack"));
    let choice = world.choose(Kind::Mod, "a").await;
    assert_eq!(choice.missing, ["LIB"]);
}

#[tokio::test]
async fn mods_and_plugins_do_not_stand_for_one_another() {
    let root = made_for(
        needs(version("a", "a1", "release", 1), &["x", "y"]),
        "forge",
    );
    let shop = modrinth(Shop {
        versions: vec![
            root,
            made_for(version("x", "x1", "release", 1), "spigot"),
            made_for(version("y", "y1", "release", 1), "spigot"),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Arclight, &shop);
    world.put("plugins/x.jar", &jar("x1"));

    let choice = world.choose(Kind::Mod, "a").await;
    assert_eq!(ids(&choice), ["a1"]);
    let mut missing = choice.missing;
    missing.sort();
    assert_eq!(missing, ["X", "Y"]);
}

#[tokio::test]
async fn what_is_met_by_another_kind_is_looked_for_once_and_put_once_of_each_kind() {
    let pack = |of: Value| made_for(of, "datapack");
    let shop = modrinth(Shop {
        versions: vec![
            made_for(needs(version("a", "a1", "release", 1), &["b"]), "fabric"),
            pack(version("a", "a-pack", "release", 1)),
            pack(needs(version("b", "b1", "release", 1), &["a", "c"])),
            pack(needs(version("c", "c1", "release", 1), &["b"])),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Fabric, &shop);

    let choice = world.choose(Kind::Mod, "a").await;
    // The pack of "b" needs the pack of "a", beside the mod of it that needs "b".
    assert_eq!(ids(&choice), ["a1", "b1", "a-pack", "c1"]);
    assert!(choice.missing.is_empty() && choice.clashes.is_empty());
    // As a mod for this game, as a mod for any, and as a data pack.
    assert_eq!(asked(&shop, "b").await, 3);
}

#[tokio::test]
async fn what_is_needed_and_off_is_turned_on_with_all_it_needs() {
    let incompatible = |of: Value, with_what: &str| {
        let need = on("incompatible", with_what, Value::Null);
        with(of, "dependencies", json!([need]))
    };
    let d = incompatible(version("d", "d1", "release", 1), "e");
    let shop = modrinth(Shop {
        versions: vec![
            needs(version("a", "a1", "release", 1), &["b"]),
            needs(version("b", "b1", "release", 1), &["c", "d"]),
            version("c", "c1", "release", 1),
            d,
            version("e", "e1", "release", 1),
            incompatible(version("f", "f1", "release", 1), "b"),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/b.jar.disabled", &jar("b1"));
    world.put("plugins/d.jar.disabled", &jar("d1"));
    world.put("plugins/e.jar", &jar("e1"));
    world.put("plugins/f.jar", &jar("f1"));

    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!(ids(&choice), ["a1", "c1"]);
    assert_eq!(turned_on(&choice), ["plugins/b.jar", "plugins/d.jar"]);
    assert_eq!(choice.along, ["C", "B", "D"]);
    let mut clashes = choice.clashes.clone();
    clashes.sort_by(|a, b| a.new.cmp(&b.new));
    assert_eq!(clashes, [clash("B", "F"), clash("D", "E")]);
}

#[tokio::test]
async fn an_update_of_one_that_is_off_stays_off_unless_something_needs_it() {
    let a2 = with(
        version("a", "a2", "release", 5),
        "dependencies",
        json!([
            on("required", "c", Value::Null),
            on("incompatible", "x", Value::Null),
        ]),
    );
    let b2 = needs(version("b", "b2", "release", 5), &["a"]);
    let shop = modrinth(Shop {
        versions: vec![
            version("a", "a1", "release", 1),
            a2.clone(),
            version("b", "b1", "release", 1),
            b2.clone(),
            version("c", "c1", "release", 1),
            version("x", "x1", "release", 1),
        ],
        newest: vec![("a1", a2), ("b1", b2)],
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/a.jar.disabled", &jar("a1"));
    world.put("plugins/b.jar", &jar("b1"));
    world.put("plugins/c.jar.disabled", &jar("c1"));
    world.put("plugins/x.jar", &jar("x1"));
    let a = item(&world, Kind::Plugin, "plugins/a.jar").await;
    let b = item(&world, Kind::Plugin, "plugins/b.jar").await;

    let alone = world.contents.choose_updates(ID, std::slice::from_ref(&a));
    let alone = alone.await.unwrap();
    assert_eq!(ids(&alone), ["a2"]);
    assert!(alone.on.is_empty(), "{alone:?}");
    assert!(alone.clashes.is_empty(), "{alone:?}");
    // Another version that is picked for it stays off as well.
    let picked = world.contents.choose(ID, Kind::Plugin, "a", Some("a2"));
    assert!(picked.await.unwrap().on.is_empty());

    let both = world.contents.choose_updates(ID, &[a, b]).await.unwrap();
    assert_eq!(ids(&both), ["b2", "a2"]);
    assert_eq!(turned_on(&both), ["plugins/a.jar", "plugins/c.jar"]);
    assert_eq!(both.along, ["A", "C"]);
    assert_eq!(both.clashes, [clash("A", "X")]);
}

/// A Modrinth where one project needs ten, of which the first is slow and the
/// others are refused.
struct Refusing(std::sync::atomic::AtomicUsize);

#[async_trait]
impl Fetch for Refusing {
    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        let answer = if url.contains("/project/a/") {
            let many: Vec<String> = (0..10).map(|n| format!("p{n}")).collect();
            let many: Vec<&str> = many.iter().map(String::as_str).collect();
            json!([needs(version("a", "a1", "release", 1), &many)])
        } else if url.contains("/project/") {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if url.contains("/project/p0/") {
                tokio::time::sleep(Duration::from_secs(14)).await;
                json!([])
            } else {
                return Err(Error::HttpStatus(429));
            }
        } else {
            let names = url.split("%22").skip(1).step_by(2);
            names
                .map(|id| json!({ "id": id, "slug": id, "title": id, "categories": [] }))
                .collect()
        };
        Ok(answer.to_string().into_bytes())
    }

    async fn post_json(&self, _: &str, _: &Value) -> Result<Vec<u8>> {
        Ok(b"{}".to_vec())
    }
}

#[tokio::test(start_paused = true)]
async fn the_first_error_ends_the_asking() {
    let refusing = Arc::new(Refusing(Default::default()));
    let fetch = refusing.clone();
    let world = World::with(ServerKind::Paper, |_| Modrinth::new(fetch));

    let started = tokio::time::Instant::now();
    let chosen = world.contents.choose(ID, Kind::Plugin, "a", None).await;
    assert!(matches!(chosen, Err(Error::TooManyRequests)), "{chosen:?}");
    assert!(started.elapsed() < Duration::from_secs(1));
    let asked = refusing.0.load(std::sync::atomic::Ordering::SeqCst);
    assert!(asked <= 4, "{asked}");
}

#[tokio::test]
async fn what_is_there_as_any_kind_that_may_stand_in_is_not_put_beside_it() {
    let root = made_for(needs(version("a", "a1", "release", 1), &["x"]), "datapack");
    let shop = modrinth(Shop {
        versions: vec![
            root,
            made_for(version("x", "as-mod", "release", 1), "forge"),
            made_for(version("x", "as-plugin", "release", 1), "spigot"),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Arclight, &shop);
    world.put("plugins/x.jar", &jar("as-plugin"));

    let choice = world.choose(Kind::DataPack, "a").await;
    assert_eq!(ids(&choice), ["a1"]);
    assert!(choice.missing.is_empty(), "{choice:?}");
}

/// What updating the items at these paths takes.
async fn updates(world: &World, paths: &[(Kind, &str)]) -> Choice {
    let mut items = Vec::new();
    for &(kind, path) in paths {
        items.push(item(world, kind, path).await);
    }
    world.contents.choose_updates(ID, &items).await.unwrap()
}

#[tokio::test]
async fn a_project_is_put_in_once_of_each_kind_that_is_needed() {
    let forge = |of: Value| made_for(of, "forge");
    let spigot = |of: Value| made_for(of, "spigot");
    let fabric = |of: Value| made_for(of, "fabric");
    let pack = |of: Value| made_for(of, "datapack");
    let v = |project: &str, id: &str| version(project, id, "release", 1);
    let newer = |project: &str, id: &str| version(project, id, "release", 5);

    // A mod and a plugin that each need their own kind of one project.
    let m2 = forge(needs(newer("m", "m2"), &["x"]));
    let p2 = spigot(needs(newer("p", "p2"), &["x"]));
    // No project is in the way of itself.
    let itself = json!([on("incompatible", "x", Value::Null)]);
    let shop = modrinth(Shop {
        versions: vec![
            forge(v("m", "m1")),
            m2.clone(),
            spigot(v("p", "p1")),
            p2.clone(),
            with(forge(v("x", "x-mod")), "dependencies", itself),
            spigot(v("x", "x-plugin")),
        ],
        newest: vec![("m1", m2), ("p1", p2)],
    })
    .await;
    let world = World::new(ServerKind::Arclight, &shop);
    world.put("mods/m.jar", &jar("m1"));
    world.put("plugins/p.jar", &jar("p1"));
    let both = [(Kind::Mod, "mods/m.jar"), (Kind::Plugin, "plugins/p.jar")];
    let choice = updates(&world, &both).await;
    assert_eq!(ids(&choice), ["m2", "p2", "x-mod", "x-plugin"]);
    assert!(choice.missing.is_empty() && choice.clashes.is_empty());

    // A data pack of a project beside a mod that needs it as a mod.
    let m2 = fabric(needs(newer("m", "m2"), &["x"]));
    let x2 = pack(newer("x", "x2"));
    let shop = modrinth(Shop {
        versions: vec![
            fabric(v("m", "m1")),
            m2.clone(),
            pack(v("x", "x1")),
            x2.clone(),
            fabric(v("x", "x-mod")),
        ],
        newest: vec![("m1", m2), ("x1", x2)],
    })
    .await;
    let world = World::new(ServerKind::Fabric, &shop);
    world.put("mods/m.jar", &jar("m1"));
    world.put("world/datapacks/x.zip", &jar("x1"));
    let both = [
        (Kind::Mod, "mods/m.jar"),
        (Kind::DataPack, "world/datapacks/x.zip"),
    ];
    let choice = updates(&world, &both).await;
    assert_eq!(ids(&choice), ["m2", "x2", "x-mod"]);
    assert!(choice.missing.is_empty());

    // A mod that is off and updated, beside a data pack that needs its project:
    // with a data pack of that project, and without one.
    let x2 = fabric(newer("x", "x2"));
    let d2 = pack(needs(newer("d", "d2"), &["x"]));
    for as_pack in [true, false] {
        let mut versions = vec![
            fabric(v("x", "x1")),
            x2.clone(),
            pack(v("d", "d1")),
            d2.clone(),
        ];
        versions.extend(as_pack.then(|| pack(v("x", "x-pack"))));
        let shop = modrinth(Shop {
            versions,
            newest: vec![("x1", x2.clone()), ("d1", d2.clone())],
        })
        .await;
        let world = World::new(ServerKind::Fabric, &shop);
        world.put("mods/x.jar.disabled", &jar("x1"));
        world.put("world/datapacks/d.zip", &jar("d1"));
        let both = [
            (Kind::Mod, "mods/x.jar"),
            (Kind::DataPack, "world/datapacks/d.zip"),
        ];
        let choice = updates(&world, &both).await;
        assert!(choice.missing.is_empty(), "{choice:?}");
        match as_pack {
            true => {
                assert_eq!(ids(&choice), ["d2", "x2", "x-pack"]);
                assert!(choice.on.is_empty(), "{choice:?}");
            }
            false => {
                assert_eq!(ids(&choice), ["d2", "x2"]);
                assert_eq!(turned_on(&choice), ["mods/x.jar"]);
            }
        }
    }
}

#[tokio::test]
async fn of_those_that_stand_in_the_one_that_is_updated_is_turned_on() {
    let d2 = made_for(needs(version("d", "d2", "release", 5), &["x"]), "datapack");
    let newer = made_for(version("x", "plugin2", "release", 5), "spigot");
    let shop = modrinth(Shop {
        versions: vec![
            made_for(version("d", "d1", "release", 1), "datapack"),
            d2.clone(),
            made_for(version("x", "mod1", "release", 1), "forge"),
            made_for(version("x", "plugin1", "release", 1), "spigot"),
            newer.clone(),
        ],
        newest: vec![("d1", d2), ("plugin1", newer)],
    })
    .await;
    let world = World::new(ServerKind::Arclight, &shop);
    world.put("mods/x.jar.disabled", &jar("mod1"));
    world.put("plugins/x.jar.disabled", &jar("plugin1"));
    world.put("world/datapacks/d.zip", &jar("d1"));

    let both = [
        (Kind::Plugin, "plugins/x.jar"),
        (Kind::DataPack, "world/datapacks/d.zip"),
    ];
    let choice = updates(&world, &both).await;
    assert_eq!(turned_on(&choice), ["plugins/x.jar"]);
}

#[tokio::test]
async fn what_is_put_in_stands_in_before_what_is_only_there_and_off() {
    let forge = |of: Value| made_for(of, "forge");
    let shop = modrinth(Shop {
        versions: vec![
            forge(needs(version("a", "a1", "release", 1), &["d", "m"])),
            made_for(needs(version("d", "d1", "release", 1), &["x"]), "datapack"),
            forge(needs(version("m", "m1", "release", 1), &["x"])),
            forge(version("x", "x-mod", "release", 1)),
            made_for(version("x", "x-plugin", "release", 1), "spigot"),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Arclight, &shop);
    world.put("plugins/x.jar.disabled", &jar("x-plugin"));

    // The data pack's need is looked at before the mod's.
    let choice = world.choose(Kind::Mod, "a").await;
    assert_eq!(ids(&choice), ["a1", "d1", "m1", "x-mod"]);
    assert!(choice.on.is_empty(), "{choice:?}");
    assert!(choice.missing.is_empty());
}

#[tokio::test]
async fn another_version_is_chosen_for_the_very_file_that_was_named() {
    let shop = modrinth(Shop {
        versions: vec![
            version("a", "a1", "release", 1),
            version("a", "a2", "release", 2),
            version("a", "a3", "release", 3),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/a.jar", &jar("a1"));
    world.put("plugins/old.jar.disabled", &jar("a2"));
    let old = item(&world, Kind::Plugin, "plugins/old.jar").await;
    let chosen = |version: &'static str| {
        let (world, old) = (&world, &old);
        async move {
            let chosen = world
                .contents
                .choose_over(ID, Kind::Plugin, old, version)
                .await;
            chosen.unwrap()
        }
    };

    // Also the version that the other file of the project is.
    for version in ["a3", "a1"] {
        let choice = chosen(version).await;
        assert_eq!(ids(&choice), [version]);
        assert_eq!(choice.puts[0].over.as_ref(), Some(&old));
        assert!(choice.on.is_empty(), "what is off stays off");
    }
    let same = chosen("a2").await;
    assert!(same.puts.is_empty() && same.missing.is_empty());
}

#[tokio::test]
async fn no_other_version_is_chosen_for_a_file_that_is_gone_or_of_nothing_known() {
    let shop = modrinth(Shop {
        versions: vec![
            version("a", "a1", "release", 1),
            version("a", "a2", "release", 2),
        ],
        ..Shop::default()
    })
    .await;
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/a.jar", &jar("a1"));
    world.put("plugins/own.jar", &jar("own"));
    let a = item(&world, Kind::Plugin, "plugins/a.jar").await;
    let own = item(&world, Kind::Plugin, "plugins/own.jar").await;
    fs::remove_file(world.server.join("plugins/a.jar")).unwrap();

    for (at, name) in [(a, "a.jar"), (own, "own.jar")] {
        let refused = world
            .contents
            .choose_over(ID, Kind::Plugin, &at, "a2")
            .await;
        assert!(
            matches!(&refused, Err(Error::Changed { name: told }) if told == name),
            "{refused:?}"
        );
    }
}

/// Writes down what waits for the next start, as the app does.
fn waits(world: &World, steps: Value) {
    let folder = world.state.join("content");
    fs::create_dir_all(&folder).unwrap();
    let next = json!({ "schema": 1, "change": "c", "steps": steps });
    fs::write(folder.join(format!("{ID}.next.json")), next.to_string()).unwrap();
}

/// What is at `path` in a step that waits, of the file of the version `id`.
fn thing(path: &str, id: &str) -> Value {
    json!({ "path": path, "sha512": hex(&jar(id)) })
}

#[tokio::test]
async fn what_is_needed_is_looked_at_as_it_will_be_once_all_that_waits_is_done() {
    let shop = modrinth(Shop {
        versions: vec![
            needs(version("a", "a1", "release", 1), &["b"]),
            version("b", "b1", "release", 1),
        ],
        ..Shop::default()
    })
    .await;
    // One that is to be taken out or turned off is turned on again.
    let was = thing("plugins/b.jar", "b1");
    let off = thing("plugins/b.jar.disabled", "b1");
    for then in [Value::Null, off] {
        let world = World::new(ServerKind::Paper, &shop);
        world.put("plugins/b.jar", &jar("b1"));
        waits(
            &world,
            json!([{ "kind": "plugin", "title": "B", "was": was, "then": then }]),
        );
        let choice = world.choose(Kind::Plugin, "a").await;
        assert_eq!(ids(&choice), ["a1"], "{then}");
        assert_eq!(turned_on(&choice), ["plugins/b.jar"], "{then}");
        assert_eq!(choice.along, ["B"], "{then}");
    }

    // One that is off and waits to be turned on is there.
    let world = World::new(ServerKind::Paper, &shop);
    world.put("plugins/b.jar.disabled", &jar("b1"));
    let off = thing("plugins/b.jar.disabled", "b1");
    waits(
        &world,
        json!([{ "kind": "plugin", "title": "B", "was": off, "then": was }]),
    );
    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!((ids(&choice), turned_on(&choice)), (vec!["a1"], vec![]));

    // And so is one that waits to be put in.
    let world = World::new(ServerKind::Paper, &shop);
    let mut new = thing("plugins/b.jar", "b1");
    new["known"] = json!({ "size": 0, "modified": 0, "sha512": hex(&jar("b1")), "project": "b" });
    waits(
        &world,
        json!([{ "kind": "plugin", "title": "B", "was": null, "then": new }]),
    );
    let choice = world.choose(Kind::Plugin, "a").await;
    assert_eq!((ids(&choice), turned_on(&choice)), (vec!["a1"], vec![]));
    assert!(choice.missing.is_empty(), "{choice:?}");
}
