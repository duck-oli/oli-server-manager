//! The server kinds, against answers cut from the real ones of 2026-12-26.

use std::collections::HashMap;

use async_trait::async_trait;
use mcsm_core::http::{Fetch, Hash};
use mcsm_core::model::{ArclightLoader, ServerKind};
use mcsm_core::provider::{
    Build, Channel, GameVersion, InstallPlan, LaunchDetect, Method, Provider, default_build,
    mojang_java, neoforge_game, provider,
};
use mcsm_core::{Error, Result};

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const PAPER: &str = "https://fill.papermc.io/v3/projects/paper";
const PURPUR: &str = "https://api.purpurmc.org/v2/purpur";
const ARCLIGHT: &str = "https://api.github.com/repos/IzzelAliz/Arclight/releases?per_page=100";
const FABRIC: &str = "https://meta.fabricmc.net/v2/versions";
const FABRIC_INSTALLER: &str =
    "https://maven.fabricmc.net/net/fabricmc/fabric-installer/2.0.1/fabric-installer-2.0.1.jar";
const QUILT: &str = "https://meta.quiltmc.org/v3/versions";
const FORGE_METADATA: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/maven-metadata.json";
const FORGE_PROMOTIONS: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";
const FORGE_MAVEN: &str = "https://maven.minecraftforge.net/net/minecraftforge/forge";
const NEOFORGE: &str =
    "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge";
const NEOFORGE_MAVEN: &str = "https://maven.neoforged.net/releases/net/neoforged/neoforge";
const SPIGOT: &str = "https://hub.spigotmc.org/versions/";

fn forge_installer(version: &str) -> String {
    format!("{FORGE_MAVEN}/{version}/forge-{version}-installer.jar")
}

