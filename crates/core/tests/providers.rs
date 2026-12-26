//! The server kinds, against answers cut from the real ones of 2026-12-26.

use std::collections::HashMap;

use async_trait::async_trait;
use mcsm_core::http::{Fetch, Hash};
use mcsm_core::model::{ArclightLoader, ServerKind};
use mcsm_core::provider::{
    Build, Channel, GameVersion, Method, Provider, default_build, mojang_java, provider,
};
use mcsm_core::{Error, Result};

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const PAPER: &str = "https://fill.papermc.io/v3/projects/paper";
const PURPUR: &str = "https://api.purpurmc.org/v2/purpur";
const ARCLIGHT: &str = "https://api.github.com/repos/IzzelAliz/Arclight/releases?per_page=100";

/// Answers addresses from files; any other address is not found.
struct FixtureFetch(HashMap<String, Vec<u8>>);

impl FixtureFetch {
    fn new() -> FixtureFetch {
        let mut answers = HashMap::new();
        let mut add = |url: String, file: &str| {
            let path = format!("{}/tests/fixtures/{file}", env!("CARGO_MANIFEST_DIR"));
            answers.insert(url, std::fs::read(&path).expect(&path));
        };
        add(MANIFEST.into(), "mojang_manifest.json");
        let manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/mojang_manifest.json"
            ))
            .unwrap(),
        )
        .unwrap();
        for version in manifest["versions"].as_array().unwrap() {
            let id = version["id"].as_str().unwrap();
            if id != "b1.8.1" {
                add(
                    version["url"].as_str().unwrap().into(),
                    &format!("mojang_{id}.json"),
                );
            }
        }
        add(PAPER.into(), "paper_project.json");
        add(format!("{PAPER}/versions/26.4.1"), "paper_26.4.1.json");
        add(
            format!("{PAPER}/versions/26.4.1/builds"),
            "paper_26.4.1_builds.json",
        );
        add(PURPUR.into(), "purpur_project.json");
        add(
            format!("{PURPUR}/26.4.1?detailed=true"),
            "purpur_26.4.1.json",
        );
        add(
            format!("{PURPUR}/1.21.1?detailed=true"),
            "purpur_1.21.1.json",
        );
        add(format!("{PURPUR}/26.4.1/2669"), "purpur_26.4.1_2669.json");
        add(format!("{PURPUR}/1.21.1/2317"), "purpur_1.21.1_2317.json");
        add(ARCLIGHT.into(), "arclight_releases.json");
        FixtureFetch(answers)
    }

    /// Answers `url` with `body` instead.
    fn with(mut self, url: &str, body: &str) -> FixtureFetch {
        self.0.insert(url.into(), body.as_bytes().to_vec());
        self
    }
}

#[async_trait]
impl Fetch for FixtureFetch {
    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        self.0.get(url).cloned().ok_or(Error::HttpStatus(404))
    }

    async fn post_json(&self, url: &str, _: &serde_json::Value) -> Result<Vec<u8>> {
        Err(Error::Request(format!("unexpected POST to {url}")))
    }
}

fn arclight(loader: ArclightLoader) -> Box<dyn Provider> {
    provider(ServerKind::Arclight, Some(loader))
}

fn ids(versions: &[GameVersion]) -> Vec<&str> {
    versions.iter().map(|v| v.id.as_str()).collect()
}

fn build_ids(builds: &[Build]) -> Vec<&str> {
    builds.iter().map(|b| b.id.as_str()).collect()
}

#[track_caller]
fn assert_bad_answer<T: std::fmt::Debug>(result: Result<T>) {
    assert!(matches!(result, Err(Error::BadAnswer { .. })), "{result:?}");
}

#[track_caller]
fn assert_unknown_version<T: std::fmt::Debug>(result: Result<T>) {
    assert!(
        matches!(result, Err(Error::UnknownVersion(_))),
        "{result:?}"
    );
}

