//! What is asked of Modrinth and what is made of its answers, against a server on
//! this computer, with answers cut from the real ones of 2026-12-28. And which
//! tabs and loaders each kind of server has.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use mcsm_core::Error;
use mcsm_core::content::modrinth::{
    Channel, How, Modrinth, Need, Project, Query, Sort, VersionFile, What,
};
use mcsm_core::content::{Fit, Kind, Sha512, Tab, fit, tabs};
use mcsm_core::http::Http;
use mcsm_core::model::{ArclightLoader, ServerKind};
use mcsm_core::paths::Paths;
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn http() -> (Arc<Http>, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
    (Arc::new(Http::new(&paths).unwrap()), dir)
}

/// A service on this computer, and a `Modrinth` that asks it.
async fn setup() -> (MockServer, Modrinth, TempDir) {
    let server = MockServer::start().await;
    let (http, dir) = http();
    let modrinth = Modrinth::at(http, format!("{}/v2", server.uri()));
    (server, modrinth, dir)
}

async fn answer(server: &MockServer, verb: &str, at: &str, body: Value) {
    Mock::given(method(verb))
        .and(path(at))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn requests(server: &MockServer) -> Vec<Request> {
    server.received_requests().await.unwrap()
}

/// A value of the address of a request.
fn asked(request: &Request, key: &str) -> Option<String> {
    request
        .url
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

fn asked_json(request: &Request, key: &str) -> Value {
    serde_json::from_str(&asked(request, key).expect(key)).unwrap()
}

fn sent(request: &Request) -> Value {
    serde_json::from_slice(&request.body).unwrap()
}

/// A hash of its own for each number.
fn hash(number: u16) -> Sha512 {
    let mut bytes = [0; 64];
    bytes[..2].copy_from_slice(&number.to_be_bytes());
    Sha512(bytes)
}

fn file_json(name: &str, number: u16, primary: bool) -> Value {
    json!({
        "id": "kEnwgyiK",
        "hashes": { "sha512": hash(number).hex(), "sha1": "4f99f687dd94ef664b6c43f7ad038f1cf861e8cf" },
        "url": format!("https://cdn.modrinth.com/data/P7dR8mSH/versions/xAFIszFy/{name}"),
        "filename": name,
        "primary": primary,
        "size": 2453994,
        "file_type": null
    })
}

fn version_json(id: &str, published: &str) -> Value {
    json!({
        "game_versions": ["1.21.1"],
        "loaders": ["fabric"],
        "environment": "client_or_server_prefers_both",
        "id": id,
        "project_id": "P7dR8mSH",
        "name": format!("[1.21.1] Fabric API {id}"),
        "version_number": "0.116.19+1.21.1",
        "date_published": published,
        "downloads": 681782,
        "version_type": "release",
        "status": "listed",
        "files": [file_json("fabric-api-0.116.19+1.21.1.jar", 1, true)],
        "dependencies": []
    })
}

fn hit_json() -> Value {
    json!({
        "project_id": "l9m9tuPN",
        "project_type": "mod",
        "slug": "zombie-invade-100-days",
        "author": "FlameFire",
        "title": "Zombie Invade 100 Days",
        "description": "Same as Forge Labs 100 Days",
        "categories": ["challenging", "combat", "forge", "multiplayer", "datapack"],
        "display_categories": ["challenging", "combat"],
        "versions": ["1.20.1", "1.21.1"],
        "downloads": 15674140,
        "icon_url": "https://cdn.modrinth.com/data/l9m9tuPN/icon.webp",
        "date_modified": "2025-12-13T12:35:17.892775+00:00",
        "environment": ["client_and_server"]
    })
}

fn found(hits: Vec<Value>) -> Value {
    let total = hits.len();
    json!({ "hits": hits, "offset": 0, "limit": 20, "total_hits": total })
}

fn query(what: What, fit: Option<Fit>) -> Query {
    Query {
        text: String::new(),
        fit,
        what,
        with: Vec::new(),
        without: Vec::new(),
        sort: Sort::Relevance,
        offset: 0,
    }
}

fn fabric() -> Fit {
    fit(ServerKind::Fabric, None, "1.21.1", Kind::Mod).unwrap()
}

#[test]
fn each_kind_of_server_has_the_tabs_and_loaders_of_the_design() {
    use ArclightLoader as Base;
    use ServerKind as Server;
    let plugins: &[Tab] = &[Tab::Plugins, Tab::DataPacks, Tab::Worlds];
    let mods: &[Tab] = &[Tab::Mods, Tab::DataPacks, Tab::Worlds];
    let both: &[Tab] = &[Tab::Mods, Tab::Plugins, Tab::DataPacks, Tab::Worlds];
    let none: &[&str] = &[];
    let spigot: &[&str] = &["spigot", "bukkit"];
    // The server, its Arclight loader, the version, then its tabs, the loaders of
    // its mods and those of its plugins.
    let table = [
        (
            Server::Paper,
            None,
            "1.21.1",
            plugins,
            none,
            &["paper", "spigot", "bukkit"][..],
        ),
        (
            Server::Purpur,
            None,
            "1.21.1",
            plugins,
            none,
            &["purpur", "paper", "spigot", "bukkit"],
        ),
        (Server::Spigot, None, "1.21.1", plugins, none, spigot),
        (Server::Fabric, None, "1.21.1", mods, &["fabric"], none),
        (
            Server::Quilt,
            None,
            "1.21.1",
            mods,
            &["quilt", "fabric"],
            none,
        ),
        (Server::Forge, None, "1.20.1", mods, &["forge"], none),
        (Server::NeoForge, None, "1.21.1", mods, &["neoforge"], none),
        (
            Server::NeoForge,
            None,
            "1.20.1",
            mods,
            &["neoforge", "forge"],
            none,
        ),
        (
            Server::Arclight,
            Some(Base::Forge),
            "1.21.1",
            both,
            &["forge"],
            spigot,
        ),
        (
            Server::Arclight,
            Some(Base::NeoForge),
            "1.21.1",
            both,
            &["neoforge"],
            spigot,
        ),
        (
            Server::Arclight,
            Some(Base::NeoForge),
            "1.20.1",
            both,
            &["neoforge", "forge"],
            spigot,
        ),
        (
            Server::Arclight,
            Some(Base::Fabric),
            "1.21.1",
            both,
            &["fabric"],
            spigot,
        ),
        // Which mods it takes is not known without the loader.
        (Server::Arclight, None, "1.21.1", both, none, spigot),
        (
            Server::Vanilla,
            None,
            "1.21.1",
            &[Tab::DataPacks, Tab::Worlds],
            none,
            none,
        ),
    ];
    for (server, base, game, shown, mod_loaders, plugin_loaders) in table {
        let row = format!("{server:?} {base:?} {game}");
        assert_eq!(tabs(server), shown, "{row}");
        for (kind, loaders) in [
            (Kind::Mod, mod_loaders),
            (Kind::Plugin, plugin_loaders),
            (Kind::DataPack, &["datapack"][..]),
        ] {
            let wanted = (!loaders.is_empty()).then(|| Fit {
                kind,
                loaders: loaders.to_vec(),
                game: game.to_string(),
            });
            assert_eq!(fit(server, base, game, kind), wanted, "{row} {kind:?}");
        }
    }
}

#[tokio::test]
async fn a_search_asks_for_what_fits_and_never_for_client_only() {
    let (server, modrinth, _dir) = setup().await;
    answer(&server, "GET", "/v2/search", found(Vec::new())).await;

    let paper = fit(ServerKind::Paper, None, "1.21.1", Kind::Plugin);
    let mut plugins = query(What::Content(Kind::Plugin), paper);
    plugins.text = "essentials x & co".to_string();
    plugins.with = vec!["utility".to_string(), "economy".to_string()];
    plugins.without = vec!["minigame".to_string()];
    plugins.sort = Sort::Downloads;
    plugins.offset = 40;
    modrinth.search(&plugins).await.unwrap();

    let vanilla = fit(ServerKind::Vanilla, None, "1.21.1", Kind::DataPack);
    let mut packs = query(What::Content(Kind::DataPack), vanilla);
    packs.sort = Sort::Updated;
    modrinth.search(&packs).await.unwrap();

    let modpacks = What::Pack {
        game: Some("1.20.1".to_string()),
        loaders: vec!["forge".to_string(), "neoforge".to_string()],
    };
    modrinth.search(&query(modpacks, None)).await.unwrap();

    let any = What::Pack {
        game: None,
        loaders: Vec::new(),
    };
    modrinth.search(&query(any, None)).await.unwrap();

    modrinth
        .search(&query(What::Content(Kind::Mod), None))
        .await
        .unwrap();

    let requests = requests(&server).await;
    let facets: Vec<Value> = requests.iter().map(|r| asked_json(r, "facets")).collect();
    let server_side = json!(["environment!=client_only"]);
    assert_eq!(
        facets,
        [
            json!([
                ["project_type:plugin"],
                ["categories:paper", "categories:spigot", "categories:bukkit"],
                ["versions:1.21.1"],
                ["categories:utility"],
                ["categories:economy"],
                ["categories!=minigame"],
                server_side
            ]),
            // Data packs are of no loader.
            json!([["project_type:datapack"], ["versions:1.21.1"], server_side]),
            json!([
                ["project_type:modpack"],
                ["categories:forge", "categories:neoforge"],
                ["versions:1.20.1"],
                server_side
            ]),
            json!([["project_type:modpack"], server_side]),
            json!([["project_type:mod"], server_side]),
        ]
    );
    let page = |r: &Request| (asked(r, "index"), asked(r, "offset"), asked(r, "limit"));
    let owned = |index: &str, offset: &str| {
        (
            Some(index.to_string()),
            Some(offset.to_string()),
            Some("20".to_string()),
        )
    };
    assert_eq!(page(&requests[0]), owned("downloads", "40"));
    assert_eq!(page(&requests[1]), owned("updated", "0"));
    assert_eq!(page(&requests[2]), owned("relevance", "0"));
    assert_eq!(
        asked(&requests[0], "query").as_deref(),
        Some("essentials x & co")
    );
    assert_eq!(asked(&requests[1], "query"), None);
}

#[tokio::test]
async fn loaders_are_told_apart_from_categories() {
    let (server, modrinth, _dir) = setup().await;
    let mut body = found(vec![hit_json()]);
    body["total_hits"] = json!(38);
    answer(&server, "GET", "/v2/search", body).await;

    let page = modrinth
        .search(&query(What::Content(Kind::Mod), Some(fabric())))
        .await
        .unwrap();

    assert_eq!(page.total, 38);
    let hit = &page.hits[0];
    assert_eq!(hit.categories, ["challenging", "combat", "multiplayer"]);
    assert_eq!(hit.loaders, ["forge", "datapack"]);
    assert_eq!(hit.project, "l9m9tuPN");
    assert_eq!(hit.slug, "zombie-invade-100-days");
    assert_eq!(hit.title, "Zombie Invade 100 Days");
    assert_eq!(hit.author, "FlameFire");
    assert_eq!(hit.description, "Same as Forge Labs 100 Days");
    assert_eq!(hit.downloads, 15674140);
    assert_eq!(hit.modified, UNIX_EPOCH + Duration::from_secs(1765629317));
    assert_eq!(
        hit.icon.as_deref(),
        Some("https://cdn.modrinth.com/data/l9m9tuPN/icon.webp")
    );
}

#[tokio::test]
async fn versions_come_newest_first_with_the_primary_file_first() {
    let (server, modrinth, _dir) = setup().await;
    let mut newest = version_json("new", "2026-12-04T14:24:17.891673Z");
    newest["files"] = json!([
        file_json("sources.jar", 2, false),
        file_json("mod.jar", 3, true),
    ]);
    newest["dependencies"] = json!([
        { "project_id": "P7dR8mSH", "version_id": "xAFIszFy", "file_name": null, "dependency_type": "required" },
        { "project_id": null, "version_id": null, "file_name": "other.jar", "dependency_type": "embedded" },
        { "project_id": "AANobbMI", "version_id": null, "dependency_type": "optional" },
        { "project_id": "Orvt0mRa", "dependency_type": "incompatible" },
    ]);
    let mut beta = version_json("beta", "2025-01-02T03:04:05+09:00");
    beta["version_type"] = json!("beta");
    beta["environment"] = json!("unknown");
    let mut alpha = version_json("alpha", "2024-02-29T00:00:00Z");
    alpha["version_type"] = json!("alpha");
    answer(
        &server,
        "GET",
        "/v2/project/P7dR8mSH/version",
        json!([alpha, newest, beta]),
    )
    .await;

    let versions = modrinth.versions("P7dR8mSH", &fabric()).await.unwrap();

    let ids: Vec<&str> = versions.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ids, ["new", "beta", "alpha"]);
    let channels: Vec<Channel> = versions.iter().map(|v| v.channel).collect();
    assert_eq!(channels, [Channel::Release, Channel::Beta, Channel::Alpha]);
    let at = |seconds| UNIX_EPOCH + Duration::from_secs(seconds);
    assert_eq!(versions[0].published, at(1796394257));
    assert_eq!(versions[1].published, at(1735754645));
    assert_eq!(versions[2].published, at(1709164800));
    let new = &versions[0];
    assert_eq!(new.project, "P7dR8mSH");
    assert_eq!(new.number, "0.116.19+1.21.1");
    assert_eq!(new.games, ["1.21.1"]);
    assert_eq!(new.loaders, ["fabric"]);
    assert_eq!(
        new.environment.as_deref(),
        Some("client_or_server_prefers_both")
    );
    assert_eq!(versions[1].environment.as_deref(), Some("unknown"));
    assert_eq!(
        new.main_file(),
        Some(&VersionFile {
            name: "mod.jar".to_string(),
            url: "https://cdn.modrinth.com/data/P7dR8mSH/versions/xAFIszFy/mod.jar".to_string(),
            sha512: hash(3),
            size: 2453994,
        })
    );
    assert_eq!(new.files.len(), 2);
    let need = |project: Option<&str>, version: Option<&str>, how| Need {
        project: project.map(str::to_string),
        version: version.map(str::to_string),
        how,
    };
    assert_eq!(
        new.needs,
        [
            need(Some("P7dR8mSH"), Some("xAFIszFy"), How::Required),
            need(None, None, How::Embedded),
            need(Some("AANobbMI"), None, How::Optional),
            need(Some("Orvt0mRa"), None, How::Incompatible),
        ]
    );

    let request = &requests(&server).await[0];
    assert_eq!(asked_json(request, "loaders"), json!(["fabric"]));
    assert_eq!(asked_json(request, "game_versions"), json!(["1.21.1"]));
    assert_eq!(
        asked(request, "include_changelog").as_deref(),
        Some("false")
    );
}

#[tokio::test]
async fn the_first_file_is_the_main_one_when_none_is_primary() {
    let (server, modrinth, _dir) = setup().await;
    let mut version = version_json("one", "2026-12-04T14:24:17Z");
    version["files"] = json!([
        file_json("first.jar", 2, false),
        file_json("second.jar", 3, false),
    ]);
    answer(&server, "GET", "/v2/versions", json!([version])).await;

    let versions = modrinth.by_ids(&["one".to_string()]).await.unwrap();

    assert_eq!(versions[0].main_file().unwrap().name, "first.jar");
}

#[tokio::test]
async fn six_hundred_hashes_are_asked_in_two_questions() {
    let (server, modrinth, _dir) = setup().await;
    // Each question is answered for the first hash of it.
    let known = |request: &Request| {
        let first = sent(request)["hashes"][0].as_str().unwrap().to_string();
        let version = version_json("one", "2026-12-04T14:24:17Z");
        ResponseTemplate::new(200).set_body_json(json!({ first: version }))
    };
    for at in ["/v2/version_files", "/v2/version_files/update"] {
        Mock::given(method("POST"))
            .and(path(at))
            .respond_with(known)
            .mount(&server)
            .await;
    }
    let files: Vec<Sha512> = (0..600).map(hash).collect();

    let by_hash = modrinth.by_hashes(&files).await.unwrap();
    let newest = modrinth.newest(&files, &fabric(), false).await.unwrap();

    for found in [by_hash, newest] {
        assert_eq!(found.len(), 2);
        assert_eq!(found[&hash(0)].id, "one");
        assert_eq!(found[&hash(500)].id, "one");
    }
    let requests = requests(&server).await;
    let asked: Vec<usize> = requests
        .iter()
        .map(|r| sent(r)["hashes"].as_array().unwrap().len())
        .collect();
    assert_eq!(asked, [500, 100, 500, 100]);
    assert_eq!(sent(&requests[0])["algorithm"], "sha512");
    assert_eq!(sent(&requests[0])["hashes"][1], hash(1).hex());
}

#[tokio::test]
async fn many_ids_are_asked_a_hundred_at_a_time() {
    let (server, modrinth, _dir) = setup().await;
    answer(&server, "GET", "/v2/versions", json!([])).await;
    answer(&server, "GET", "/v2/projects", json!([])).await;
    let ids: Vec<String> = (0..250).map(|n| format!("id{n}")).collect();

    assert!(modrinth.by_ids(&ids).await.unwrap().is_empty());
    assert!(modrinth.projects(&ids).await.unwrap().is_empty());
    // Nothing is asked about nothing.
    assert!(modrinth.by_ids(&[]).await.unwrap().is_empty());
    assert!(modrinth.projects(&[]).await.unwrap().is_empty());
    assert!(modrinth.by_hashes(&[]).await.unwrap().is_empty());
    assert!(
        modrinth
            .newest(&[], &fabric(), true)
            .await
            .unwrap()
            .is_empty()
    );

    let requests = requests(&server).await;
    let asked: Vec<usize> = requests
        .iter()
        .map(|r| asked_json(r, "ids").as_array().unwrap().len())
        .collect();
    assert_eq!(asked, [100, 100, 50, 100, 100, 50]);
    assert_eq!(asked_json(&requests[1], "ids")[0], "id100");
}

#[tokio::test]
async fn projects_carry_every_category_they_are_in() {
    let (server, modrinth, _dir) = setup().await;
    let body = json!([{
        "id": "P7dR8mSH",
        "slug": "fabric-api",
        "title": "Fabric API",
        "icon_url": "https://cdn.modrinth.com/data/P7dR8mSH/icon.png",
        "categories": ["library"],
        "additional_categories": ["worldgen"],
        "loaders": ["fabric"]
    }, {
        "id": "AANobbMI",
        "slug": "sodium",
        "title": "Sodium",
        "icon_url": null,
        "categories": []
    }]);
    answer(&server, "GET", "/v2/projects", body).await;

    let projects = modrinth
        .projects(&["P7dR8mSH".to_string(), "AANobbMI".to_string()])
        .await
        .unwrap();

    assert_eq!(
        projects,
        [
            Project {
                id: "P7dR8mSH".to_string(),
                slug: "fabric-api".to_string(),
                title: "Fabric API".to_string(),
                icon: Some("https://cdn.modrinth.com/data/P7dR8mSH/icon.png".to_string()),
                categories: vec!["library".to_string(), "worldgen".to_string()],
            },
            Project {
                id: "AANobbMI".to_string(),
                slug: "sodium".to_string(),
                title: "Sodium".to_string(),
                icon: None,
                categories: Vec::new(),
            },
        ]
    );
}

#[tokio::test]
async fn only_releases_are_asked_unless_betas_are_wanted() {
    let (server, modrinth, _dir) = setup().await;
    answer(&server, "POST", "/v2/version_files/update", json!({})).await;

    for betas in [false, true] {
        modrinth.newest(&[hash(1)], &fabric(), betas).await.unwrap();
    }

    let bodies: Vec<Value> = requests(&server).await.iter().map(sent).collect();
    let body = |types: &[&str]| {
        json!({
            "hashes": [hash(1).hex()],
            "algorithm": "sha512",
            "loaders": ["fabric"],
            "game_versions": ["1.21.1"],
            "version_types": types
        })
    };
    assert_eq!(bodies, [body(&["release"]), body(&["release", "beta"])]);
}

#[tokio::test]
async fn a_version_with_an_unknown_word_does_not_spoil_the_others() {
    let (server, modrinth, _dir) = setup().await;
    let mut nightly = version_json("nightly", "2026-12-05T00:00:00Z");
    nightly["version_type"] = json!("nightly");
    let mut needs = version_json("needs", "2026-12-04T00:00:00Z");
    needs["dependencies"] = json!([
        { "project_id": "AANobbMI", "dependency_type": "recommended" },
        { "project_id": "Orvt0mRa", "dependency_type": "required" },
    ]);
    let mut broken = version_json("broken", "2026-12-03T00:00:00Z");
    broken["files"] = json!("none");
    let plain = version_json("plain", "2026-12-02T00:00:00Z");
    answer(
        &server,
        "GET",
        "/v2/versions",
        json!([nightly, needs, broken, plain]),
    )
    .await;
    let mut only = version_json("only", "2026-12-02T00:00:00Z");
    only["version_type"] = json!("nightly");
    answer(
        &server,
        "GET",
        "/v2/project/P7dR8mSH/version",
        json!([only]),
    )
    .await;

    let versions = modrinth.by_ids(&["needs".to_string()]).await.unwrap();
    let ids: Vec<&str> = versions.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ids, ["needs", "plain"]);
    assert_eq!(versions[0].needs.len(), 1);
    assert_eq!(versions[0].needs[0].project.as_deref(), Some("Orvt0mRa"));
    // All there is is of a kind the app does not know, which is no broken answer.
    let none = modrinth.versions("P7dR8mSH", &fabric()).await.unwrap();
    assert!(none.is_empty(), "{none:?}");
}

