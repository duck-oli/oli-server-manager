//! What a project of Modrinth's takes to be put into the game of one player, asked of a
//! service on this computer.

use std::{collections::HashMap, sync::Arc};

use mcsm_core::{
    content::{Chosen, Fit, Kind, Sha512, There, choose_for_player, modrinth::Modrinth},
    http::Http,
    paths::Paths,
};
use mcsm_link::Place;
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{method, path},
};

fn version(project: &str, id: &str, environment: &str, needs: Value) -> Value {
    json!({
        "game_versions": ["1.21.1"],
        "loaders": ["fabric"],
        "environment": environment,
        "id": id,
        "project_id": project,
        "name": id,
        "version_number": "1.0",
        "date_published": "2026-01-01T00:00:00Z",
        "downloads": 1,
        "version_type": "release",
        "status": "listed",
        "files": [{
            "id": "kEnwgyiK",
            "hashes": { "sha512": Sha512([1; 64]).hex(), "sha1": "" },
            "url": format!("https://cdn.modrinth.com/data/{project}/versions/{id}/{project}.jar"),
            "filename": format!("{project}.jar"),
            "primary": true,
            "size": 5,
            "file_type": null
        }],
        "dependencies": needs
    })
}

fn need(project: &str, how: &str) -> Value {
    json!({ "project_id": project, "version_id": null, "file_name": null, "dependency_type": how })
}

struct World {
    server: MockServer,
    modrinth: Modrinth,
    _temp: tempfile::TempDir,
}

impl World {
    async fn answer(&self, at: &str, body: Value) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.server)
            .await;
    }

    async fn has(&self, project: &str, versions: Vec<Value>) {
        let at = format!("/v2/project/{project}/version");
        self.answer(&at, json!(versions)).await;
    }

    async fn choose(&self, have: &[&str]) -> Chosen {
        let have = have.iter().map(|one| (*one, There::default()));
        self.choose_as(Place::Mod, have.collect()).await
    }

    /// The versions that can be asked for by their numbers.
    async fn knows(&self, versions: Vec<Value>) {
        Mock::given(method("GET"))
            .and(path("/v2/versions"))
            .respond_with(move |request: &Request| {
                let mut pairs = request.url.query_pairs();
                let ids = pairs.find(|(name, _)| name == "ids").unwrap().1;
                let ids: Vec<String> = serde_json::from_str(&ids).unwrap();
                let mut found = versions.clone();
                found.retain(|one| ids.iter().any(|id| one["id"] == **id));
                ResponseTemplate::new(200).set_body_json(found)
            })
            .mount(&self.server)
            .await;
    }

    async fn choose_as(&self, place: Place, have: Vec<(&str, There)>) -> Chosen {
        let fit = Fit {
            kind: Kind::Mod,
            loaders: vec!["fabric"],
            game: "1.21.1".into(),
        };
        let have = have
            .into_iter()
            .map(|(one, there)| (one.to_string(), there));
        let have: HashMap<String, There> = have.collect();
        let asked = ("map00000", "Map");
        let chosen = choose_for_player(&self.modrinth, &fit, place, asked, &have);
        chosen.await.unwrap()
    }
}

async fn world() -> World {
    let server = MockServer::start().await;
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
    let http = Arc::new(Http::new(&paths).unwrap());
    let modrinth = Modrinth::at(http, format!("{}/v2", server.uri()));
    World {
        server,
        modrinth,
        _temp: temp,
    }
}

fn names(chosen: Chosen) -> Vec<(String, String)> {
    let Chosen::These(versions) = chosen else {
        panic!("{chosen:?}");
    };
    let names = versions.into_iter();
    names.map(|(title, one)| (title, one.project)).collect()
}

const EITHER: &str = "client_or_server_prefers_both";

#[tokio::test]
async fn what_it_needs_comes_along_unless_it_is_there() {
    let world = world().await;
    let needs = json!([need("lib00000", "required"), need("tip00000", "optional")]);
    let map = version("map00000", "vmap0001", "client_only", needs);
    world.has("map00000", vec![map]).await;
    // It needs the first one again, which ends there.
    let needs = json!([need("map00000", "required")]);
    let lib = version("lib00000", "vlib0001", EITHER, needs);
    world.has("lib00000", vec![lib]).await;
    // Modrinth tells nothing of the project: it is called by its file.
    world.answer("/v2/projects", json!([])).await;
    let pair = |title: &str, project: &str| (title.to_string(), project.to_string());
    assert_eq!(
        names(world.choose(&[]).await),
        [pair("Map", "map00000"), pair("lib00000.jar", "lib00000")]
    );
    assert_eq!(
        names(world.choose(&["lib00000"]).await),
        [pair("Map", "map00000")]
    );
}

#[tokio::test]
async fn a_version_for_servers_alone_is_none_for_a_player() {
    let world = world().await;
    let guard = version("map00000", "vmap0001", "dedicated_server_only", json!([]));
    world.has("map00000", vec![guard]).await;
    assert_eq!(world.choose(&[]).await, Chosen::Nothing);
}

#[tokio::test]
async fn without_what_it_needs_it_is_not_put_in() {
    let world = world().await;
    let needs = json!([need("lib00000", "required")]);
    let map = version("map00000", "vmap0001", EITHER, needs);
    world.has("map00000", vec![map]).await;
    world.has("lib00000", vec![]).await;
    assert_eq!(world.choose(&[]).await, Chosen::Nothing);
}

#[tokio::test]
async fn what_does_not_go_with_a_mod_that_is_there_is_told() {
    let world = world().await;
    let needs = json!([need("old00000", "incompatible")]);
    let map = version("map00000", "vmap0001", EITHER, needs);
    world.has("map00000", vec![map]).await;
    let clash = Chosen::Clash("old00000".into());
    assert_eq!(world.choose(&["old00000"]).await, clash);
    assert_eq!(names(world.choose(&[]).await).len(), 1);
}