#[track_caller]
fn assert_unknown_build<T: std::fmt::Debug>(result: Result<T>) {
    assert!(
        matches!(result, Err(Error::UnknownBuild { .. })),
        "{result:?}"
    );
}

// Vanilla

#[tokio::test]
async fn vanilla_plans_the_server_jar() {
    let f = FixtureFetch::new();
    let p = provider(ServerKind::Vanilla, None)
        .plan(&f, "26.4.1", "26.4.1")
        .await
        .unwrap();
    assert_eq!(p.java_major, 25);
    assert_eq!(p.method, Method::RunJar);
    assert_eq!(p.artifact.file_name, "server.jar");
    assert_eq!(
        p.artifact.url,
        "https://piston-data.mojang.com/v1/objects/20079a472e74225dc17f924ae69eb7710b372f58/server.jar"
    );
    assert_eq!(
        p.artifact.hash,
        Some(Hash::Sha1(
            "20079a472e74225dc17f924ae69eb7710b372f58".into()
        ))
    );
    assert_eq!(p.artifact.size, Some(64187408));
}

#[tokio::test]
async fn vanilla_lists_versions_that_have_a_server() {
    let f = FixtureFetch::new();
    let versions = provider(ServerKind::Vanilla, None)
        .versions(&f)
        .await
        .unwrap();
    // Mojang has no server jar for betas, or for anything before 1.2.5.
    assert_eq!(
        ids(&versions),
        [
            "26.4.1",
            "26.4.1-rc-4",
            "26.1.2",
            "1.20.1",
            "1.17.1",
            "1.12.2",
            "1.2.5"
        ]
    );
    assert!(versions[0].stable);
    assert!(
        !versions
            .iter()
            .find(|v| v.id == "26.4.1-rc-4")
            .unwrap()
            .stable
    );
}

#[tokio::test]
async fn vanilla_has_one_build_per_version() {
    let f = FixtureFetch::new();
    let vanilla = provider(ServerKind::Vanilla, None);
    let release = vanilla.builds(&f, "26.4.1").await.unwrap();
    assert_eq!(build_ids(&release), ["26.4.1"]);
    assert_eq!(release[0].channel, Channel::Stable);
    let candidate = vanilla.builds(&f, "26.4.1-rc-4").await.unwrap();
    assert_eq!(candidate[0].channel, Channel::Test);
}

#[tokio::test]
async fn vanilla_rejects_what_it_does_not_have() {
    let f = FixtureFetch::new();
    let vanilla = provider(ServerKind::Vanilla, None);
    assert_unknown_version(vanilla.builds(&f, "9.9.9").await);
    assert_unknown_version(vanilla.builds(&f, "1.2.4").await);
    assert_unknown_version(vanilla.plan(&f, "9.9.9", "9.9.9").await);
    assert_unknown_build(vanilla.plan(&f, "26.4.1", "26.1.2").await);
}

#[tokio::test]
async fn java_version_comes_from_mojang() {
    let f = FixtureFetch::new();
    assert_eq!(mojang_java(&f, "1.12.2").await.unwrap(), 8);
    assert_eq!(mojang_java(&f, "1.17.1").await.unwrap(), 16);
    assert_eq!(mojang_java(&f, "26.4.1").await.unwrap(), 25);
    assert_unknown_version(mojang_java(&f, "9.9.9").await);
}

const URL_26_4_1: &str = "https://piston-meta.mojang.com/v1/packages/2e78ccd27d8b41f8450ba452a9d47689ee544578/26.4.1.json";