#[tokio::test]
async fn an_answer_of_another_shape_is_not_taken_for_an_empty_one() {
    let (server, modrinth, _dir) = setup().await;
    answer(&server, "GET", "/v2/versions", json!([{ "nothing": 1 }])).await;
    answer(&server, "GET", "/v2/projects", json!({ "error": "no" })).await;
    answer(&server, "GET", "/v2/search", found(vec![json!({})])).await;
    answer(
        &server,
        "POST",
        "/v2/version_files",
        json!({ hash(1).hex(): { "nothing": 1 } }),
    )
    .await;
    let one = ["one".to_string()];

    let results = [
        modrinth.by_ids(&one).await.map(drop),
        modrinth.projects(&one).await.map(drop),
        modrinth
            .search(&query(What::Content(Kind::Mod), None))
            .await
            .map(drop),
        modrinth.by_hashes(&[hash(1)]).await.map(drop),
    ];

    for result in results {
        assert!(matches!(result, Err(Error::BadAnswer { .. })), "{result:?}");
    }
}

#[tokio::test]
async fn nothing_points_outside_of_modrinth_or_of_a_folder() {
    let (server, modrinth, _dir) = setup().await;
    let with_file = |id: &str, key: &str, value: Value| {
        let mut version = version_json(id, "2026-12-04T00:00:00Z");
        version["files"][0][key] = value;
        version
    };
    let mut second = version_json("second", "2026-12-04T00:00:00Z");
    second["files"] = json!([
        file_json("mod.jar", 1, true),
        file_json("a/b.jar", 2, false)
    ]);
    answer(
        &server,
        "GET",
        "/v2/versions",
        json!([
            with_file(
                "host",
                "url",
                json!("https://cdn.modrinth.com.example.com/mod.jar")
            ),
            with_file("plain", "url", json!("http://cdn.modrinth.com/mod.jar")),
            with_file("up", "filename", json!("../mod.jar")),
            with_file("device", "filename", json!("CON.jar")),
            with_file("hash", "hashes", json!({ "sha512": "x" })),
            second,
            version_json("../up", "2026-12-04T00:00:00Z"),
            version_json("good", "2026-12-04T00:00:00Z"),
        ]),
    )
    .await;
    let mut hit = hit_json();
    hit["icon_url"] = json!("https://example.com/icon.png");
    hit["slug"] = json!("../../settings");
    answer(&server, "GET", "/v2/search", found(vec![hit])).await;

    let versions = modrinth.by_ids(&["good".to_string()]).await.unwrap();
    let ids: Vec<&str> = versions.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ids, ["good"]);
    let page = modrinth
        .search(&query(What::Content(Kind::Mod), None))
        .await
        .unwrap();
    assert_eq!(page.hits[0].icon, None);
    // A link made from it leads to the project all the same.
    assert_eq!(page.hits[0].slug, "l9m9tuPN");

    for project in ["", ".", ".."] {
        let refused = modrinth.versions(project, &fabric()).await;
        assert!(matches!(refused, Err(Error::BadName(_))), "{refused:?}");
    }
    assert_eq!(requests(&server).await.len(), 2);
}