/// A need of a certain version, with its project or without.
fn need_version(project: Option<&str>, version: &str) -> Value {
    let mut need = need("", "required");
    need["project_id"] = json!(project);
    need["version_id"] = json!(version);
    need
}

/// The library as it was on that day of January.
fn library(id: &str, day: u8) -> Value {
    let mut version = version("lib00000", id, EITHER, json!([]));
    version["date_published"] = json!(format!("2026-01-{day:02}T00:00:00Z"));
    version
}

/// A library of three versions, and a mod that needs what is given.
async fn with_library(needs: Value) -> World {
    let world = world().await;
    let map = version("map00000", "vmap0001", EITHER, needs);
    world.has("map00000", vec![map]).await;
    let all = [("vlib0003", 3), ("vlib0002", 2), ("vlib0001", 1)];
    let all: Vec<Value> = all.map(|(id, day)| library(id, day)).into();
    world.has("lib00000", all.clone()).await;
    world.knows(all).await;
    world.answer("/v2/projects", json!([])).await;
    world
}

fn ids(chosen: Chosen) -> Vec<String> {
    let Chosen::These(versions) = chosen else {
        panic!("{chosen:?}");
    };
    versions.into_iter().map(|(_, one)| one.id).collect()
}

#[tokio::test]
async fn what_is_named_only_by_its_version_is_looked_up() {
    let world = with_library(json!([need_version(None, "vlib0002")])).await;
    assert_eq!(ids(world.choose(&[]).await), ["vmap0001", "vlib0002"]);
    assert_eq!(ids(world.choose(&["lib00000"]).await), ["vmap0001"]);
    let world = with_library(json!([need_version(None, "vlib0009")])).await;
    assert_eq!(world.choose(&[]).await, Chosen::Nothing, "nobody knows it");
}

#[tokio::test]
async fn a_version_that_is_no_longer_there_may_be_another() {
    let needs = json!([need_version(Some("lib00000"), "vlib0009")]);
    let world = with_library(needs).await;
    assert_eq!(ids(world.choose(&[]).await), ["vmap0001", "vlib0003"]);
}

#[tokio::test]
async fn one_that_is_there_and_older_than_what_is_needed_does_not_do() {
    let needs = json!([need_version(Some("lib00000"), "vlib0002")]);
    let world = with_library(needs).await;
    let choose = |version: &str, gives_way| {
        let version = Some(version.to_string());
        let there = There { version, gives_way };
        world.choose_as(Place::Mod, vec![("lib00000", there)])
    };
    let clash = Chosen::Clash("lib00000".into());
    assert_eq!(choose("vlib0001", false).await, clash);
    assert_eq!(
        ids(choose("vlib0001", true).await),
        ["vmap0001", "vlib0002"]
    );
    for does in ["vlib0002", "vlib0003"] {
        assert_eq!(ids(choose(does, false).await), ["vmap0001"], "{does}");
    }
}

#[tokio::test]
async fn of_two_versions_that_are_needed_the_newer_comes() {
    let needs = json!([
        need_version(Some("lib00000"), "vlib0001"),
        need_version(Some("lib00000"), "vlib0002"),
    ]);
    let world = with_library(needs).await;
    assert_eq!(ids(world.choose(&[]).await), ["vmap0001", "vlib0002"]);
}

#[tokio::test]
async fn what_goes_on_without_end_is_not_put_in_at_all() {
    let world = world().await;
    let id = |at: usize| match at {
        0 => "map00000".to_string(),
        at => format!("lib{at:05}"),
    };
    for at in 0..=100 {
        let needs = json!([need(&id(at + 1), "required")]);
        let one = version(&id(at), &format!("v{at:07}"), EITHER, needs);
        world.has(&id(at), vec![one]).await;
    }
    world.answer("/v2/projects", json!([])).await;
    assert_eq!(world.choose(&[]).await, Chosen::Nothing);
}

#[tokio::test]
async fn what_a_shader_needs_is_not_looked_for_among_shaders() {
    let world = with_library(json!([need("gone0000", "required")])).await;
    let chosen = world.choose_as(Place::Shader, Vec::new()).await;
    assert_eq!(ids(chosen), ["vmap0001"]);
}

#[tokio::test]
async fn what_only_an_older_version_needed_falls_away() {
    // The old library needs something that is there in the one case, and not in the other.
    for has_old in [true, false] {
        let world = world().await;
        let needs = json!([
            need_version(Some("lib00000"), "vlib0001"),
            need("app00000", "required"),
        ]);
        let map = version("map00000", "vmap0001", EITHER, needs);
        world.has("map00000", vec![map]).await;
        let needs = json!([need_version(Some("lib00000"), "vlib0002")]);
        let app = version("app00000", "vapp0001", EITHER, needs);
        world.has("app00000", vec![app]).await;
        let mut old = library("vlib0001", 1);
        old["dependencies"] = json!([need("old00000", "required")]);
        let libraries = vec![library("vlib0002", 2), old];
        world.has("lib00000", libraries.clone()).await;
        world.knows(libraries).await;
        let of_old = version("old00000", "vold0001", EITHER, json!([]));
        let of_old = if has_old { vec![of_old] } else { vec![] };
        world.has("old00000", of_old).await;
        world.answer("/v2/projects", json!([])).await;
        let mut found = ids(world.choose(&[]).await);
        found.sort();
        assert_eq!(found, ["vapp0001", "vlib0002", "vmap0001"], "{has_old}");
    }
}