#[tokio::test]
async fn java_is_8_when_mojang_names_none() {
    let f = FixtureFetch::new().with(URL_26_4_1, r#"{"id":"26.4.1","downloads":{}}"#);
    assert_eq!(mojang_java(&f, "26.4.1").await.unwrap(), 8);
}

#[tokio::test]
async fn broken_mojang_answers_are_errors() {
    for body in [
        "<html></html>",
        "{}",
        r#"{"id":"1.0","downloads":{}}"#,
        r#"{"id":"26.4.1","downloads":{},"javaVersion":{}}"#,
    ] {
        let f = FixtureFetch::new().with(URL_26_4_1, body);
        assert_bad_answer(mojang_java(&f, "26.4.1").await);
    }
    let vanilla = provider(ServerKind::Vanilla, None);
    let only_a_beta = r#"{"versions":[{"id":"b1.8.1","type":"old_beta","url":"https://x"}]}"#;
    for body in ["{}", r#"{"versions":[]}"#, only_a_beta] {
        let f = FixtureFetch::new().with(MANIFEST, body);
        assert_bad_answer(vanilla.versions(&f).await);
    }
    for server in [
        r#"{"sha1":"20079a472e74225dc17f924ae69eb7710b372f58","url":"https://x/server.jar"}"#,
        r#"{"sha1":"2007","size":1,"url":"https://x/server.jar"}"#,
        r#"{"sha1":"20079a472e74225dc17f924ae69eb7710b372f58","size":1,"url":"file:///c:/x"}"#,
    ] {
        let body = format!(r#"{{"id":"26.4.1","downloads":{{"server":{server}}}}}"#);
        let f = FixtureFetch::new().with(URL_26_4_1, &body);
        assert_bad_answer(vanilla.plan(&f, "26.4.1", "26.4.1").await);
    }
}

#[tokio::test]
async fn vanilla_version_without_a_server_jar_has_no_build() {
    let f = FixtureFetch::new().with(URL_26_4_1, r#"{"id":"26.4.1","downloads":{}}"#);
    let vanilla = provider(ServerKind::Vanilla, None);
    let builds = vanilla.builds(&f, "26.4.1").await;
    assert!(matches!(builds, Err(Error::NoBuild(_))), "{builds:?}");
    let plan = vanilla.plan(&f, "26.4.1", "26.4.1").await;
    assert!(matches!(plan, Err(Error::NoBuild(_))), "{plan:?}");
}

// Paper

#[tokio::test]
async fn paper_lists_versions_newest_first() {
    let f = FixtureFetch::new();
    let versions = provider(ServerKind::Paper, None)
        .versions(&f)
        .await
        .unwrap();
    let position = |id: &str| versions.iter().position(|v| v.id == id).expect(id);
    assert_eq!(position("26.4.1"), 0);
    assert!(position("26.4.1") < position("26.3"));
    assert!(position("1.21.11") < position("1.13"));
    assert!(position("1.13") < position("1.7.10"));
    for v in &versions {
        let candidate = v.id.contains("-rc") || v.id.contains("-pre");
        assert_eq!(v.stable, !candidate, "{}", v.id);
    }
}

#[tokio::test]
async fn paper_sorts_families_by_number_whatever_order_they_come_in() {
    let f = FixtureFetch::new().with(
        PAPER,
        r#"{"versions":{"1.9":["1.9.4"],"26.3":["26.3","26.3-rc-3"],"1.21":["1.21.11","1.21.9","1.21.10"],"26.4":["26.4.1","26.4"]}}"#,
    );
    let paper = provider(ServerKind::Paper, None);
    let versions = paper.versions(&f).await.unwrap();
    // Inside a family the publisher's order stays.
    assert_eq!(
        ids(&versions),
        [
            "26.4.1",
            "26.4",
            "26.3",
            "26.3-rc-3",
            "1.21.11",
            "1.21.9",
            "1.21.10",
            "1.9.4"
        ]
    );
}

#[tokio::test]
async fn paper_family_that_is_not_a_number_is_a_bad_answer() {
    // A sign is not part of a version number, though `parse` accepts one.
    for family in ["beta", "1.21-pre", "26.", "", "+26.4", "26.+4"] {
        let body = format!(r#"{{"versions":{{"26.4":["26.4.1"],"{family}":["x"]}}}}"#);
        let f = FixtureFetch::new().with(PAPER, &body);
        let result = provider(ServerKind::Paper, None).versions(&f).await;
        assert!(
            matches!(result, Err(Error::BadAnswer { .. })),
            "{family:?}: {result:?}"
        );
    }
}

#[tokio::test]
async fn paper_beta_build_is_test_channel() {
    let f = FixtureFetch::new();
    let builds = provider(ServerKind::Paper, None)
        .builds(&f, "26.4.1")
        .await
        .unwrap();
    assert_eq!(build_ids(&builds), ["90", "89", "88", "87"]);
    let b = &builds[0];
    assert_eq!((b.id.as_str(), b.channel), ("90", Channel::Test));
    assert!(!b.recommended);
}

#[tokio::test]
async fn paper_channels_are_read() {
    let build = |id: u32, channel: &str| {
        format!(
            r#"{{"id":{id},"channel":"{channel}","downloads":{{"server:default":{{"name":"a.jar","size":1,"url":"https://x/a.jar","checksums":{{"sha256":"{}"}}}}}}}}"#,
            "0".repeat(64)
        )
    };
    let url = format!("{PAPER}/versions/26.4.1/builds");
    let body = format!("[{},{}]", build(1, "STABLE"), build(2, "RECOMMENDED"));
    let f = FixtureFetch::new().with(&url, &body);
    let paper = provider(ServerKind::Paper, None);
    let builds = paper.builds(&f, "26.4.1").await.unwrap();
    assert_eq!(build_ids(&builds), ["2", "1"]);
    assert!(builds.iter().all(|b| b.channel == Channel::Stable));
    assert_eq!(
        (builds[0].recommended, builds[1].recommended),
        (true, false)
    );

    let f = FixtureFetch::new().with(&url, &format!("[{}]", build(1, "NEW")));
    assert_bad_answer(paper.builds(&f, "26.4.1").await);
}

#[tokio::test]
async fn paper_plans_the_chosen_build() {
    let f = FixtureFetch::new();
    let p = provider(ServerKind::Paper, None)
        .plan(&f, "26.4.1", "90")
        .await
        .unwrap();
    assert_eq!(p.java_major, 25);
    assert_eq!(p.method, Method::RunJar);
    assert_eq!(p.artifact.file_name, "paper-26.4.1-90.jar");
    assert_eq!(
        p.artifact.hash,
        Some(Hash::Sha256(
            "4fe63c65668d856c61fb827bdeaaad4388b3ef42a5ee7be0b49bf7aebe0dc52d".into()
        ))
    );
    assert_eq!(p.artifact.size, Some(55763721));
    assert_eq!(
        p.artifact.url,
        "https://fill-data.papermc.io/v1/objects/4fe63c65668d856c61fb827bdeaaad4388b3ef42a5ee7be0b49bf7aebe0dc52d/paper-26.4.1-90.jar"
    );
}

#[tokio::test]
async fn paper_takes_java_from_its_own_answer() {
    let f = FixtureFetch::new().with(
        &format!("{PAPER}/versions/26.4.1"),
        r#"{"version":{"java":{"version":{"minimum":26}}}}"#,
    );
    let paper = provider(ServerKind::Paper, None);
    assert_eq!(paper.plan(&f, "26.4.1", "90").await.unwrap().java_major, 26);
    let f = FixtureFetch::new().with(&format!("{PAPER}/versions/26.4.1"), r#"{"version":{}}"#);
    assert_bad_answer(paper.plan(&f, "26.4.1", "90").await);
}

#[tokio::test]
async fn paper_rejects_what_it_does_not_have() {
    let f = FixtureFetch::new();
    let paper = provider(ServerKind::Paper, None);
    assert_unknown_version(paper.builds(&f, "9.9.9").await);
    assert_unknown_version(paper.builds(&f, "26.4.1/../26.4.1").await);
    assert_unknown_version(paper.plan(&f, "..", "90").await);
    assert_unknown_build(paper.plan(&f, "26.4.1", "91").await);
    let f = FixtureFetch::new().with(&format!("{PAPER}/versions/26.4.1/builds"), "[]");
    let result = paper.builds(&f, "26.4.1").await;
    assert!(matches!(result, Err(Error::NoBuild(_))), "{result:?}");
    for body in ["{}", r#"{"versions":{}}"#] {
        let f = FixtureFetch::new().with(PAPER, body);
        assert_bad_answer(paper.versions(&f).await);
    }
}

#[tokio::test]
async fn paper_refuses_file_names_that_are_not_plain() {
    let url = format!("{PAPER}/versions/26.4.1/builds");
    let paper = provider(ServerKind::Paper, None);
    for name in [
        "",
        "..",
        "../a.jar",
        r"..\\a.jar",
        "a/b.jar",
        r"a\\b.jar",
        "C:a.jar",
        "CON.jar",
        "a.jar.",
        "a..jar",
    ] {
        let body = format!(
            r#"[{{"id":1,"channel":"STABLE","downloads":{{"server:default":{{"name":"{name}","size":1,"url":"https://x/a.jar","checksums":{{"sha256":"{}"}}}}}}}}]"#,
            "0".repeat(64)
        );
        let f = FixtureFetch::new().with(&url, &body);
        let result = paper.plan(&f, "26.4.1", "1").await;
        assert!(
            matches!(result, Err(Error::BadAnswer { .. })),
            "{name:?}: {result:?}"
        );
    }
}

// Purpur

#[tokio::test]
async fn purpur_lists_versions_newest_first() {
    let f = FixtureFetch::new();
    let versions = provider(ServerKind::Purpur, None)
        .versions(&f)
        .await
        .unwrap();
    assert_eq!(
        ids(&versions),
        ["26.4.1", "26.4", "26.3", "1.21.1", "1.14.1"]
    );
    assert!(versions.iter().all(|v| v.stable));
}

#[tokio::test]
async fn purpur_lists_only_successful_builds() {
    let f = FixtureFetch::new();
    let purpur = provider(ServerKind::Purpur, None);
    let builds = purpur.builds(&f, "1.21.1").await.unwrap();
    assert_eq!(build_ids(&builds), ["2321", "2319", "2318", "2316"]);
    assert!(builds.iter().all(|b| b.channel == Channel::Stable));
    // Purpur calls its 26.4.1 builds experimental.
    let builds = purpur.builds(&f, "26.4.1").await.unwrap();
    assert_eq!(build_ids(&builds), ["2669", "2668"]);
    assert_eq!(builds[0].channel, Channel::Test);
}

#[tokio::test]
async fn purpur_plans_the_chosen_build() {
    let f = FixtureFetch::new();
    let p = provider(ServerKind::Purpur, None)
        .plan(&f, "26.4.1", "2669")
        .await
        .unwrap();
    assert_eq!(p.java_major, 25);
    assert_eq!(p.method, Method::RunJar);
    assert_eq!(
        p.artifact.url,
        "https://api.purpurmc.org/v2/purpur/26.4.1/2669/download"
    );
    assert_eq!(p.artifact.file_name, "purpur-26.4.1-2669.jar");
    assert_eq!(
        p.artifact.hash,
        Some(Hash::Md5("f2dff1e34763fa1170247b1c24629340".into()))
    );
    assert_eq!(p.artifact.size, None);
}

#[tokio::test]
async fn purpur_rejects_what_it_does_not_have() {
    let f = FixtureFetch::new();
    let purpur = provider(ServerKind::Purpur, None);
    assert_unknown_version(purpur.builds(&f, "9.9.9").await);
    assert_unknown_version(purpur.builds(&f, "1.21.1?x=").await);
    assert_unknown_build(purpur.plan(&f, "26.4.1", "9999").await);
    assert_unknown_build(purpur.plan(&f, "26.4.1", "../2669").await);
    // A failed build has no file.
    assert_unknown_build(purpur.plan(&f, "1.21.1", "2317").await);
}

#[tokio::test]
async fn broken_purpur_answers_are_errors() {
    let purpur = provider(ServerKind::Purpur, None);
    for body in ["{}", r#"{"versions":[]}"#] {
        let f = FixtureFetch::new().with(PURPUR, body);
        assert_bad_answer(purpur.versions(&f).await);
    }
    let url = format!("{PURPUR}/26.4.1?detailed=true");
    let f = FixtureFetch::new().with(&url, r#"{"builds":{"all":["2669"]}}"#);
    assert_bad_answer(purpur.builds(&f, "26.4.1").await);
    let f = FixtureFetch::new().with(&url, r#"{"builds":{"all":[]}}"#);
    let result = purpur.builds(&f, "26.4.1").await;
    assert!(matches!(result, Err(Error::NoBuild(_))), "{result:?}");
    for body in [
        r#"{"version":"26.4.1","build":"2669","result":"SUCCESS","md5":null}"#,
        r#"{"version":"26.4.1","build":"2668","result":"SUCCESS","md5":"f2dff1e34763fa1170247b1c24629340"}"#,
        r#"{"version":"26.4.1","build":"2669","result":"SUCCESS","md5":"f2df"}"#,
    ] {
        let f = FixtureFetch::new().with(&format!("{PURPUR}/26.4.1/2669"), body);
        assert_bad_answer(purpur.plan(&f, "26.4.1", "2669").await);
    }
}

// Arclight

#[tokio::test]
async fn arclight_lists_the_loaders_versions_newest_first() {
    let f = FixtureFetch::new();
    let versions = arclight(ArclightLoader::Forge).versions(&f).await.unwrap();
    assert_eq!(ids(&versions), ["26.1.2", "1.21.1", "1.20.1"]);
    assert!(versions.iter().all(|v| v.stable));
    let versions = arclight(ArclightLoader::Fabric).versions(&f).await.unwrap();
    assert_eq!(ids(&versions), ["26.1.2", "1.21.11", "1.21.1"]);
}

#[tokio::test]
async fn arclight_snapshot_is_test_channel() {
    let f = FixtureFetch::new();
    let forge = arclight(ArclightLoader::Forge);
    let builds = forge.builds(&f, "26.1.2").await.unwrap();
    assert_eq!(builds[0].id, "1.1.0-SNAPSHOT-9e3febe");
    assert_eq!(builds[0].channel, Channel::Test);
    let builds = forge.builds(&f, "1.20.1").await.unwrap();
    assert_eq!(builds[0].id, "1.0.6");
    assert_eq!(builds[0].channel, Channel::Stable);
    assert_eq!(build_ids(&builds), ["1.0.6", "1.0.5"]);
}

#[tokio::test]
async fn arclight_loader_without_that_version() {
    let f = FixtureFetch::new();
    let fabric = arclight(ArclightLoader::Fabric);
    let versions = fabric.versions(&f).await.unwrap();
    assert!(!ids(&versions).contains(&"1.20.1"));
    assert_unknown_version(fabric.builds(&f, "1.20.1").await);
    assert_unknown_version(fabric.plan(&f, "1.20.1", "1.0.6").await);
}

#[tokio::test]
async fn arclight_plans_the_loaders_jar() {
    let f = FixtureFetch::new();
    let p = arclight(ArclightLoader::NeoForge)
        .plan(&f, "26.1.2", "1.1.0-SNAPSHOT-9e3febe")
        .await
        .unwrap();
    assert_eq!(p.java_major, 25);
    assert_eq!(p.method, Method::RunJar);
    assert_eq!(
        p.artifact.file_name,
        "arclight-neoforge-26.1.2-1.1.0-SNAPSHOT-9e3febe.jar"
    );
    assert_eq!(
        p.artifact.url,
        "https://github.com/IzzelAliz/Arclight/releases/download/Dipper/1.1.0-SNAPSHOT/arclight-neoforge-26.1.2-1.1.0-SNAPSHOT-9e3febe.jar"
    );
    assert_eq!(
        p.artifact.hash,
        Some(Hash::Sha256(
            "ad0e8dd04acfa58f799b1809e1010a4ca464e55164a44938a3d29f39b1bec2ee".into()
        ))
    );
    assert_eq!(p.artifact.size, Some(10663347));
}

#[tokio::test]
async fn arclight_old_assets_have_no_digest() {
    let f = FixtureFetch::new();
    let p = arclight(ArclightLoader::Forge)
        .plan(&f, "1.20.1", "1.0.6")
        .await
        .unwrap();
    assert_eq!(p.java_major, 17);
    assert_eq!(p.artifact.hash, None);
    assert_eq!(p.artifact.size, Some(5725384));
}

#[tokio::test]
async fn arclight_rejects_what_it_does_not_have() {
    let f = FixtureFetch::new();
    let forge = arclight(ArclightLoader::Forge);
    assert_unknown_build(forge.plan(&f, "26.1.2", "1.0.6").await);
    let result = provider(ServerKind::Arclight, None).versions(&f).await;
    assert!(matches!(result, Err(Error::MissingLoader)), "{result:?}");
}

#[tokio::test]
async fn broken_arclight_answers_are_errors() {
    let forge = arclight(ArclightLoader::Forge);
    for body in [
        "{}",
        "[]",
        r#"{"message":"API rate limit exceeded"}"#,
        r#"[{"draft":false,"prerelease":false}]"#,
        r#"[{"draft":false,"prerelease":false,"assets":[]}]"#,
    ] {
        let f = FixtureFetch::new().with(ARCLIGHT, body);
        assert_bad_answer(forge.versions(&f).await);
        assert_bad_answer(forge.builds(&f, "1.20.1").await);
    }
    let release = |name: &str, digest: &str| {
        format!(
            r#"[{{"draft":false,"prerelease":false,"assets":[{{"name":"{name}","size":1,"digest":{digest},"browser_download_url":"https://x/a.jar"}}]}}]"#
        )
    };
    for (name, digest) in [
        ("arclight-forge-1.20.1-../../a.jar", "null"),
        (r"arclight-forge-1.20.1-..\\a.jar", "null"),
        ("arclight-forge-1.20.1-1.jar", r#""sha256:12""#),
        ("arclight-forge-1.20.1-1.jar", r#""sha512:12""#),
    ] {
        let build = name
            .trim_start_matches("arclight-forge-1.20.1-")
            .trim_end_matches(".jar")
            .replace(r"\\", r"\");
        let f = FixtureFetch::new().with(ARCLIGHT, &release(name, digest));
        let result = forge.plan(&f, "1.20.1", &build).await;
        assert!(
            matches!(result, Err(Error::BadAnswer { .. })),
            "{name}: {result:?}"
        );
    }
}

#[tokio::test]
async fn arclight_skips_drafts() {
    let f = FixtureFetch::new().with(
        ARCLIGHT,
        r#"[{"draft":true,"prerelease":false,"assets":[{"name":"arclight-forge-1.20.1-2.jar","size":1,"digest":null,"browser_download_url":"https://x/a.jar"}]},
            {"draft":false,"prerelease":false,"assets":[{"name":"arclight-forge-1.20.1-1.jar","size":1,"digest":null,"browser_download_url":"https://x/a.jar"}]}]"#,
    );
    let builds = arclight(ArclightLoader::Forge)
        .builds(&f, "1.20.1")
        .await
        .unwrap();
    assert_eq!(build_ids(&builds), ["1"]);
}

/// A page of releases holding one Forge jar per game version.
fn arclight_page(games: impl IntoIterator<Item = String>) -> String {
    let releases: Vec<String> = games
        .into_iter()
        .map(|game| {
            format!(
                r#"{{"draft":false,"prerelease":false,"assets":[{{"name":"arclight-forge-{game}-1.jar","size":1,"digest":null,"browser_download_url":"https://x/a.jar"}}]}}"#
            )
        })
        .collect();
    format!("[{}]", releases.join(","))
}

/// A page as long as GitHub gives.
fn full_page(major: u32) -> String {
    arclight_page((0..100).map(|minor| format!("{major}.{minor}")))
}

#[tokio::test]
async fn arclight_reads_on_past_a_full_page() {
    let f = FixtureFetch::new().with(ARCLIGHT, &full_page(30)).with(
        &format!("{ARCLIGHT}&page=2"),
        &arclight_page(["1.14".to_string()]),
    );
    let forge = arclight(ArclightLoader::Forge);
    let versions = forge.versions(&f).await.unwrap();
    assert_eq!(versions.len(), 101);
    assert_eq!(versions.last().unwrap().id, "1.14");
    assert_eq!(build_ids(&forge.builds(&f, "1.14").await.unwrap()), ["1"]);
}

#[tokio::test]
async fn arclight_stops_after_ten_pages() {
    let mut f = FixtureFetch::new().with(ARCLIGHT, &full_page(30));
    for page in 2..=10 {
        f = f.with(&format!("{ARCLIGHT}&page={page}"), &full_page(30 + page));
    }
    // An eleventh page would not be found.
    let versions = arclight(ArclightLoader::Forge).versions(&f).await.unwrap();
    assert_eq!(versions.len(), 1000);
}

#[tokio::test]
async fn arclight_page_that_fails_is_not_left_out() {
    let f = FixtureFetch::new().with(ARCLIGHT, &full_page(30));
    let result = arclight(ArclightLoader::Forge).versions(&f).await;
    assert!(matches!(result, Err(Error::HttpStatus(404))), "{result:?}");
}

#[tokio::test]
async fn arclight_lists_a_build_once_when_pages_shift() {
    // A release published between the two requests pushes the last release of
    // the first page onto the second.
    let f = FixtureFetch::new().with(ARCLIGHT, &full_page(30)).with(
        &format!("{ARCLIGHT}&page=2"),
        &arclight_page(["30.99".to_string(), "1.14".to_string()]),
    );
    let forge = arclight(ArclightLoader::Forge);
    assert_eq!(build_ids(&forge.builds(&f, "30.99").await.unwrap()), ["1"]);
    assert_eq!(forge.versions(&f).await.unwrap().len(), 101);
}

// The rest

#[test]
fn default_build_prefers_stable() {
    let build = |id: &str, channel, recommended| Build {
        id: id.into(),
        channel,
        recommended,
    };
    let test = build("3", Channel::Test, false);
    let stable = build("2", Channel::Stable, false);
    let older = build("1", Channel::Stable, false);
    let recommended = build("0", Channel::Stable, true);
    assert_eq!(
        default_build(&[test.clone(), stable.clone(), older.clone()]).id,
        "2"
    );
    assert_eq!(
        default_build(&[test.clone(), stable, older, recommended]).id,
        "0"
    );
    assert_eq!(default_build(&[test]).id, "3");
}

#[tokio::test]
async fn kinds_without_a_provider_yet_say_so() {
    let f = FixtureFetch::new();
    for kind in [
        ServerKind::Fabric,
        ServerKind::Forge,
        ServerKind::NeoForge,
        ServerKind::Quilt,
        ServerKind::Spigot,
    ] {
        let p = provider(kind, None);
        let unsupported = |e: &Error| matches!(e, Error::Unsupported(k) if *k == kind);
        assert!(unsupported(&p.versions(&f).await.unwrap_err()));
        assert!(unsupported(&p.builds(&f, "26.4.1").await.unwrap_err()));
        assert!(unsupported(&p.plan(&f, "26.4.1", "1").await.unwrap_err()));
    }
}