#[tokio::test]
async fn too_many_questions_is_busy() {
    let (server, modrinth, _dir) = setup().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;

    let results = [
        modrinth
            .search(&query(What::Content(Kind::Mod), None))
            .await
            .map(drop),
        modrinth.by_hashes(&[hash(1)]).await.map(drop),
    ];

    for result in results {
        assert!(matches!(result, Err(Error::TooManyRequests)), "{result:?}");
    }
    // Whether to ask again is for the caller.
    assert_eq!(requests(&server).await.len(), 2);
}

#[test]
fn a_hash_and_a_kind_are_written_as_words() {
    let written = serde_json::to_string(&hash(0xabcd)).unwrap();
    assert_eq!(written, format!("\"abcd{}\"", "0".repeat(124)));
    assert_eq!(
        serde_json::from_str::<Sha512>(&written).unwrap(),
        hash(0xabcd)
    );
    assert_eq!(
        Sha512::from_hex(&hash(0xabcd).hex().to_uppercase()),
        Some(hash(0xabcd))
    );
    for wrong in [
        "",
        "ab",
        &"g".repeat(128),
        &"+1".repeat(64),
        &"가".repeat(64),
    ] {
        assert_eq!(Sha512::from_hex(wrong), None, "{wrong}");
    }
    for (kind, word) in [
        (Kind::Mod, "\"mod\""),
        (Kind::Plugin, "\"plugin\""),
        (Kind::DataPack, "\"datapack\""),
    ] {
        assert_eq!(serde_json::to_string(&kind).unwrap(), word);
    }
}

