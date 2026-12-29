//! What a project of Modrinth's takes to be put into the game of one player, asked of a
//! service on this computer.

use std::{collections::HashSet, sync::Arc};

use mcsm_core::{
    content::{Chosen, Fit, Kind, Sha512, choose_for_player, modrinth::Modrinth},
    http::Http,
    paths::Paths,
};
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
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
        let fit = Fit {
            kind: Kind::Mod,
            loaders: vec!["fabric"],
            game: "1.21.1".into(),
        };
        let have: HashSet<String> = have.iter().map(|one| one.to_string()).collect();
        let chosen = choose_for_player(&self.modrinth, &fit, "map00000", "Map", &have);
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