fn neoforge_installer(version: &str) -> String {
    format!("{NEOFORGE_MAVEN}/{version}/neoforge-{version}-installer.jar")
}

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
        for (meta, name) in [(FABRIC, "fabric"), (QUILT, "quilt")] {
            for list in ["game", "loader", "installer"] {
                add(format!("{meta}/{list}"), &format!("{name}_{list}.json"));
            }
        }
        add(
            format!("{FABRIC_INSTALLER}.sha256"),
            "fabric_installer_2.0.1.sha256",
        );
        add(FORGE_METADATA.into(), "forge_metadata.json");
        add(FORGE_PROMOTIONS.into(), "forge_promotions.json");
        for (version, file) in [
            ("26.4.1-68.0.2", "forge_26.4.1-68.0.2.sha256"),
            (
                "1.7.10-10.13.4.1614-1.7.10",
                "forge_1.7.10-10.13.4.1614.sha256",
            ),
        ] {
            add(format!("{}.sha256", forge_installer(version)), file);
        }
        add(NEOFORGE.into(), "neoforge_versions.json");
        for version in ["26.4.1.5-beta", "21.1.268"] {
            add(
                format!("{}.sha256", neoforge_installer(version)),
                &format!("neoforge_{version}.sha256"),
            );
        }
        add(SPIGOT.into(), "spigot_index.html");
        for game in ["26.4.1", "1.12.2", "1.8"] {
            add(
                format!("{SPIGOT}{game}.json"),
                &format!("spigot_{game}.json"),
            );
        }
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
        let answer = self.0.get(url).cloned();
        answer.ok_or_else(|| Error::Request(format!("unexpected POST to {url}")))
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
            "1.21.1",
            "1.20.1",
            "1.17.1",
            "1.12.2",
            "1.7.10",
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
async fn vanilla_cuts_old_versions_without_the_row_of_the_first_server() {
    let row = |id: &str, kind: &str| {
        format!(r#"{{"id":"{id}","type":"{kind}","url":"https://x/{id}.json"}}"#)
    };
    // The 1.2.5 row is broken: it has no address.
    let body = format!(
        r#"{{"versions":[{},{},{},{{"id":"1.2.5","type":"release"}},{},{},{}]}}"#,
        row("1.3", "release"),
        row("12w30a", "snapshot"),
        row("12w15a", "snapshot"),
        row("1.2.4", "release"),
        row("11w50a", "snapshot"),
        row("1.0", "release"),
    );
    let f = FixtureFetch::new().with(MANIFEST, &body);
    let versions = provider(ServerKind::Vanilla, None)
        .versions(&f)
        .await
        .unwrap();
    assert_eq!(ids(&versions), ["1.3", "12w30a", "12w15a"]);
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

/// What a server needs of Mojang's answer does not hang on what it says of the game.
#[tokio::test]
async fn a_strange_word_on_the_game_does_not_stop_what_a_server_needs() {
    let body = r#"{"id":"26.4.1","downloads":{"client":"junk"},"javaVersion":{"majorVersion":25}}"#;
    let f = FixtureFetch::new().with(URL_26_4_1, body);
    assert_eq!(mojang_java(&f, "26.4.1").await.unwrap(), 25);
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
async fn paper_skips_a_family_that_is_not_a_number() {
    let paper = provider(ServerKind::Paper, None);
    // A sign is not part of a version number, though `parse` accepts one.
    for family in ["beta", "1.21-pre", "26.", "", "+26.4", "26.+4"] {
        let body = format!(r#"{{"versions":{{"26.4":["26.4.1"],"{family}":["x"]}}}}"#);
        let f = FixtureFetch::new().with(PAPER, &body);
        let versions = paper.versions(&f).await.unwrap();
        assert_eq!(ids(&versions), ["26.4.1"], "{family:?}");

        // With no other family there is nothing to list.
        let body = format!(r#"{{"versions":{{"{family}":["x"]}}}}"#);
        let f = FixtureFetch::new().with(PAPER, &body);
        assert_bad_answer(paper.versions(&f).await);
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

#[tokio::test]
async fn a_file_name_may_hold_two_dots() {
    let url = format!("{PAPER}/versions/26.4.1/builds");
    let body = format!(
        r#"[{{"id":1,"channel":"STABLE","downloads":{{"server:default":{{"name":"a..b.jar","size":1,"url":"https://x/a.jar","checksums":{{"sha256":"{}"}}}}}}}}]"#,
        "0".repeat(64)
    );
    let f = FixtureFetch::new().with(&url, &body);
    let paper = provider(ServerKind::Paper, None);
    paper.plan(&f, "26.4.1", "1").await.unwrap();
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
async fn every_kind_has_a_provider() {
    let f = FixtureFetch::new();
    for kind in [
        ServerKind::Vanilla,
        ServerKind::Fabric,
        ServerKind::Forge,
        ServerKind::NeoForge,
        ServerKind::Quilt,
        ServerKind::Paper,
        ServerKind::Spigot,
        ServerKind::Purpur,
        ServerKind::Arclight,
    ] {
        let p = provider(kind, Some(ArclightLoader::Forge));
        let versions = p.versions(&f).await.unwrap();
        assert!(!versions.is_empty(), "{kind:?}");
    }
}

// Fabric

fn installer(launch: LaunchDetect, args: &[&str]) -> Method {
    Method::Installer {
        args: args.iter().map(|a| a.to_string()).collect(),
        launch,
    }
}

#[tokio::test]
async fn fabric_lists_games_and_loaders() {
    let f = FixtureFetch::new();
    let fabric = provider(ServerKind::Fabric, None);
    let versions = fabric.versions(&f).await.unwrap();
    assert_eq!(
        ids(&versions),
        [
            "26.4.1",
            "26.4.1-rc-4",
            "26.4",
            "1.21.1",
            "1.14",
            "1.14 Pre-Release 5"
        ]
    );
    assert!(versions[0].stable);
    assert!(!versions[1].stable);
    let builds = fabric.builds(&f, "26.4.1").await.unwrap();
    assert_eq!(
        build_ids(&builds),
        ["0.20.1", "0.20.0", "0.19.5", "0.10.6+build.214"]
    );
    // Fabric calls only the loader to take "stable"; the older ones are no
    // trial versions for that.
    assert!(builds.iter().all(|b| b.channel == Channel::Stable));
    assert_eq!(default_build(&builds).id, "0.20.1");
    assert_eq!(builds.iter().filter(|b| b.recommended).count(), 1);
}

#[tokio::test]
async fn fabric_plans_the_installer() {
    let f = FixtureFetch::new();
    let p = provider(ServerKind::Fabric, None)
        .plan(&f, "26.4.1", "0.20.1")
        .await
        .unwrap();
    assert_eq!(p.java_major, 25);
    assert_eq!(
        p.method,
        Method::Installer {
            launch: LaunchDetect::Jar("fabric-server-launch.jar".into()),
            args: [
                "server",
                "-dir",
                ".",
                "-mcversion",
                "26.4.1",
                "-loader",
                "0.20.1",
                "-downloadMinecraft"
            ]
            .map(String::from)
            .to_vec()
        }
    );
    assert_eq!(p.artifact.url, FABRIC_INSTALLER);
    assert_eq!(p.artifact.file_name, "fabric-installer-2.0.1.jar");
    assert_eq!(
        p.artifact.hash,
        Some(Hash::Sha256(
            "156f5daf48d3a50157c79259cb5221ccb775a19ce7ccfb2ebc4c4284e2715f71".into()
        ))
    );
    assert_eq!(p.artifact.size, None);
}

#[tokio::test]
async fn fabric_and_quilt_refuse_what_is_not_in_their_lists() {
    let f = FixtureFetch::new();
    for (kind, loader) in [
        (ServerKind::Fabric, "0.20.1"),
        (ServerKind::Quilt, "0.30.2"),
    ] {
        let p = provider(kind, None);
        assert_unknown_version(p.builds(&f, "9.9.9").await);
        assert_unknown_version(p.plan(&f, "9.9.9", loader).await);
        assert_unknown_version(p.plan(&f, "26.4.1 --install-dir=x", loader).await);
        assert_unknown_build(p.plan(&f, "26.4.1", "9.9.9").await);
        assert_unknown_build(p.plan(&f, "26.4.1", &format!("{loader} -dir x")).await);
    }
}

#[tokio::test]
async fn fabric_and_quilt_skip_entries_that_would_be_read_as_options() {
    let games = r#"[{"version":"-dir","stable":true},{"version":"","stable":true},{"version":"26.4.1","stable":true}]"#;
    let loaders = r#"[{"version":"-x","stable":false},{"version":"a\nb","stable":false},{"version":"0.20.1","stable":true}]"#;
    for (kind, meta) in [(ServerKind::Fabric, FABRIC), (ServerKind::Quilt, QUILT)] {
        let f = FixtureFetch::new()
            .with(&format!("{meta}/game"), games)
            .with(&format!("{meta}/loader"), loaders);
        let p = provider(kind, None);
        assert_eq!(ids(&p.versions(&f).await.unwrap()), ["26.4.1"]);
        assert_eq!(
            build_ids(&p.builds(&f, "26.4.1").await.unwrap()),
            ["0.20.1"]
        );
        assert_unknown_version(p.plan(&f, "-dir", "0.20.1").await);
        assert_unknown_build(p.plan(&f, "26.4.1", "-x").await);
    }
}

#[tokio::test]
async fn broken_fabric_and_quilt_answers_are_errors() {
    for (kind, meta, loader) in [
        (ServerKind::Fabric, FABRIC, "0.20.1"),
        (ServerKind::Quilt, QUILT, "0.30.2"),
    ] {
        let p = provider(kind, None);
        for body in ["<html></html>", "{}", "[]", r#"[{}]"#] {
            let f = FixtureFetch::new().with(&format!("{meta}/game"), body);
            assert_bad_answer(p.versions(&f).await);
            assert_bad_answer(p.builds(&f, "26.4.1").await);
            let f = FixtureFetch::new().with(&format!("{meta}/loader"), body);
            assert_bad_answer(p.builds(&f, "26.4.1").await);
            assert_bad_answer(p.plan(&f, "26.4.1", loader).await);
            let f = FixtureFetch::new().with(&format!("{meta}/installer"), body);
            assert_bad_answer(p.plan(&f, "26.4.1", loader).await);
        }
    }
}

#[tokio::test]
async fn fabric_checks_the_installers_address_and_checksum() {
    let fabric = provider(ServerKind::Fabric, None);
    for url in [
        "http://maven.fabricmc.net/fabric-installer-2.0.1.jar",
        "https://maven.fabricmc.net/",
        "https://maven.fabricmc.net/CON.jar",
    ] {
        let body = format!(r#"[{{"url":"{url}","version":"2.0.1","stable":true}}]"#);
        let f = FixtureFetch::new().with(&format!("{FABRIC}/installer"), &body);
        assert_bad_answer(fabric.plan(&f, "26.4.1", "0.20.1").await);
    }
    let sidecar = format!("{FABRIC_INSTALLER}.sha256");
    let hex = "a".repeat(64);
    for body in [
        "",
        "<html></html>",
        &"a".repeat(40),
        &"g".repeat(64),
        &format!("{hex}  fabric-installer-2.0.1.jar"),
    ] {
        let f = FixtureFetch::new().with(&sidecar, body);
        assert_bad_answer(fabric.plan(&f, "26.4.1", "0.20.1").await);
    }
    let f = FixtureFetch::new().with(&sidecar, &format!("{hex}\r\n"));
    let p = fabric.plan(&f, "26.4.1", "0.20.1").await.unwrap();
    assert_eq!(p.artifact.hash, Some(Hash::Sha256(hex)));
}

#[tokio::test]
async fn fabric_takes_the_stable_installer() {
    let newer = "https://maven.fabricmc.net/fabric-installer-3.0.0.jar";
    let body = format!(
        r#"[{{"url":"{newer}","version":"3.0.0","stable":false}},{{"url":"{FABRIC_INSTALLER}","version":"2.0.1","stable":true}}]"#
    );
    let f = FixtureFetch::new().with(&format!("{FABRIC}/installer"), &body);
    let fabric = provider(ServerKind::Fabric, None);
    let p = fabric.plan(&f, "26.4.1", "0.20.1").await.unwrap();
    assert_eq!(p.artifact.url, FABRIC_INSTALLER);
}

// Quilt

#[tokio::test]
async fn quilt_beta_loader_is_test_channel() {
    let f = FixtureFetch::new();
    let builds = provider(ServerKind::Quilt, None)
        .builds(&f, "26.4.1")
        .await
        .unwrap();
    let beta = builds.iter().find(|b| b.id == "0.31.0-beta.9").unwrap();
    assert_eq!(beta.channel, Channel::Test);
    // Quilt's list is not in order: 0.30.2 sits among the 0.31.0 betas.
    assert_eq!(
        build_ids(&builds),
        [
            "0.31.0-beta.9",
            "0.31.0-beta.8",
            "0.31.0-beta.5",
            "0.30.2",
            "0.30.2-beta.1",
            "0.30.1"
        ]
    );
    assert_eq!(default_build(&builds).id, "0.30.2");
}

#[tokio::test]
async fn quilt_plans_the_installer() {
    let f = FixtureFetch::new();
    let quilt = provider(ServerKind::Quilt, None);
    let versions = quilt.versions(&f).await.unwrap();
    assert_eq!(
        ids(&versions),
        ["26.4.1", "26.4.1-rc-4", "26.4", "1.21.1", "1.14.4"]
    );
    let p = quilt.plan(&f, "26.4.1", "0.31.0-beta.9").await.unwrap();
    assert_eq!(p.java_major, 25);
    assert_eq!(
        p.method,
        installer(
            LaunchDetect::Jar("quilt-server-launch.jar".into()),
            &[
                "install",
                "server",
                "26.4.1",
                "0.31.0-beta.9",
                "--install-dir=.",
                "--download-server"
            ]
        )
    );
    assert_eq!(
        p.artifact.url,
        "https://maven.quiltmc.org/repository/release/org/quiltmc/quilt-installer/0.15.1/quilt-installer-0.15.1.jar"
    );
    assert_eq!(p.artifact.file_name, "quilt-installer-0.15.1.jar");
    assert_eq!(
        p.artifact.hash,
        Some(Hash::Sha1(
            "e4c4e80c91c94d999ffe3468ec2043792b841051".into()
        ))
    );
    assert_eq!(p.artifact.size, Some(8734533));
}

#[tokio::test]
async fn quilt_checks_the_installers_address_and_checksum() {
    let quilt = provider(ServerKind::Quilt, None);
    for (url, sha1) in [
        ("http://x/a.jar", "a".repeat(40)),
        ("https://x/a.jar", "a".repeat(64)),
    ] {
        let body = format!(
            r#"[{{"version":"0.15.1","url":"{url}","file_size":1,"hashes":{{"sha1":"{sha1}"}}}}]"#
        );
        let f = FixtureFetch::new().with(&format!("{QUILT}/installer"), &body);
        assert_bad_answer(quilt.plan(&f, "26.4.1", "0.30.2").await);
    }
}

// Forge

#[tokio::test]
async fn forge_starts_at_1_7_10() {
    let f = FixtureFetch::new();
    let forge = provider(ServerKind::Forge, None);
    let versions = forge.versions(&f).await.unwrap();
    assert_eq!(ids(&versions), ["26.4.1", "26.1.2", "1.12.2", "1.7.10"]);
    assert!(versions.iter().all(|v| v.stable));
    assert_unknown_version(forge.builds(&f, "1.7.2").await);
    assert_unknown_version(forge.builds(&f, "1.7.10_pre4").await);
    let builds = forge.builds(&f, "1.7.10").await.unwrap();
    assert_eq!(
        build_ids(&builds),
        ["10.13.4.1614", "10.13.1.1210", "10.13.0.1150"]
    );
    // The addresses keep the publisher's whole version string.
    let p = forge.plan(&f, "1.7.10", "10.13.4.1614").await.unwrap();
    assert_eq!(p.java_major, 8);
    assert_eq!(
        p.artifact.url,
        forge_installer("1.7.10-10.13.4.1614-1.7.10")
    );
    assert_eq!(
        p.artifact.file_name,
        "forge-1.7.10-10.13.4.1614-1.7.10-installer.jar"
    );
}

#[tokio::test]
async fn forge_marks_the_recommended_build() {
    let f = FixtureFetch::new();
    let forge = provider(ServerKind::Forge, None);
    let builds = forge.builds(&f, "26.1.2").await.unwrap();
    assert_eq!(default_build(&builds).id, "64.1.8");
    assert!(default_build(&builds).recommended);
    // The recommended one need not be the newest.
    let builds = forge.builds(&f, "1.12.2").await.unwrap();
    assert_eq!(build_ids(&builds), ["14.23.5.2864", "14.23.5.2859"]);
    assert_eq!(default_build(&builds).id, "14.23.5.2859");
    // 26.4.1 has none yet.
    let builds = forge.builds(&f, "26.4.1").await.unwrap();
    assert_eq!(build_ids(&builds), ["68.0.2", "68.0.1", "68.0.0"]);
    assert!(builds.iter().all(|b| !b.recommended));
    assert!(builds.iter().all(|b| b.channel == Channel::Stable));
}

#[tokio::test]
async fn forge_plans_the_installer() {
    let f = FixtureFetch::new();
    let p = provider(ServerKind::Forge, None)
        .plan(&f, "26.4.1", "68.0.2")
        .await
        .unwrap();
    assert_eq!(p.java_major, 25);
    assert_eq!(
        p.method,
        installer(LaunchDetect::ForgeLike, &["--installServer"])
    );
    assert_eq!(p.artifact.url, forge_installer("26.4.1-68.0.2"));
    assert_eq!(p.artifact.file_name, "forge-26.4.1-68.0.2-installer.jar");
    assert_eq!(
        p.artifact.hash,
        Some(Hash::Sha256(
            "9a789a9b950ba20b86dfd74e2d3e064206cd5be2f91bf801db9e7bbe411f7712".into()
        ))
    );
    assert_eq!(p.artifact.size, None);
}

#[tokio::test]
async fn forge_refuses_what_is_not_in_its_list() {
    let f = FixtureFetch::new();
    let forge = provider(ServerKind::Forge, None);
    assert_unknown_version(forge.builds(&f, "9.9.9").await);
    assert_unknown_version(forge.plan(&f, "1.7.2", "10.12.2.1161").await);
    assert_unknown_build(forge.plan(&f, "26.4.1", "68.0.9").await);
    assert_unknown_build(forge.plan(&f, "26.4.1", "26.4.1-68.0.2").await);
    assert_unknown_build(forge.plan(&f, "26.4.1", "68.0.2/../x").await);
}

#[tokio::test]
async fn forge_skips_versions_no_rule_covers() {
    let f = FixtureFetch::new().with(
        FORGE_METADATA,
        r#"{"26.4.1":["junk","26.4.1","26.4.1-","26.4.1-x","26.4.1-+1.0","26.3-68.0.9","26.4.1-68.0.3-a/b","26.4.1-68.0.2","26.4.1-68.0.2"],"26.3":["junk"],"latest":["latest-1.0"]}"#,
    );
    let forge = provider(ServerKind::Forge, None);
    assert_eq!(ids(&forge.versions(&f).await.unwrap()), ["26.4.1"]);
    assert_eq!(
        build_ids(&forge.builds(&f, "26.4.1").await.unwrap()),
        ["68.0.2"]
    );
    let result = forge.builds(&f, "26.3").await;
    assert!(matches!(result, Err(Error::NoBuild(_))), "{result:?}");
}

#[tokio::test]
async fn broken_forge_answers_are_errors() {
    let forge = provider(ServerKind::Forge, None);
    for body in [
        "<html></html>",
        "{}",
        "[]",
        r#"{"26.4.1":"68.0.2"}"#,
        r#"{"26.4.1":[]}"#,
    ] {
        let f = FixtureFetch::new().with(FORGE_METADATA, body);
        assert_bad_answer(forge.versions(&f).await);
    }
    for body in ["<html></html>", "{}", r#"{"promos":[]}"#] {
        let f = FixtureFetch::new().with(FORGE_PROMOTIONS, body);
        assert_bad_answer(forge.builds(&f, "26.4.1").await);
    }
    let sidecar = format!("{}.sha256", forge_installer("26.4.1-68.0.2"));
    for body in ["", &"a".repeat(40)] {
        let f = FixtureFetch::new().with(&sidecar, body);
        assert_bad_answer(forge.plan(&f, "26.4.1", "68.0.2").await);
    }
    // A build whose checksum is not there cannot be installed unchecked.
    let result = forge.plan(&FixtureFetch::new(), "26.4.1", "68.0.1").await;
    assert!(matches!(result, Err(Error::HttpStatus(404))), "{result:?}");
}

/// As the newest one for 1.12.2.
#[tokio::test]
async fn a_forge_build_with_only_a_sha1_is_checked_by_that() {
    let forge = provider(ServerKind::Forge, None);
    let installer = forge_installer("26.4.1-68.0.1");
    let sha1 = "a1".repeat(20);
    let f = FixtureFetch::new().with(&format!("{installer}.sha1"), &sha1);
    let plan = forge.plan(&f, "26.4.1", "68.0.1").await.unwrap();
    assert_eq!(plan.artifact.hash, Some(Hash::Sha1(sha1)));
    let f = FixtureFetch::new().with(&format!("{installer}.sha1"), "none");
    assert_bad_answer(forge.plan(&f, "26.4.1", "68.0.1").await);
    // One that is there and is none is not made up for by the other.
    let f = f.with(&format!("{installer}.sha256"), "none");
    let f = f.with(&format!("{installer}.sha1"), &"a1".repeat(20));
    assert_bad_answer(forge.plan(&f, "26.4.1", "68.0.1").await);
}

// NeoForge

#[test]
fn neoforge_versions_map_to_game_versions() {
    for (v, g) in [
        ("21.1.268", "1.21.1"),
        ("21.0.167", "1.21"),
        ("20.4.253", "1.20.4"),
        ("21.11.48", "1.21.11"),
        ("26.4.1.5-beta", "26.4.1"),
        ("26.2.0.95", "26.2"),
        ("26.4.0.34-beta", "26.4"),
    ] {
        assert_eq!(neoforge_game(v).as_deref(), Some(g), "{v}");
    }
    for v in [
        "0.25w14craftmine.5-beta",
        "26.1.0.0-alpha.1+snapshot-1",
        "26.4.1.5-rc",
        "26.4.1",
        "21.1",
        "21.1.268.1",
        "+21.1.268",
        "",
    ] {
        assert_eq!(neoforge_game(v), None, "{v}");
    }
}

#[tokio::test]
async fn neoforge_lists_games_and_builds_newest_first() {
    let f = FixtureFetch::new();
    let neoforge = provider(ServerKind::NeoForge, None);
    let versions = neoforge.versions(&f).await.unwrap();
    assert_eq!(
        ids(&versions),
        [
            "26.4.1", "26.4", "26.2", "1.21.11", "1.21.1", "1.21", "1.20.4"
        ]
    );
    assert!(versions.iter().all(|v| v.stable));
    let builds = neoforge.builds(&f, "1.21.1").await.unwrap();
    assert_eq!(build_ids(&builds), ["21.1.268", "21.1.267"]);
    assert!(builds.iter().all(|b| b.channel == Channel::Stable));
}

#[tokio::test]
async fn neoforge_beta_is_test_channel() {
    let f = FixtureFetch::new();
    let builds = provider(ServerKind::NeoForge, None)
        .builds(&f, "26.4.1")
        .await
        .unwrap();
    assert_eq!(build_ids(&builds), ["26.4.1.5-beta", "26.4.1.4-beta"]);
    assert!(builds.iter().all(|b| b.channel == Channel::Test));
}

#[tokio::test]
async fn neoforge_plans_the_installer() {
    let f = FixtureFetch::new();
    let neoforge = provider(ServerKind::NeoForge, None);
    for (game, build, java, hex) in [
        (
            "26.4.1",
            "26.4.1.5-beta",
            25,
            "dc46bd565faaaaba090e622605b532739720dd5fc05ce8a8018dc8efefcbaa1e",
        ),
        (
            "1.21.1",
            "21.1.268",
            21,
            "6e9da1f350ab34b303ebdec2d446389bd176632d84b61f7ba52eb5a80086c8ff",
        ),
    ] {
        let p = neoforge.plan(&f, game, build).await.unwrap();
        assert_eq!(p.java_major, java);
        assert_eq!(
            p.method,
            installer(LaunchDetect::ForgeLike, &["--installServer"])
        );
        assert_eq!(p.artifact.url, neoforge_installer(build));
        assert_eq!(
            p.artifact.file_name,
            format!("neoforge-{build}-installer.jar")
        );
        assert_eq!(p.artifact.hash, Some(Hash::Sha256(hex.into())));
        assert_eq!(p.artifact.size, None);
    }
}

#[tokio::test]
async fn neoforge_refuses_what_is_not_in_its_list() {
    let f = FixtureFetch::new();
    let neoforge = provider(ServerKind::NeoForge, None);
    assert_unknown_version(neoforge.builds(&f, "9.9.9").await);
    assert_unknown_version(
        neoforge
            .plan(&f, "26.1", "26.1.0.0-alpha.1+snapshot-1")
            .await,
    );
    assert_unknown_build(neoforge.plan(&f, "26.4.1", "26.4.1.9").await);
    // A build of another game version.
    assert_unknown_build(neoforge.plan(&f, "26.4.1", "21.1.268").await);
}

#[tokio::test]
async fn broken_neoforge_answers_are_errors() {
    let neoforge = provider(ServerKind::NeoForge, None);
    for body in [
        "<html></html>",
        "{}",
        "[]",
        r#"{"versions":[]}"#,
        r#"{"versions":["junk"]}"#,
    ] {
        let f = FixtureFetch::new().with(NEOFORGE, body);
        assert_bad_answer(neoforge.versions(&f).await);
    }
    let sidecar = format!("{}.sha256", neoforge_installer("26.4.1.5-beta"));
    let f = FixtureFetch::new().with(&sidecar, "not a checksum");
    assert_bad_answer(neoforge.plan(&f, "26.4.1", "26.4.1.5-beta").await);
}

// Spigot

async fn spigot(game: &str) -> InstallPlan {
    let f = FixtureFetch::new();
    let spigot = provider(ServerKind::Spigot, None);
    let builds = spigot.builds(&f, game).await.unwrap();
    spigot.plan(&f, game, &builds[0].id).await.unwrap()
}

#[tokio::test]
async fn spigot_takes_java_from_class_versions() {
    assert_eq!(spigot("26.4.1").await.java_major, 25); // [69, 71]
    assert_eq!(spigot("1.12.2").await.java_major, 8); // [52, 54]
}

#[tokio::test]
async fn spigot_plans_build_tools() {
    let p = spigot("26.4.1").await;
    assert_eq!(
        p.method,
        Method::BuildTools {
            rev: "26.4.1".into(),
            sha256: Some("31af910fd8e490ce3dc9f1d488708751cc9e2ba50f06b008fe171ffaba03d871".into())
        }
    );
    assert_eq!(
        p.artifact.url,
        "https://hub.spigotmc.org/jenkins/job/BuildTools/lastSuccessfulBuild/artifact/target/BuildTools.jar"
    );
    assert_eq!(p.artifact.file_name, "BuildTools.jar");
    assert_eq!(p.artifact.hash, None);
    assert_eq!(p.artifact.size, None);
}

#[tokio::test]
async fn spigot_old_version_names_no_java_and_no_hash() {
    let p = spigot("1.8").await;
    assert_eq!(p.java_major, 8);
    assert_eq!(
        p.method,
        Method::BuildTools {
            rev: "1.8".into(),
            sha256: None
        }
    );
}

#[tokio::test]
async fn spigot_lists_versions_newest_first() {
    let f = FixtureFetch::new();
    let spigot = provider(ServerKind::Spigot, None);
    let versions = spigot.versions(&f).await.unwrap();
    assert_eq!(
        ids(&versions),
        ["26.4.1", "26.4", "1.21.1", "1.14-pre5", "1.12.2", "1.8"]
    );
    for v in &versions {
        assert_eq!(v.stable, v.id != "1.14-pre5", "{}", v.id);
    }
    // One build per version, and it is the version: BuildTools is run with it.
    let builds = spigot.builds(&f, "26.4.1").await.unwrap();
    assert_eq!(build_ids(&builds), ["26.4.1"]);
    assert_eq!(builds[0].channel, Channel::Stable);
    // The name in the version's file is not a build.
    assert_unknown_build(spigot.plan(&f, "26.4.1", "4680").await);
}

#[tokio::test]
async fn spigot_lists_every_build_from_the_index_alone() {
    // No version file is there to be read.
    let listing = r#"<a href="26.4.1.json"><a href="1.14-pre5.json"><a href="4680.json">"#;
    let f = FixtureFetch(HashMap::from([(SPIGOT.to_string(), listing.into())]));
    let spigot = provider(ServerKind::Spigot, None);
    let all = spigot.all_builds(&f).await.unwrap().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(build_ids(&all["26.4.1"]), ["26.4.1"]);
    assert_eq!(all["26.4.1"][0].channel, Channel::Stable);
    assert_eq!(build_ids(&all["1.14-pre5"]), ["1.14-pre5"]);
    assert_eq!(all["1.14-pre5"][0].channel, Channel::Test);
}

#[tokio::test]
async fn spigot_ignores_build_number_files() {
    let listed = |name: &str| format!(r#"<a href="{name}.json">{name}.json</a>"#);
    let index: String = ["4680", "1573k", "latest", "26.4.1", "1.14-pre5", "1.18-rc3"]
        .map(listed)
        .join("\n");
    let f = FixtureFetch::new().with(SPIGOT, &index);
    let spigot = provider(ServerKind::Spigot, None);
    let versions = spigot.versions(&f).await.unwrap();
    assert_eq!(ids(&versions), ["26.4.1", "1.18-rc3", "1.14-pre5"]);
    assert_unknown_version(spigot.builds(&f, "4680").await);
    assert_unknown_version(spigot.plan(&f, "latest", "4666").await);
}

#[tokio::test]
async fn spigot_refuses_what_is_not_in_its_list() {
    let f = FixtureFetch::new();
    let spigot = provider(ServerKind::Spigot, None);
    assert_unknown_version(spigot.builds(&f, "9.9.9").await);
    assert_unknown_version(spigot.plan(&f, "26.4.1 --dev", "4680").await);
    assert_unknown_build(spigot.plan(&f, "26.4.1", "4681").await);
    // Listed, but its file is gone.
    assert_unknown_version(spigot.builds(&f, "1.21.1").await);
}

#[tokio::test]
async fn broken_spigot_answers_are_errors() {
    let spigot = provider(ServerKind::Spigot, None);
    for body in [
        "",
        "<html></html>",
        r#"<a href="latest.json">latest.json</a>"#,
    ] {
        let f = FixtureFetch::new().with(SPIGOT, body);
        assert_bad_answer(spigot.versions(&f).await);
    }
    for body in [
        "<html></html>",
        "{}",
        r#"{"name":""}"#,
        r#"{"name":"1","javaVersions":[]}"#,
        r#"{"name":"1","javaVersions":[44]}"#,
        r#"{"name":"1","javaVersions":[1,71]}"#,
        r#"{"name":"1","javaVersions":"69"}"#,
        r#"{"name":"1","hashes":{}}"#,
        r#"{"name":"1","hashes":{"Spigot":"31af"}}"#,
    ] {
        let f = FixtureFetch::new().with(&format!("{SPIGOT}26.4.1.json"), body);
        assert_bad_answer(spigot.builds(&f, "26.4.1").await);
        assert_bad_answer(spigot.plan(&f, "26.4.1", "26.4.1").await);
    }
}

// Lists with broken rows

#[tokio::test]
async fn vanilla_drops_manifest_rows_that_do_not_fit() {
    let body = format!(
        r#"{{"versions":[null,5,{{"id":"26.5"}},{{"id":"26.4.1","type":"release","url":"{URL_26_4_1}"}}]}}"#
    );
    let f = FixtureFetch::new().with(MANIFEST, &body);
    let vanilla = provider(ServerKind::Vanilla, None);
    assert_eq!(ids(&vanilla.versions(&f).await.unwrap()), ["26.4.1"]);
    assert_eq!(
        vanilla
            .plan(&f, "26.4.1", "26.4.1")
            .await
            .unwrap()
            .java_major,
        25
    );
    assert_unknown_version(vanilla.plan(&f, "26.5", "26.5").await);
}

/// A Paper build as its API lists one.
fn paper_build(id: u32) -> String {
    format!(
        r#"{{"id":{id},"channel":"STABLE","downloads":{{"server:default":{{"name":"a.jar","size":1,"url":"https://x/a.jar","checksums":{{"sha256":"{}"}}}}}}}}"#,
        "0".repeat(64)
    )
}

#[tokio::test]
async fn paper_drops_entries_that_do_not_fit() {
    let paper = provider(ServerKind::Paper, None);
    let f = FixtureFetch::new().with(
        PAPER,
        r#"{"versions":{"26.4":["26.4.1",null,5],"26.3":null,"26.2":"26.2"}}"#,
    );
    assert_eq!(ids(&paper.versions(&f).await.unwrap()), ["26.4.1"]);
    let builds = format!(r#"[null,{{"id":91}},{},"92"]"#, paper_build(90));
    let f = FixtureFetch::new().with(&format!("{PAPER}/versions/26.4.1/builds"), &builds);
    assert_eq!(
        build_ids(&paper.builds(&f, "26.4.1").await.unwrap()),
        ["90"]
    );
    paper.plan(&f, "26.4.1", "90").await.unwrap();
    // The chosen build is the broken one: no other takes its place.
    assert_unknown_build(paper.plan(&f, "26.4.1", "91").await);
}

#[tokio::test]
async fn purpur_drops_entries_that_do_not_fit() {
    let purpur = provider(ServerKind::Purpur, None);
    let f = FixtureFetch::new().with(PURPUR, r#"{"versions":["26.3",null,5,"26.4.1"]}"#);
    assert_eq!(ids(&purpur.versions(&f).await.unwrap()), ["26.4.1", "26.3"]);
    let f = FixtureFetch::new().with(
        &format!("{PURPUR}/26.4.1?detailed=true"),
        r#"{"builds":{"all":[{"build":"2669","result":"SUCCESS","metadata":{}},null,"2670",{"build":"2671"}]}}"#,
    );
    assert_eq!(
        build_ids(&purpur.builds(&f, "26.4.1").await.unwrap()),
        ["2669"]
    );
}

#[tokio::test]
async fn arclight_drops_releases_and_assets_that_do_not_fit() {
    let f = FixtureFetch::new().with(
        ARCLIGHT,
        r#"[null,{"draft":false,"prerelease":false},
            {"draft":false,"prerelease":false,"assets":[null,
                {"name":"arclight-forge-1.20.1-2.jar","digest":null,"browser_download_url":"https://x/a.jar"},
                {"name":"arclight-forge-1.20.1-1.jar","size":1,"digest":null,"browser_download_url":"https://x/a.jar"}]}]"#,
    );
    let forge = arclight(ArclightLoader::Forge);
    assert_eq!(build_ids(&forge.builds(&f, "1.20.1").await.unwrap()), ["1"]);
    // The chosen build is the broken one: no other takes its place.
    assert_unknown_build(forge.plan(&f, "1.20.1", "2").await);
}

#[tokio::test]
async fn arclight_counts_a_full_page_before_dropping_anything() {
    let first = full_page(30).replacen('[', "[null,", 1);
    // 100 entries still, one of them broken.
    let cut = first.find(r#",{"draft""#).unwrap();
    let next = cut + 1 + first[cut + 1..].find(r#",{"draft""#).unwrap();
    let first = format!("{}{}", &first[..cut], &first[next..]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&first).unwrap();
    assert_eq!(rows.len(), 100);
    let f = FixtureFetch::new().with(ARCLIGHT, &first).with(
        &format!("{ARCLIGHT}&page=2"),
        &arclight_page(["1.14".to_string()]),
    );
    let versions = arclight(ArclightLoader::Forge).versions(&f).await.unwrap();
    assert_eq!(versions.len(), 100);
    assert_eq!(versions.last().unwrap().id, "1.14");
}

/// A Quilt installer record.
fn quilt_installer(version: &str, url: &str, sha1: &str) -> String {
    format!(r#"{{"version":"{version}","url":"{url}","file_size":1,"hashes":{{"sha1":"{sha1}"}}}}"#)
}

#[tokio::test]
async fn fabric_and_quilt_drop_rows_that_do_not_fit() {
    let games = r#"[null,{"version":5,"stable":true},{"version":"26.5"},{"version":"26.4.1","stable":true}]"#;
    let loaders = r#"[null,"0.1.0",{"stable":true},{"version":"0.20.1","stable":true}]"#;
    let quilt_url = "https://x/quilt-installer-0.15.1.jar";
    for (kind, meta, installers) in [
        (
            ServerKind::Fabric,
            FABRIC,
            format!(
                r#"[null,{{"url":1,"stable":true}},{{"url":"{FABRIC_INSTALLER}","stable":true}}]"#
            ),
        ),
        (
            ServerKind::Quilt,
            QUILT,
            format!(
                r#"[null,{{"version":"0.16.0"}},{}]"#,
                quilt_installer("0.15.1", quilt_url, &"a".repeat(40))
            ),
        ),
    ] {
        let f = FixtureFetch::new()
            .with(&format!("{meta}/game"), games)
            .with(&format!("{meta}/loader"), loaders)
            .with(&format!("{meta}/installer"), &installers);
        let p = provider(kind, None);
        assert_eq!(ids(&p.versions(&f).await.unwrap()), ["26.4.1"]);
        assert_eq!(
            build_ids(&p.builds(&f, "26.4.1").await.unwrap()),
            ["0.20.1"]
        );
        p.plan(&f, "26.4.1", "0.20.1").await.unwrap();
        assert_unknown_build(p.plan(&f, "26.4.1", "0.1.0").await);
    }
}

#[tokio::test]
async fn forge_drops_entries_that_do_not_fit() {
    let f = FixtureFetch::new()
        .with(
            FORGE_METADATA,
            r#"{"26.4.1":["26.4.1-68.0.2",null,5],"26.3":"26.3-1.0.0","1.12.2":null}"#,
        )
        .with(
            FORGE_PROMOTIONS,
            r#"{"promos":{"1.12.2-recommended":5,"26.4.1-latest":null,"26.4.1-recommended":"68.0.2"}}"#,
        );
    let forge = provider(ServerKind::Forge, None);
    assert_eq!(ids(&forge.versions(&f).await.unwrap()), ["26.4.1"]);
    let builds = forge.builds(&f, "26.4.1").await.unwrap();
    assert_eq!(build_ids(&builds), ["68.0.2"]);
    assert!(builds[0].recommended);
    forge.plan(&f, "26.4.1", "68.0.2").await.unwrap();
}

#[tokio::test]
async fn neoforge_drops_entries_that_do_not_fit() {
    let f = FixtureFetch::new().with(NEOFORGE, r#"{"versions":[null,5,{},[],"21.1.268"]}"#);
    let neoforge = provider(ServerKind::NeoForge, None);
    assert_eq!(ids(&neoforge.versions(&f).await.unwrap()), ["1.21.1"]);
    neoforge.plan(&f, "1.21.1", "21.1.268").await.unwrap();
}

#[tokio::test]
async fn spigot_listing_skips_links_that_are_not_versions() {
    let listing = r#"<a href="../">..</a><a href=".json"></a><a href="1.x.json"></a><a href="26.4.1.json"></a><a href="1.2"#;
    let f = FixtureFetch::new().with(SPIGOT, listing);
    let versions = provider(ServerKind::Spigot, None).versions(&f).await;
    assert_eq!(ids(&versions.unwrap()), ["26.4.1"]);
}

#[tokio::test]
async fn lists_of_which_nothing_fits_are_bad_answers() {
    use ServerKind::*;
    let paper_builds = format!("{PAPER}/versions/26.4.1/builds");
    let purpur_builds = format!("{PURPUR}/26.4.1?detailed=true");
    let fabric = |list: &str| format!("{FABRIC}/{list}");
    let quilt = |list: &str| format!("{QUILT}/{list}");
    let rows = "[null,5,{}]";
    for (kind, url, body) in [
        (Vanilla, MANIFEST.to_string(), r#"{"versions":[null,5,{}]}"#),
        (
            Paper,
            PAPER.to_string(),
            r#"{"versions":{"26.4":null,"26.3":5}}"#,
        ),
        (
            Paper,
            PAPER.to_string(),
            r#"{"versions":{"26.4":[null,5]}}"#,
        ),
        (Purpur, PURPUR.to_string(), r#"{"versions":[null,5]}"#),
        (Arclight, ARCLIGHT.to_string(), rows),
        (Fabric, fabric("game"), rows),
        (Quilt, quilt("game"), rows),
        (Forge, FORGE_METADATA.to_string(), r#"{"26.4.1":[null,5]}"#),
        (NeoForge, NEOFORGE.to_string(), r#"{"versions":[null,5]}"#),
    ] {
        let f = FixtureFetch::new().with(&url, body);
        let p = provider(kind, Some(ArclightLoader::Forge));
        assert_bad_answer(p.versions(&f).await);
    }
    for (kind, url, body) in [
        (Paper, paper_builds, rows),
        (Purpur, purpur_builds, r#"{"builds":{"all":[null,5,{}]}}"#),
        (Fabric, fabric("loader"), rows),
        (Quilt, quilt("loader"), rows),
        (
            Forge,
            FORGE_PROMOTIONS.to_string(),
            r#"{"promos":{"a":1,"b":null}}"#,
        ),
    ] {
        let f = FixtureFetch::new().with(&url, body);
        assert_bad_answer(provider(kind, None).builds(&f, "26.4.1").await);
    }
    for (kind, loader, url) in [
        (Fabric, "0.20.1", fabric("installer")),
        (Quilt, "0.30.2", quilt("installer")),
    ] {
        let f = FixtureFetch::new().with(&url, rows);
        assert_bad_answer(provider(kind, None).plan(&f, "26.4.1", loader).await);
    }
}

#[tokio::test]
async fn fabric_passes_over_an_installer_it_cannot_use() {
    let fabric = provider(ServerKind::Fabric, None);
    for (preferred, next_is_stable) in [
        ("http://x/fabric-installer-3.0.0.jar", true),
        ("https://x/CON.jar", true),
        ("https://x/", false),
        ("https://[invalid]/installer.jar", true),
        ("https://user@x/fabric-installer-3.0.0.jar", true),
        ("https://:secret@x/fabric-installer-3.0.0.jar", true),
        ("https:///", true),
    ] {
        let body = format!(
            r#"[{{"url":"{preferred}","stable":true}},{{"url":"{FABRIC_INSTALLER}","stable":{next_is_stable}}}]"#
        );
        let f = FixtureFetch::new().with(&format!("{FABRIC}/installer"), &body);
        let p = fabric.plan(&f, "26.4.1", "0.20.1").await.unwrap();
        assert_eq!(p.artifact.url, FABRIC_INSTALLER, "{preferred}");
    }
    // A broken checksum file is no reason to take another installer.
    let other = "https://x/fabric-installer-2.0.0.jar";
    let body = format!(
        r#"[{{"url":"{FABRIC_INSTALLER}","stable":true}},{{"url":"{other}","stable":true}}]"#
    );
    let f = FixtureFetch::new()
        .with(&format!("{FABRIC}/installer"), &body)
        .with(&format!("{FABRIC_INSTALLER}.sha256"), "no")
        .with(&format!("{other}.sha256"), &"a".repeat(64));
    assert_bad_answer(fabric.plan(&f, "26.4.1", "0.20.1").await);
}

#[tokio::test]
async fn quilt_passes_over_an_installer_it_cannot_use() {
    let quilt = provider(ServerKind::Quilt, None);
    let usable = "https://x/quilt-installer-0.15.1.jar";
    let sha1 = "a".repeat(40);
    for (url, hash) in [
        ("https://x/quilt-installer-0.16.0.jar", "12"),
        ("http://x/quilt-installer-0.16.0.jar", sha1.as_str()),
        ("https://x/CON.jar", sha1.as_str()),
        ("https://[invalid]/installer.jar", sha1.as_str()),
        ("https://user@x/quilt-installer-0.16.0.jar", sha1.as_str()),
        (
            "https://:secret@x/quilt-installer-0.16.0.jar",
            sha1.as_str(),
        ),
    ] {
        let body = format!(
            "[{},{}]",
            quilt_installer("0.16.0", url, hash),
            quilt_installer("0.15.1", usable, &sha1)
        );
        let f = FixtureFetch::new().with(&format!("{QUILT}/installer"), &body);
        let p = quilt.plan(&f, "26.4.1", "0.30.2").await.unwrap();
        assert_eq!(p.artifact.url, usable, "{url} {hash}");
    }
}

// Lists are read entry by entry, and say what they said when they were read as a whole.

enum Ask {
    Versions,
    Builds(&'static str),
    AllBuilds,
    Plan(&'static str, &'static str),
}

impl Ask {
    /// What comes of it, or which kind of error.
    async fn of(&self, provider: &dyn Provider, url: &str, body: &str) -> String {
        let f = FixtureFetch::new().with(url, body);
        fn said<T: std::fmt::Debug>(result: Result<T>) -> String {
            match result {
                Ok(found) => format!("{found:?}"),
                Err(Error::BadAnswer { .. }) => "a bad answer".into(),
                Err(other) => format!("{other:?}"),
            }
        }
        match self {
            Ask::Versions => said(provider.versions(&f).await),
            Ask::Builds(game) => said(provider.builds(&f, game).await),
            Ask::AllBuilds => said(provider.all_builds(&f).await),
            Ask::Plan(game, build) => said(provider.plan(&f, game, build).await),
        }
    }
}

const GRAPHQL: &str = "https://fill.papermc.io/graphql";
const GRAPH: &str = r#"{"data":{"project":{"versions":{"nodes":[
    {"key":"26.4.1","builds":{"nodes":[{"number":7,"channel":"STABLE"}]}}]}}}}"#;

#[tokio::test]
async fn lists_say_what_they_said_when_they_were_read_as_a_whole() {
    let paper_builds = format!("{PAPER}/versions/26.4.1/builds");
    let purpur_builds = format!("{PURPUR}/26.4.1?detailed=true");
    let of = |list: &str, meta: &str| format!("{meta}/{list}");
    use ServerKind::{Arclight, Fabric, NeoForge, Paper, Purpur, Quilt, Vanilla};
    // Where the list is in the answer, and a member of its rows that is read.
    let lists = [
        (
            Vanilla,
            MANIFEST.to_string(),
            "/versions",
            "url",
            Ask::Versions,
        ),
        (Paper, paper_builds, "", "channel", Ask::Builds("26.4.1")),
        (
            Paper,
            GRAPHQL.into(),
            "/data/project/versions/nodes",
            "key",
            Ask::AllBuilds,
        ),
        (
            Paper,
            GRAPHQL.into(),
            "/data/project/versions/nodes/0/builds/nodes",
            "number",
            Ask::AllBuilds,
        ),
        (Purpur, PURPUR.into(), "/versions", "", Ask::Versions),
        (
            Purpur,
            purpur_builds,
            "/builds/all",
            "result",
            Ask::Builds("26.4.1"),
        ),
        (Arclight, ARCLIGHT.into(), "", "draft", Ask::Versions),
        (
            Arclight,
            ARCLIGHT.into(),
            "/0/assets",
            "name",
            Ask::Versions,
        ),
        (NeoForge, NEOFORGE.into(), "/versions", "", Ask::Versions),
        (Fabric, of("game", FABRIC), "", "stable", Ask::Versions),
        (
            Fabric,
            of("loader", FABRIC),
            "",
            "stable",
            Ask::Builds("26.4.1"),
        ),
        (
            Fabric,
            of("installer", FABRIC),
            "",
            "url",
            Ask::Plan("26.4.1", "0.20.1"),
        ),
        (Quilt, of("game", QUILT), "", "stable", Ask::Versions),
        (
            Quilt,
            of("loader", QUILT),
            "",
            "version",
            Ask::Builds("26.4.1"),
        ),
        (
            Quilt,
            of("installer", QUILT),
            "",
            "url",
            Ask::Plan("26.4.1", "0.31.0-beta.9"),
        ),
    ];
    for (kind, url, place, member, ask) in lists {
        let loader = (kind == Arclight).then_some(ArclightLoader::NeoForge);
        let provider = provider(kind, loader);
        let mut answer: serde_json::Value = match FixtureFetch::new().0.get(&url) {
            Some(answer) => serde_json::from_slice(answer).unwrap(),
            None => serde_json::from_str(GRAPH).unwrap(),
        };
        let list = answer.pointer_mut(place).unwrap().take();
        *answer.pointer_mut(place).unwrap() = "the list".into();
        let whole = |rows: &[String]| {
            let rows = format!("[{}]", rows.join(","));
            answer.to_string().replace(r#""the list""#, &rows)
        };
        let rows: Vec<String> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row.to_string())
            .collect();
        let good = &rows[0];
        let ignored = |value: &str| match member {
            // A row that is a text has no members: such a row stands beside it.
            "" => format!(r#"{{"other":{value}}}"#),
            _ => format!(r#"{{"other":{value},{}"#, &good[1..]),
        };
        let mut bodies = vec![
            whole(&rows),
            whole(&[]),
            whole(&["5".into(), good.clone()]),
            whole(&["5".into(), "[]".into()]),
            whole(&[good.clone(), ignored("1"), ignored("[]")]),
            whole(&[good.clone(), ignored(r#""\ud800""#)]),
            whole(&[good.clone(), ignored(r#""\ud83d\ude00""#)]),
            whole(&[good.clone(), ignored("1e999")]),
            whole(&[good.clone(), ignored("01")]),
            format!("{} x", whole(&rows)),
            whole(&rows)[..whole(&rows).len() - 1].into(),
        ];
        for deep in 110..135 {
            let nested = format!("{}{}", "[".repeat(deep), "]".repeat(deep));
            bodies.push(whole(&[good.clone(), ignored(&nested)]));
        }
        if !member.is_empty() {
            let twice_right_last = format!(r#"{{"{member}":[],{}"#, &good[1..]);
            let twice_wrong_last = format!(r#"{},"{member}":[]}}"#, &good[..good.len() - 1]);
            assert_eq!(
                ask.of(
                    &*provider,
                    &url,
                    &whole(std::slice::from_ref(&twice_right_last))
                )
                .await,
                ask.of(&*provider, &url, &whole(std::slice::from_ref(good)))
                    .await,
                "{url}{place}: the last of two counts"
            );
            bodies.push(whole(&[good.clone(), twice_wrong_last]));
            bodies.push(whole(&[good.clone(), twice_right_last]));
        }
        for body in bodies {
            let said = ask.of(&*provider, &url, &body).await;
            let before = match serde_json::from_str::<serde_json::Value>(&body) {
                Ok(read) => ask.of(&*provider, &url, &read.to_string()).await,
                Err(_) => "a bad answer".to_string(),
            };
            assert_eq!(
                said,
                before,
                "{url}{place}: {}",
                &body[body.len().saturating_sub(300)..]
            );
        }
    }
}