#[tokio::test]
#[ignore = "asks the real Modrinth"]
async fn the_real_service_still_answers_so() {
    let (http, _dir) = http();
    let modrinth = Modrinth::new(http);
    let mut wanted = query(What::Content(Kind::Mod), Some(fabric()));
    wanted.text = "fabric api".to_string();

    let page = modrinth.search(&wanted).await.unwrap();
    let hit = page.hits.iter().find(|h| h.slug == "fabric-api").unwrap();
    assert!(hit.loaders.contains(&"fabric".to_string()), "{hit:?}");
    assert!(hit.icon.is_some(), "{hit:?}");

    let versions = modrinth.versions(&hit.project, &fabric()).await.unwrap();
    let version = versions.last().unwrap();
    let file = version.main_file().unwrap();

    let known = modrinth.by_hashes(&[file.sha512]).await.unwrap();
    assert_eq!(known[&file.sha512].id, version.id);
    let newest = modrinth
        .newest(&[file.sha512], &fabric(), false)
        .await
        .unwrap();
    assert_eq!(newest[&file.sha512].project, hit.project);

    let by_id = modrinth
        .by_ids(std::slice::from_ref(&version.id))
        .await
        .unwrap();
    assert_eq!(by_id[0], *version);
    let projects = modrinth
        .projects(std::slice::from_ref(&hit.project))
        .await
        .unwrap();
    assert_eq!(projects[0].slug, "fabric-api");
    println!(
        "{} found, {} versions, the oldest {}",
        page.total,
        versions.len(),
        version.number
    );
}
